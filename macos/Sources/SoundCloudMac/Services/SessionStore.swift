// SPDX-License-Identifier: MPL-2.0

import Foundation
import SoundCloudCore

/// Keeps a client's tokens in the Keychain as the client renews them, and tells the app
/// when SoundCloud stops accepting them.
///
/// Each renewal spends the refresh token, so the new one has to be saved for the next
/// launch. The client calls in on a Rust thread.
final class SessionStore: SessionObserver, @unchecked Sendable {
    /// Guards `active`, and orders the writes so older tokens never replace newer ones
    private let lock = NSLock()
    private var active = true
    /// Set once, before the client makes any request
    private weak var model: AppModel?

    init(model: AppModel) {
        self.model = model
    }

    func tokensRenewed(tokens: SessionTokens) {
        save { tokens }
    }

    func sessionRejected() {
        guard lock.withLock({ active }) else { return }
        DispatchQueue.main.async { [weak self] in
            MainActor.assumeIsolated {
                guard let self else { return }
                self.model?.sessionWasRejected(by: self)
            }
        }
    }

    /// Save `client`'s current tokens: a renewal while signing in may have replaced the
    /// ones it was created with.
    func save(from client: SoundCloudClient) {
        save { client.tokens() }
    }

    /// Stop saving and reporting, after signing out, in case a request still in flight
    /// renews the tokens.
    func invalidate() {
        lock.withLock { active = false }
    }

    /// Reads the tokens under the lock, so a renewal on another thread is either already
    /// in them or saved after them.
    private func save(_ tokens: () -> SessionTokens) {
        lock.withLock {
            guard active else { return }
            let tokens = tokens()
            Keychain.save(tokens.accessToken, for: .oauthToken)
            if let refreshToken = tokens.refreshToken {
                Keychain.save(refreshToken, for: .refreshToken)
            } else {
                Keychain.delete(.refreshToken)
            }
        }
    }
}
