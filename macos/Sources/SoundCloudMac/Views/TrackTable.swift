// SPDX-License-Identifier: MPL-2.0

import AppKit
import SoundCloudCore
import SwiftUI

/// A row in a track table. Identified by position, since history can list a track twice.
private struct TrackRow: Identifiable {
    let id: Int
    let track: Track
    /// Who reposted the track, in the feed
    let reposter: TrackUser?
}

/// Tracks in a sortable-looking Music-style table. Double-click (or Return) plays from
/// that row with the whole list as the queue.
///
/// On macOS 15, `Table` cells don't reliably inherit the environment. While the table
/// scrolls or its rows change, a cell can be rebuilt without it, and
/// `@Environment(AppModel.self)` traps. So every cell or menu that reads `AppModel` gets
/// `.environment(app)` again.
struct TrackTable: View {
    let tracks: [Track]
    /// Called when the last row scrolls into view, to fetch the next page.
    var onReachEnd: (@MainActor () -> Void)?
    /// Who reposted each track, in the feed. Empty elsewhere.
    var reposters: [TrackUser?] = []

    @Environment(AppModel.self) private var app
    @Environment(PlayerModel.self) private var player
    @State private var selection: Set<Int> = []

    var body: some View {
        let rows = tracks.enumerated().map { index, track in
            TrackRow(id: index, track: track, reposter: reposters.indices.contains(index) ? reposters[index] : nil)
        }
        let lastID = rows.last?.id
        let currentID = player.currentTrack?.id

        Table(rows, selection: $selection) {
            TableColumn("") { row in
                TrackArtworkCell(
                    track: row.track,
                    isCurrent: row.track.id == currentID,
                    status: player.status
                )
                .onAppear {
                    if row.id == lastID { onReachEnd?() }
                }
            }
            .width(32)

            TableColumn("Title") { row in
                Text(row.track.title)
                    .fontWeight(row.track.id == currentID ? .semibold : .regular)
                    .foregroundStyle(row.track.id == currentID ? Color.soundCloud : Color.primary)
                    .lineLimit(1)
                    .help(row.track.title)
            }
            .width(min: 160, ideal: 320)

            TableColumn("Artist") { row in
                HStack(spacing: 4) {
                    ArtistLink(user: row.track.user)
                    if let reposter = row.reposter {
                        Image(systemName: "arrow.2.squarepath")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .help("Reposted by \(reposter.username)")
                            .accessibilityLabel("Reposted by \(reposter.username)")
                    }
                }
                .environment(app)
            }
            .width(min: 100, ideal: 180)

            TableColumn("Plays") { row in
                Text(row.track.playbackCount, format: .number.notation(.compactName))
                    .monospacedDigit()
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .trailing)
            }
            .width(56)

            TableColumn("Time") { row in
                Text(Format.duration(seconds: row.track.duration))
                    .monospacedDigit()
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .trailing)
            }
            .width(52)

            TableColumn("") { row in
                LikeButton(track: row.track)
                    .environment(app)
            }
            .width(24)
        }
        .contextMenu(forSelectionType: Int.self) { ids in
            if let index = ids.min(), tracks.indices.contains(index) {
                TrackMenuItems(
                    track: tracks[index],
                    reposter: reposters.indices.contains(index) ? reposters[index] : nil
                ) { play(from: index) }
                    .environment(app)
            }
        } primaryAction: { ids in
            if let index = ids.min() { play(from: index) }
        }
    }

    private func play(from index: Int) {
        player.play(tracks, startingAt: index)
    }
}

/// Small artwork, overlaid with a speaker on the track that's playing.
private struct TrackArtworkCell: View {
    let track: Track
    let isCurrent: Bool
    let status: PlaybackStatus

    var body: some View {
        ArtworkView(url: artworkURL(track.artworkUrl, size: .small))
            .frame(width: 28, height: 28)
            .overlay {
                if isCurrent {
                    ZStack {
                        Color.black.opacity(0.45)
                        if status == .buffering {
                            ProgressView().controlSize(.mini).tint(.white)
                        } else {
                            Image(systemName: status == .playing ? "speaker.wave.2.fill" : "speaker.fill")
                                .font(.caption)
                                .foregroundStyle(.white)
                        }
                    }
                    .clipShape(RoundedRectangle(cornerRadius: 4, style: .continuous))
                }
            }
    }
}

/// Context menu actions for a track.
struct TrackMenuItems: View {
    let track: Track
    /// Who reposted the track, in the feed
    var reposter: TrackUser?
    let play: @MainActor () -> Void
    @Environment(AppModel.self) private var app

    var body: some View {
        Button("Play", action: play)
        Button("Play Next") { app.player.playNext([track]) }
        Button("Add to Queue") { app.player.addToQueue([track]) }
        DJTrackButtons(track: track)
        Divider()
        Button(app.isLiked(track) ? "Unlike" : "Like") { app.toggleLike(track) }
        Button("Go to \(track.user.username)") { app.showArtist(track.user) }
        if let reposter, reposter.id != track.user.id {
            Button("Go to \(reposter.username)") { app.showArtist(reposter) }
        }
        Menu("Ask Claude") {
            Button("Similar Songs") { app.askClaude(.songs, about: track.claudeSeed) }
            Button("Similar Artists") { app.askClaude(.artists, about: track.user.username) }
        }
        if let permalink = track.permalinkUrl {
            Divider()
            Button("Open on SoundCloud") { openOnSoundCloud(permalink) }
            Button("Copy Link") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(permalink, forType: .string)
            }
        }
    }
}

/// A `TrackTable` over a paginated feed, with loading, empty and error states.
struct FeedTrackTable<Item: Sendable>: View {
    let feed: Feed<Item>
    let track: (Item) -> Track
    let reposter: (Item) -> TrackUser?
    let emptyTitle: String
    let emptySymbol: String
    let emptyMessage: String

    init(
        feed: Feed<Item>,
        track: @escaping (Item) -> Track,
        reposter: @escaping (Item) -> TrackUser?,
        emptyTitle: String,
        emptySymbol: String,
        emptyMessage: String
    ) {
        self.feed = feed
        self.track = track
        self.reposter = reposter
        self.emptyTitle = emptyTitle
        self.emptySymbol = emptySymbol
        self.emptyMessage = emptyMessage
    }

    var body: some View {
        Group {
            if !feed.items.isEmpty {
                TrackTable(
                    tracks: feed.items.map(track),
                    onReachEnd: feed.hasMore ? loadMore : nil,
                    reposters: feed.items.map(reposter)
                )
            } else if !feed.hasLoaded || feed.isLoading {
                ProgressView()
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if let error = feed.errorMessage {
                LoadErrorView(message: error) { Task { await feed.reload() } }
            } else {
                ContentUnavailableView(emptyTitle, systemImage: emptySymbol, description: Text(emptyMessage))
            }
        }
        .task { await feed.loadIfNeeded() }
    }

    private func loadMore() {
        Task { await feed.loadMore() }
    }
}

extension FeedTrackTable where Item == Track {
    init(feed: Feed<Track>, emptyTitle: String, emptySymbol: String, emptyMessage: String) {
        self.init(
            feed: feed,
            track: { $0 },
            reposter: { _ in nil },
            emptyTitle: emptyTitle,
            emptySymbol: emptySymbol,
            emptyMessage: emptyMessage
        )
    }
}
