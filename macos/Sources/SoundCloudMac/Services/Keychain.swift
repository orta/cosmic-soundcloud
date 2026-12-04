// SPDX-License-Identifier: MPL-2.0

import Foundation
import Security

/// Generic-password items in the login keychain.
enum Keychain {
    enum Item: String {
        case oauthToken = "oauth_token"
        case refreshToken = "oauth_refresh_token"
        case rockskyCredentials = "rocksky_credentials"
    }

    /// Fixed rather than the bundle ID so `swift run` builds and the bundled app share
    /// a sign-in. (Ad-hoc signed builds may still ask for Keychain access after a rebuild.)
    private static let service = "com.github.orta.soundcloud-mac"

    static func read(_ item: Item) -> String? {
        var query = baseQuery(item)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne

        var result: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess,
              let data = result as? Data
        else { return nil }
        return String(data: data, encoding: .utf8)
    }

    @discardableResult
    static func save(_ value: String, for item: Item) -> Bool {
        let data = Data(value.utf8)
        let status = SecItemUpdate(
            baseQuery(item) as CFDictionary,
            [kSecValueData as String: data] as CFDictionary
        )
        guard status == errSecItemNotFound else { return status == errSecSuccess }

        var query = baseQuery(item)
        query[kSecValueData as String] = data
        query[kSecAttrLabel as String] = "SoundCloud for Mac (\(item.rawValue))"
        return SecItemAdd(query as CFDictionary, nil) == errSecSuccess
    }

    static func delete(_ item: Item) {
        SecItemDelete(baseQuery(item) as CFDictionary)
    }

    private static func baseQuery(_ item: Item) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: item.rawValue,
        ]
    }
}
