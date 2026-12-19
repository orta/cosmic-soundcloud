// SPDX-License-Identifier: MPL-2.0

import SoundCloudCore
import SwiftUI

/// What's coming up, shown in the inspector: the DJ's sets while it's on, or the queue.
struct UpcomingView: View {
    @Environment(PlayerModel.self) private var player

    var body: some View {
        if let dj = player.dj {
            DJView(dj: dj)
        } else {
            QueueView()
        }
    }
}

/// The play queue. Click a track to jump to it, drag to reorder.
private struct QueueView: View {
    @Environment(AppModel.self) private var app
    @Environment(PlayerModel.self) private var player

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("Queue").font(.headline)
                Spacer()
                Menu {
                    StartDJButtons(app: app)
                } label: {
                    Label("DJ", systemImage: "opticaldisc")
                }
                .menuStyle(.borderlessButton)
                .fixedSize()
                .help("Let Claude pick the songs, five at a time")
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
            Divider()

            if player.queue.isEmpty {
                ContentUnavailableView(
                    "Queue Is Empty",
                    systemImage: "list.bullet",
                    description: Text("Play a track, album or playlist to fill it.")
                )
            } else {
                ScrollViewReader { proxy in
                    List {
                        ForEach(Array(player.queue.enumerated()), id: \.offset) { index, track in
                            QueueRow(index: index, track: track, isCurrent: index == player.currentIndex) {
                                player.playQueueItem(at: index)
                            }
                            .id(index)
                            .contextMenu {
                                Button("Play") { player.playQueueItem(at: index) }
                                Button("Remove from Queue") { player.removeFromQueue(at: index) }
                                    .disabled(index == player.currentIndex)
                            }
                        }
                        .onMove { source, destination in
                            guard let from = source.first else { return }
                            player.moveInQueue(from: from, to: destination)
                        }

                        if player.autoplay, player.repeatMode != .all {
                            Label("Similar tracks play after these", systemImage: "infinity")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 6)
                                .moveDisabled(true)
                        }
                    }
                    .listStyle(.plain)
                    .onAppear { scrollToCurrent(proxy) }
                    .onChange(of: player.currentIndex) { scrollToCurrent(proxy) }
                }
            }
        }
    }

    private func scrollToCurrent(_ proxy: ScrollViewProxy) {
        guard let index = player.currentIndex else { return }
        withAnimation { proxy.scrollTo(index, anchor: .center) }
    }
}

struct QueueRow: View {
    /// Counts from 0 in its list
    let index: Int
    let track: Track
    let isCurrent: Bool
    let action: @MainActor () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 10) {
                Group {
                    if isCurrent {
                        Image(systemName: "speaker.wave.2.fill")
                            .foregroundStyle(Color.soundCloud)
                    } else {
                        Text("\(index + 1)")
                            .foregroundStyle(.secondary)
                    }
                }
                .font(.caption.monospacedDigit())
                .frame(width: 24, alignment: .trailing)

                VStack(alignment: .leading, spacing: 1) {
                    Text(track.title)
                        .fontWeight(isCurrent ? .semibold : .regular)
                        .foregroundStyle(isCurrent ? Color.soundCloud : Color.primary)
                        .lineLimit(1)
                    Text(track.user.username)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                Spacer(minLength: 4)
                Text(Format.duration(seconds: track.duration))
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(.secondary)
            }
            .padding(.vertical, 2)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help("Play \(track.title)")
    }
}
