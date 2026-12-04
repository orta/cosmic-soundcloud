// SPDX-License-Identifier: MPL-2.0

import AppKit
import Foundation
import Observation
import SoundCloudCore

/// Rocksky scrobbling credentials, stored in the Keychain and handed to the player.
///
/// The API key and shared secret come from rocksky.app/apikeys. The session key comes from
/// signing in with a Bluesky handle in the browser (``getSessionKey()``), or is pasted in.
@MainActor @Observable
final class ScrobblingSettings {
    var apiKey = ""
    var sharedSecret = ""
    var sessionKey = ""
    /// The Bluesky handle signed in with, shown once connected
    var handle = ""
    private(set) var isConnected = false
    /// Waiting for the user to approve Rocksky in their browser
    private(set) var isSigningIn = false
    private(set) var message: String?

    @ObservationIgnored private let player: PlayerModel
    @ObservationIgnored private var signIn: RockskySignIn?

    private struct Stored: Codable {
        var apiKey: String
        var sharedSecret: String
        var sessionKey: String
        /// Absent in credentials saved before signing in was added
        var handle: String?
    }

    init(player: PlayerModel) {
        self.player = player
        guard
            let json = Keychain.read(.rockskyCredentials),
            let stored = try? JSONDecoder().decode(Stored.self, from: Data(json.utf8))
        else { return }

        apiKey = stored.apiKey
        sharedSecret = stored.sharedSecret
        sessionKey = stored.sessionKey
        handle = stored.handle ?? ""
        isConnected = true
        player.setScrobbler(credentials)
    }

    private var credentials: RockskyCredentials {
        RockskyCredentials(apiKey: apiKey, sharedSecret: sharedSecret, sessionKey: sessionKey)
    }

    func save() {
        apiKey = apiKey.trimmingCharacters(in: .whitespacesAndNewlines)
        sharedSecret = sharedSecret.trimmingCharacters(in: .whitespacesAndNewlines)
        sessionKey = sessionKey.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !apiKey.isEmpty, !sharedSecret.isEmpty else {
            message = "Enter the API key and shared secret from rocksky.app/apikeys."
            return
        }
        guard !sessionKey.isEmpty else {
            message = "Sign in to get a session key."
            return
        }
        guard rockskySessionKeyDid(sessionKey: sessionKey) != nil else {
            message = "That isn't a Rocksky session key."
            return
        }

        let stored = Stored(apiKey: apiKey, sharedSecret: sharedSecret, sessionKey: sessionKey, handle: handle)
        guard
            let data = try? JSONEncoder().encode(stored),
            Keychain.save(String(decoding: data, as: UTF8.self), for: .rockskyCredentials)
        else {
            message = "Couldn't save to the Keychain."
            return
        }

        isConnected = true
        message = "Saved. Tracks will be scrobbled as they start playing."
        player.setScrobbler(credentials)
    }

    /// Open the browser so the user can approve Rocksky with their Bluesky account. Once
    /// they have, rocksky.app hands the session key back to the app, which then saves.
    func getSessionKey() {
        signIn?.cancel()
        let signIn = RockskySignIn()
        self.signIn = signIn
        isSigningIn = true
        message = nil

        Task {
            do {
                let page = try await signIn.start(handle: handle)
                guard self.signIn === signIn, let url = URL(string: page) else { return }
                NSWorkspace.shared.open(url)
                message = "Approve Rocksky in your browser. The session key arrives here once you have."

                let key = try await signIn.sessionKey()
                guard self.signIn === signIn else { return }
                sessionKey = key
                self.signIn = nil
                isSigningIn = false
                save()
                return
            } catch CoreError.Cancelled {
                // Whoever cancelled has already moved on
            } catch {
                guard self.signIn === signIn else { return }
                message = error.localizedDescription
            }
            if self.signIn === signIn {
                self.signIn = nil
                isSigningIn = false
            }
        }
    }

    func cancelSignIn() {
        signIn?.cancel()
        signIn = nil
        isSigningIn = false
        message = nil
    }

    func disconnect() {
        cancelSignIn()
        Keychain.delete(.rockskyCredentials)
        apiKey = ""
        sharedSecret = ""
        sessionKey = ""
        handle = ""
        isConnected = false
        message = nil
        player.setScrobbler(nil)
    }
}
