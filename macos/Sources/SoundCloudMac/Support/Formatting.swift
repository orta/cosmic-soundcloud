// SPDX-License-Identifier: MPL-2.0

import AppKit
import SoundCloudCore
import SwiftUI

extension Color {
    static let soundCloud = Color(red: 1, green: 0.333, blue: 0)
}

extension Track {
    /// Duration in seconds
    var duration: Double { Double(durationMs) / 1000 }
}

extension User: Identifiable {}
extension Album: Identifiable {}

extension TrackUser {
    init(_ user: User) {
        self.init(id: user.id, username: user.username, avatarUrl: user.avatarUrl)
    }
}
extension Playlist: Identifiable {}

enum Format {
    /// "3:07", or "1:02:45" for long mixes
    static func duration(seconds: Double) -> String {
        let total = max(0, Int(seconds.rounded(.down)))
        let hours = total / 3600
        let minutes = (total % 3600) / 60
        let secs = total % 60
        return hours > 0
            ? String(format: "%d:%02d:%02d", hours, minutes, secs)
            : String(format: "%d:%02d", minutes, secs)
    }

    /// "1,234 tracks · 5,678 followers"
    static func artistStats(tracks: UInt32, followers: UInt32) -> String {
        "\(Int(tracks).formatted()) tracks · \(Int(followers).formatted()) followers"
    }
}

/// Opens a SoundCloud page in the browser.
func openOnSoundCloud(_ permalink: String?) {
    guard let permalink, let url = URL(string: permalink) else { return }
    NSWorkspace.shared.open(url)
}
