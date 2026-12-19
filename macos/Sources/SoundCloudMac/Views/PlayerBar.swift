// SPDX-License-Identifier: MPL-2.0

import SoundCloudCore
import SwiftUI

/// Transport controls along the bottom of the window.
struct PlayerBar: View {
    @Environment(AppModel.self) private var app
    @Environment(PlayerModel.self) private var player
    /// Where the progress slider is being dragged to, until it's let go
    @State private var scrubPosition: Double?

    var body: some View {
        HStack(spacing: 16) {
            nowPlaying
                .frame(maxWidth: .infinity, alignment: .leading)
            transport
                .frame(width: 380)
            trailingControls
                .frame(maxWidth: .infinity, alignment: .trailing)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .frame(height: 76)
        .background(.bar)
    }

    @ViewBuilder private var nowPlaying: some View {
        if let track = player.currentTrack {
            HStack(spacing: 10) {
                ArtworkView(url: artworkURL(track.artworkUrl, size: .original))
                    .frame(width: 52, height: 52)
                VStack(alignment: .leading, spacing: 2) {
                    Text(track.title)
                        .font(.headline)
                        .lineLimit(1)
                        .help(track.title)
                    ArtistLink(user: track.user)
                        .font(.subheadline)
                }
                LikeButton(track: track)
            }
        } else {
            Text("Not Playing")
                .foregroundStyle(.secondary)
        }
    }

    private var transport: some View {
        VStack(spacing: 6) {
            HStack(spacing: 22) {
                Button(action: player.previous) {
                    Image(systemName: "backward.fill")
                }
                .help("Previous")

                Button(action: player.togglePlayPause) {
                    ZStack {
                        if player.status == .buffering {
                            ProgressView().controlSize(.small)
                        } else {
                            Image(systemName: player.isPlaying ? "pause.circle.fill" : "play.circle.fill")
                                .font(.system(size: 30))
                                .foregroundStyle(Color.soundCloud)
                        }
                    }
                    .frame(width: 32, height: 32)
                }
                .help(player.isPlaying ? "Pause" : "Play")

                Button(action: player.next) {
                    Image(systemName: "forward.fill")
                }
                .help("Next")
            }
            .buttonStyle(.borderless)
            .font(.title3)
            .disabled(player.currentTrack == nil)

            progress
        }
    }

    @ViewBuilder private var progress: some View {
        if let message = player.errorMessage {
            Label(message, systemImage: "exclamationmark.triangle.fill")
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .help(message)
        } else if let track = player.currentTrack {
            let shown = scrubPosition ?? min(player.position, track.duration)
            HStack(spacing: 8) {
                Text(Format.duration(seconds: shown))
                    .frame(width: 48, alignment: .trailing)
                Slider(
                    value: Binding(get: { shown }, set: { scrubPosition = $0 }),
                    in: 0...max(track.duration, 1)
                ) { editing in
                    // Seek once, on letting go
                    if !editing, let target = scrubPosition {
                        player.seek(to: target)
                        scrubPosition = nil
                    }
                }
                .controlSize(.mini)
                .tint(.soundCloud)
                .disabled(!player.canSeek)
                .help("Drag to move through the track")
                Text(Format.duration(seconds: track.duration))
                    .frame(width: 48, alignment: .leading)
            }
            .font(.caption.monospacedDigit())
            .foregroundStyle(.secondary)
        } else {
            // Keep the controls from jumping when the first track starts
            Text(" ").font(.caption)
        }
    }

    private var trailingControls: some View {
        @Bindable var player = player
        return HStack(spacing: 14) {
            if player.dj != nil {
                Button(action: player.shuffleDJSets) {
                    Image(systemName: "shuffle").foregroundStyle(.secondary)
                }
                .help("Shuffle what's left of the DJ's set")
            } else {
                Button {
                    player.shuffle.toggle()
                } label: {
                    Image(systemName: "shuffle")
                        .foregroundStyle(player.shuffle ? Color.soundCloud : Color.secondary)
                }
                .help(player.shuffle ? "Shuffle is on" : "Shuffle is off")
            }

            Button(action: player.cycleRepeatMode) {
                Image(systemName: player.repeatMode == .one ? "repeat.1" : "repeat")
                    .foregroundStyle(player.repeatMode == .off ? Color.secondary : Color.soundCloud)
            }
            .help(repeatHelp)

            HStack(spacing: 6) {
                Image(systemName: volumeSymbol)
                    .foregroundStyle(.secondary)
                    .frame(width: 20)
                Slider(value: $player.volume, in: 0...1)
                    .controlSize(.small)
                    .frame(width: 100)
                    .help("Volume")
            }

            Button {
                app.showQueue.toggle()
            } label: {
                Image(systemName: "list.bullet")
                    .foregroundStyle(app.showQueue ? Color.soundCloud : Color.secondary)
            }
            .help(app.showQueue ? "Hide Queue" : "Show Queue")
        }
        .buttonStyle(.borderless)
    }

    private var repeatHelp: String {
        switch player.repeatMode {
        case .off: "Repeat is off"
        case .all: player.dj == nil ? "Repeating the queue" : "The queue repeats once the DJ stops"
        case .one: "Repeating this track"
        }
    }

    private var volumeSymbol: String {
        switch player.volume {
        case 0: "speaker.slash.fill"
        case ..<0.34: "speaker.wave.1.fill"
        case ..<0.67: "speaker.wave.2.fill"
        default: "speaker.wave.3.fill"
        }
    }
}
