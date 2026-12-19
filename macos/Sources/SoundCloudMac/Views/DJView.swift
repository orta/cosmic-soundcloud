// SPDX-License-Identifier: MPL-2.0

import SoundCloudCore
import SwiftUI

/// DJ mode, shown in the inspector in place of the queue: the set playing, the next one
/// once it's been picked, requests, and buttons for where the next five songs should go.
struct DJView: View {
    let dj: DjState
    @Environment(PlayerModel.self) private var player

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
                .padding(.horizontal, 16)
                .padding(.vertical, 10)
            Divider()
            songs
            Divider()
            NextFive(dj: dj)
                .padding(16)
        }
    }

    private var header: some View {
        HStack(spacing: 10) {
            Label("DJ", systemImage: "opticaldisc").font(.headline)
            if dj.setNumber > 0 {
                Text("Set \(dj.setNumber)").foregroundStyle(.secondary)
            }
            Spacer()
            Button(action: player.shuffleDJSets) {
                Image(systemName: "shuffle")
            }
            .help("Shuffle what's left of this set")
            Button("Stop", action: player.stopDJ)
                .help("Stop the DJ. The songs lined up stay in the queue.")
        }
        .buttonStyle(.borderless)
    }

    private var songs: some View {
        // The queue and the sets arrive as separate events, so for a moment they can disagree
        let count = player.queue.count
        let start = min(Int(dj.setStart), count)
        let nextStart = dj.nextStart.map { min(max(Int($0), start), count) }

        return List {
            Section {
                SetRows(range: start..<(nextStart ?? count))
            }
            Section("Requests") {
                if dj.requests.isEmpty {
                    Text("Right-click a song, album or artist and choose Request From DJ.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                ForEach(dj.requests, id: \.id) { request in
                    RequestRow(request: request)
                }
                .onMove { source, destination in
                    guard let from = source.first else { return }
                    player.moveDJRequest(from: from, to: destination)
                }
            }
            if let nextStart {
                Section("Next Set") {
                    SetRows(range: nextStart..<count)
                }
            }
        }
        .listStyle(.plain)
    }
}

/// The songs at `range` in the queue, numbered from the start of the set.
private struct SetRows: View {
    let range: Range<Int>
    @Environment(PlayerModel.self) private var player

    var body: some View {
        ForEach(Array(range), id: \.self) { index in
            if player.queue.indices.contains(index) {
                QueueRow(
                    index: index - range.lowerBound,
                    track: player.queue[index],
                    isCurrent: index == player.currentIndex
                ) {
                    player.playQueueItem(at: index)
                }
                // Already played
                .opacity(index < player.currentIndex ?? 0 ? 0.5 : 1)
                .contextMenu {
                    Button("Play") { player.playQueueItem(at: index) }
                    Button("Remove") { player.removeFromQueue(at: index) }
                        .disabled(index == player.currentIndex)
                }
            }
        }
        .onMove { source, destination in
            guard let from = source.first else { return }
            player.moveInQueue(from: range.lowerBound + from, to: range.lowerBound + destination)
        }
    }
}

private struct RequestRow: View {
    let request: DjRequest
    @Environment(PlayerModel.self) private var player

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: symbol)
                .font(.caption)
                .foregroundStyle(.secondary)
                .frame(width: 24, alignment: .trailing)
            VStack(alignment: .leading, spacing: 1) {
                Text(title).lineLimit(1)
                Text(detail)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            Spacer(minLength: 4)
            Text(request.inNextSet ? "Next set" : "Later")
                .font(.caption)
                .foregroundStyle(.secondary)
            Button {
                player.cancelDJRequest(request.id)
            } label: {
                Image(systemName: "xmark.circle.fill").foregroundStyle(.tertiary)
            }
            .buttonStyle(.plain)
            .help("Cancel this request")
            .accessibilityLabel("Cancel request for \(title)")
        }
        .padding(.vertical, 2)
        .help("\(title) · \(detail)")
    }

    private var title: String {
        switch request.item {
        case let .track(track): track.title
        case let .artist(_, name): name
        case let .album(_, title, _): title
        }
    }

    private var detail: String {
        switch request.item {
        case let .track(track): track.user.username
        case .artist: "Any song of theirs"
        case let .album(_, _, artist): "Any song from the album · \(artist)"
        }
    }

    private var symbol: String {
        switch request.item {
        case .track: "music.note"
        case .artist: "music.mic"
        case .album: "square.stack"
        }
    }
}

/// Where the next five songs should go. The chosen one can be changed until they start.
private struct NextFive: View {
    let dj: DjState
    @Environment(PlayerModel.self) private var player

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let note = dj.note {
                Label(note, systemImage: "info.circle")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack(spacing: 8) {
                Text(heading).font(.headline)
                if dj.picking {
                    ProgressView().controlSize(.small)
                }
            }
            // The first five follow on from the opening song, so there's no way to choose yet
            if !isPickingFirstSet {
                FlowLayout(spacing: 6) {
                    ForEach(choices, id: \.self) { direction in
                        ChoiceChip(title: label(direction), isSelected: dj.nextDirection == direction) {
                            player.directDJ(direction)
                        }
                        .help(dj.nextDirection == direction ? "Pick another five" : "Pick the next five this way")
                    }
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var isPickingFirstSet: Bool { dj.setNumber == 0 && dj.picking }

    private var heading: String {
        if isPickingFirstSet { return "Picking the first five…" }
        return dj.picking ? "Picking the next five…" : "Next five"
    }

    private var choices: [DjDirection] {
        [.keepGoing] + dj.directions.map { .toward(label: $0) } + [.surpriseMe]
    }

    private func label(_ direction: DjDirection) -> String {
        switch direction {
        case .keepGoing: "Keep going"
        case .surpriseMe: "Surprise me"
        case let .toward(label): label
        }
    }
}

// MARK: - Menus

/// Ways to start the DJ. Takes the app as a parameter, because menu bar commands don't
/// have it in their environment.
struct StartDJButtons: View {
    let app: AppModel

    var body: some View {
        Button("From This Song") {
            if let track = app.player.currentTrack { app.startDJ(from: .track(track: track)) }
        }
        .disabled(app.player.currentTrack == nil)
        Button("From My Likes") { app.startDJ(from: .likes) }
            .disabled(app.likes.items.isEmpty)
    }
}

/// Context menu actions for starting the DJ from a track, or requesting it.
struct DJTrackButtons: View {
    let track: Track
    @Environment(AppModel.self) private var app

    var body: some View {
        DJRequestButton(item: .track(track: track))
        Button("DJ From Here") { app.startDJ(from: .track(track: track)) }
    }
}

/// Context menu action for requesting something, while the DJ is on.
struct DJRequestButton: View {
    let item: DjRequestItem
    @Environment(AppModel.self) private var app

    var body: some View {
        if app.player.dj != nil {
            Button("Request From DJ") { app.player.requestFromDJ(item) }
        }
    }
}

extension DjRequestItem {
    init(_ album: Album) {
        self = .album(id: album.id, title: album.title, artist: album.user.username)
    }

    init(_ artist: User) {
        self = .artist(id: artist.id, name: artist.username)
    }
}
