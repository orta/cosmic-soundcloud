// SPDX-License-Identifier: MPL-2.0

import Foundation
import Observation
import SoundCloudCore

/// Rocksky scrobbling credentials, stored in the Keychain and handed to the player.
@MainActor @Observable
final class ScrobblingSettings {
    var apiKey = ""
    var sharedSecret = ""
    var sessionKey = ""
    private(set) var isConnected = false
    private(set) var message: String?

    @ObservationIgnored private let player: PlayerModel

    private struct Stored: Codable {
        var apiKey: String
        var sharedSecret: String
        var sessionKey: String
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
        guard !apiKey.isEmpty, !sharedSecret.isEmpty, !sessionKey.isEmpty else {
            message = "All three fields are required."
            return
        }

        let stored = Stored(apiKey: apiKey, sharedSecret: sharedSecret, sessionKey: sessionKey)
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

    func disconnect() {
        Keychain.delete(.rockskyCredentials)
        apiKey = ""
        sharedSecret = ""
        sessionKey = ""
        isConnected = false
        message = nil
        player.setScrobbler(nil)
    }
}
