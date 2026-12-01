// SPDX-License-Identifier: MPL-2.0

import AVFoundation
import Foundation
import SoundCloudCore

/// Answers AVFoundation's FairPlay key requests the way soundcloud.com's player does in
/// Safari: fetch SoundCloud's application certificate, let macOS build the key request
/// (SPC), and exchange it at SoundCloud's license server for the key (CKC).
///
/// Decryption happens inside AVFoundation; the decrypted audio is never visible to us.
/// AVFoundation calls this on `queue`, so nothing here is main-actor isolated.
final class FairPlayKeyLoader: NSObject, AVContentKeySessionDelegate, @unchecked Sendable {
    let queue = DispatchQueue(label: "com.github.orta.soundcloud-mac.fairplay")

    private let licenseURL = URL(string: fairplayLicenseUrl())!
    private let http = URLSession(configuration: .ephemeral)
    private let lock = NSLock()
    private var token: String?
    private var certificate: Data?

    /// The current stream's `licenseAuthToken`. Keys can be requested again mid-track
    /// (after a seek or a stall), so it stays set while the stream plays.
    var licenseToken: String? {
        get { lock.withLock { token } }
        set { lock.withLock { token = newValue } }
    }

    // MARK: AVContentKeySessionDelegate

    func contentKeySession(_ session: AVContentKeySession, didProvide keyRequest: AVContentKeyRequest) {
        respond(to: keyRequest)
    }

    func contentKeySession(_ session: AVContentKeySession, didProvideRenewingContentKeyRequest keyRequest: AVContentKeyRequest) {
        respond(to: keyRequest)
    }

    func contentKeySession(_ session: AVContentKeySession, contentKeyRequest keyRequest: AVContentKeyRequest, didFailWithError err: any Error) {
        log("key request failed: \(err.localizedDescription)")
    }

    // MARK: Licensing

    private func respond(to keyRequest: AVContentKeyRequest) {
        // AVContentKeyRequest isn't marked Sendable, but is safe to answer from any thread.
        let request = UncheckedSendable(keyRequest)
        let token = licenseToken
        Task { await self.answer(request.value, token: token) }
    }

    private func answer(_ keyRequest: AVContentKeyRequest, token: String?) async {
        do {
            guard let token else { throw FairPlayError.missingLicenseToken }
            // The playlist's key URI is skd://<asset id>
            guard let identifier = keyRequest.identifier as? String,
                  let assetID = URL(string: identifier)?.host, !assetID.isEmpty
            else { throw FairPlayError.badKeyIdentifier }

            let certificate = try await applicationCertificate()
            let spc = try await keyRequest.makeStreamingContentKeyRequestData(
                forApp: certificate,
                contentIdentifier: Data(assetID.utf8),
                options: nil
            )
            let ckc = try await license(spc: spc, assetID: assetID, token: token)
            keyRequest.processContentKeyResponse(AVContentKeyResponse(fairPlayStreamingKeyResponseData: ckc))
        } catch {
            log(error.localizedDescription)
            keyRequest.processContentKeyResponseError(error)
        }
    }

    /// The certificate is the same for every track, so it's fetched once.
    private func applicationCertificate() async throws -> Data {
        if let cached = lock.withLock({ certificate }) {
            return cached
        }
        let (data, response) = try await http.data(from: licenseURL)
        guard (response as? HTTPURLResponse)?.statusCode == 200, !data.isEmpty else {
            throw FairPlayError.certificateUnavailable
        }
        lock.withLock { certificate = data }
        return data
    }

    private func license(spc: Data, assetID: String, token: String) async throws -> Data {
        var components = URLComponents(url: licenseURL, resolvingAgainstBaseURL: false)!
        components.queryItems = [URLQueryItem(name: "license_token", value: token)]
        var request = URLRequest(url: components.url!)
        request.httpMethod = "POST"
        // Byte-for-byte what soundcloud.com sends, including the content type and the
        // base64 left unescaped.
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = Data("spc=\(spc.base64EncodedString())&assetId=\(assetID)".utf8)

        let (body, response) = try await http.data(for: request)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard status == 200 else { throw FairPlayError.licenseRejected(status: status) }
        let text = String(decoding: body, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        guard let ckc = Data(base64Encoded: text) else { throw FairPlayError.badLicense }
        return ckc
    }

    private func log(_ message: String) {
        FileHandle.standardError.write(Data("[fairplay] \(message)\n".utf8))
    }
}

enum FairPlayError: LocalizedError {
    case missingLicenseToken
    case badKeyIdentifier
    case certificateUnavailable
    case licenseRejected(status: Int)
    case badLicense

    var errorDescription: String? {
        switch self {
        case .missingLicenseToken: "No license token for this stream."
        case .badKeyIdentifier: "The stream's key identifier wasn't recognised."
        case .certificateUnavailable: "Couldn't fetch SoundCloud's FairPlay certificate."
        case let .licenseRejected(status): "SoundCloud refused the license (HTTP \(status))."
        case .badLicense: "SoundCloud's license response couldn't be read."
        }
    }
}

/// Carries a value the compiler can't prove thread-safe across a concurrency boundary.
struct UncheckedSendable<Value>: @unchecked Sendable {
    let value: Value
    init(_ value: Value) { self.value = value }
}
