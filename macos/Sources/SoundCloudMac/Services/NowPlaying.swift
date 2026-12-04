// SPDX-License-Identifier: MPL-2.0

import AppKit
import MediaPlayer
import SoundCloudCore

/// Publishes the current track to Control Center's Now Playing widget and routes the
/// media keys (and headphone buttons) to the player.
///
/// MediaPlayer calls our closures on its own queues. In Swift 6 a closure created inside
/// this `@MainActor` class is main-actor isolated and traps when called anywhere else, so
/// every closure handed to MediaPlayer is created in a `nonisolated` function.
@MainActor
final class NowPlaying {
    private var artworkTrackID: UInt64?
    private var artwork: MPMediaItemArtwork?

    /// The handlers only touch `controller`, which is thread-safe.
    nonisolated func registerRemoteCommands(controller: PlaybackController) {
        let commands = MPRemoteCommandCenter.shared()
        commands.togglePlayPauseCommand.addTarget { _ in
            controller.togglePlayPause()
            return .success
        }
        commands.playCommand.addTarget { _ in
            controller.play()
            return .success
        }
        commands.pauseCommand.addTarget { _ in
            controller.pause()
            return .success
        }
        commands.nextTrackCommand.addTarget { _ in
            controller.next()
            return .success
        }
        commands.previousTrackCommand.addTarget { _ in
            controller.previous()
            return .success
        }
        commands.changePlaybackPositionCommand.addTarget { event in
            guard let event = event as? MPChangePlaybackPositionCommandEvent else { return .commandFailed }
            controller.seek(seconds: Float(event.positionTime))
            return .success
        }
    }

    func update(track: Track?, status: PlaybackStatus, position: Double) {
        let center = MPNowPlayingInfoCenter.default()
        guard let track else {
            center.nowPlayingInfo = nil
            center.playbackState = .stopped
            return
        }

        var info: [String: Any] = [
            MPMediaItemPropertyTitle: track.title,
            MPMediaItemPropertyArtist: track.user.username,
            MPMediaItemPropertyPlaybackDuration: track.duration,
            MPNowPlayingInfoPropertyElapsedPlaybackTime: position,
            MPNowPlayingInfoPropertyPlaybackRate: status == .playing ? 1.0 : 0.0,
        ]
        if artworkTrackID == track.id, let artwork {
            info[MPMediaItemPropertyArtwork] = artwork
        }
        center.nowPlayingInfo = info
        center.playbackState = switch status {
        case .playing, .buffering: .playing
        case .paused: .paused
        case .stopped: .stopped
        }

        if artworkTrackID != track.id {
            loadArtwork(for: track)
        }
    }

    private func loadArtwork(for track: Track) {
        artworkTrackID = track.id
        artwork = nil
        guard let url = artworkURL(track.artworkUrl, size: .large) else { return }

        Task {
            guard let image = await ArtworkCache.shared.image(for: url), artworkTrackID == track.id else { return }
            let artwork = Self.makeArtwork(image)
            self.artwork = artwork
            let center = MPNowPlayingInfoCenter.default()
            var info = center.nowPlayingInfo ?? [:]
            info[MPMediaItemPropertyArtwork] = artwork
            center.nowPlayingInfo = info
        }
    }

    /// MediaPlayer asks for the image on its private queue, so the closure must not be
    /// main-actor isolated.
    private nonisolated static func makeArtwork(_ image: NSImage) -> MPMediaItemArtwork {
        MPMediaItemArtwork(boundsSize: image.size) { _ in image }
    }
}
