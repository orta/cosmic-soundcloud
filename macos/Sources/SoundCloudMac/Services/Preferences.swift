// SPDX-License-Identifier: MPL-2.0

import Foundation
import SoundCloudCore

/// Non-secret settings, in UserDefaults.
@MainActor
enum Preferences {
    private enum Key {
        static let volume = "volume"
        static let repeatMode = "repeatMode"
        static let shuffle = "shuffle"
        static let autoplay = "autoplay"
        static let recentArtists = "recentArtists"
    }

    private static var defaults: UserDefaults { .standard }

    /// App volume, 0 to 1. Defaults to full so the system volume is what you adjust.
    static var volume: Double {
        get { defaults.object(forKey: Key.volume) as? Double ?? 1.0 }
        set { defaults.set(newValue, forKey: Key.volume) }
    }

    static var repeatMode: RepeatMode {
        get {
            switch defaults.string(forKey: Key.repeatMode) {
            case "one": .one
            case "all": .all
            default: .off
            }
        }
        set {
            let value = switch newValue {
            case .off: "off"
            case .one: "one"
            case .all: "all"
            }
            defaults.set(value, forKey: Key.repeatMode)
        }
    }

    static var shuffle: Bool {
        get { defaults.bool(forKey: Key.shuffle) }
        set { defaults.set(newValue, forKey: Key.shuffle) }
    }

    /// Keep playing suggested tracks when the queue runs out. On unless turned off.
    static var autoplay: Bool {
        get { defaults.object(forKey: Key.autoplay) as? Bool ?? true }
        set { defaults.set(newValue, forKey: Key.autoplay) }
    }

    static var recentArtists: [RecentArtist] {
        get {
            guard let data = defaults.data(forKey: Key.recentArtists) else { return [] }
            return (try? JSONDecoder().decode([RecentArtist].self, from: data)) ?? []
        }
        set {
            defaults.set(try? JSONEncoder().encode(newValue), forKey: Key.recentArtists)
        }
    }
}
