// SPDX-License-Identifier: MPL-2.0

import AppKit
import SoundCloudCore
import SwiftUI

/// Recommendations from Claude, asked through the Claude Code CLI (`claude -p`) and found
/// on SoundCloud so they can be played.
struct ClaudeView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        let claude = app.claude
        Group {
            if claude.cliPath == nil {
                ClaudeNotInstalledView(model: claude)
            } else {
                VStack(spacing: 0) {
                    ClaudeForm(model: claude)
                        .padding(16)
                    Divider()
                    ClaudeResults(model: claude)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
        }
        .navigationTitle("Claude")
    }
}

private struct ClaudeNotInstalledView: View {
    let model: ClaudeModel

    var body: some View {
        ContentUnavailableView {
            Label("Claude Code Isn't Installed", systemImage: "terminal")
        } description: {
            Text("This page asks the Claude Code CLI for recommendations, using your own Claude account. Install it, run `claude` once in Terminal to sign in, then check again.")
        } actions: {
            Link("Get Claude Code", destination: URL(string: "https://claude.com/claude-code")!)
            Button("Check Again", action: model.checkForCLI)
        }
    }
}

// MARK: - Question

private struct ClaudeForm: View {
    @Bindable var model: ClaudeModel
    @Environment(AppModel.self) private var app
    @Environment(PlayerModel.self) private var player
    private enum Field { case question, twist }
    @FocusState private var focusedField: Field?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Picker("Ask for", selection: $model.mode) {
                ForEach(ClaudeMode.allCases) { mode in
                    Text(mode.label).tag(mode)
                }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .fixedSize()

            questionField

            HStack(alignment: .top, spacing: 8) {
                TextField("Twist (optional)", text: $model.twist, prompt: Text("Twist (optional), e.g. “someone modern”"))
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 280)
                    .focused($focusedField, equals: .twist)
                    .onSubmit(ask)
                FlowLayout(spacing: 6) {
                    ForEach(ClaudeModel.suggestedTwists, id: \.self) { twist in
                        TwistChip(title: twist, isSelected: model.twist == twist) {
                            model.twist = model.twist == twist ? "" : twist
                        }
                    }
                }
            }

            HStack(spacing: 12) {
                Toggle("Consider my likes", isOn: $model.includeLikes)
                    .toggleStyle(.checkbox)
                    .help("Send your most recently liked tracks to Claude, so it can match your taste and skip what you already know")
                Spacer()
                if model.isAsking {
                    ProgressView().controlSize(.small)
                    Button("Cancel", action: model.cancel)
                }
                Button(action: ask) {
                    Label("Ask Claude", systemImage: "wand.and.stars")
                }
                .buttonStyle(.borderedProminent)
                .disabled(!model.canAsk)
            }
        }
        // Leave the fields, so Space plays and pauses again
        .onExitCommand { focusedField = nil }
        // Coming back to earlier answers leaves Space for playback
        .onAppear { if model.text.isEmpty { focusedField = .question } }
        .onChange(of: model.mode) { focusedField = .question }
    }

    /// Ask, and leave the fields so Space goes back to playing and pausing
    private func ask() {
        focusedField = nil
        app.askClaude()
    }

    private var questionField: some View {
        HStack(spacing: 8) {
            Image(systemName: model.mode.symbol)
                .foregroundStyle(.secondary)
                .frame(width: 18)
            TextField(model.mode.label, text: $model.text, prompt: Text(model.mode.placeholder), axis: .vertical)
                .textFieldStyle(.plain)
                .font(.title3)
                .lineLimit(model.mode == .anything ? 1...4 : 1...1)
                .focused($focusedField, equals: .question)
                .onSubmit(ask)
            if let seed = nowPlayingSeed, model.text != seed {
                Button {
                    model.text = seed
                } label: {
                    Label("Now Playing", systemImage: "play.circle")
                }
                .buttonStyle(.borderless)
                .help("Use “\(seed)”")
            }
            if !model.text.isEmpty {
                Button {
                    model.text = ""
                    focusedField = .question
                } label: {
                    Image(systemName: "xmark.circle.fill").foregroundStyle(.secondary)
                }
                .buttonStyle(.borderless)
                .help("Clear")
            }
        }
        .padding(10)
        .background(.quaternary.opacity(0.6), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }

    /// The playing track (or its artist), for the modes it makes sense in
    private var nowPlayingSeed: String? {
        guard let track = player.currentTrack else { return nil }
        return switch model.mode {
        case .songs: track.claudeSeed
        case .artists: track.user.username
        case .anything, .albums: nil
        }
    }
}

private struct TwistChip: View {
    let title: String
    let isSelected: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Text(title)
                .font(.callout)
                .padding(.horizontal, 10)
                .padding(.vertical, 4)
                .foregroundStyle(isSelected ? Color.white : Color.primary)
                .background(
                    isSelected ? AnyShapeStyle(Color.soundCloud) : AnyShapeStyle(.quaternary.opacity(0.6)),
                    in: Capsule()
                )
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
    }
}

/// Lays out its subviews in rows, starting a new row when the next one doesn't fit.
private struct FlowLayout: Layout {
    var spacing: CGFloat

    private struct Row {
        var indices: [Int] = []
        var width: CGFloat = 0
        var height: CGFloat = 0
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let rows = rows(of: subviews, fitting: proposal.width ?? .infinity)
        let height = rows.map(\.height).reduce(0, +) + spacing * CGFloat(max(rows.count - 1, 0))
        return CGSize(width: rows.map(\.width).max() ?? 0, height: height)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var y = bounds.minY
        for row in rows(of: subviews, fitting: bounds.width) {
            var x = bounds.minX
            for index in row.indices {
                let size = subviews[index].sizeThatFits(.unspecified)
                subviews[index].place(at: CGPoint(x: x, y: y), proposal: ProposedViewSize(size))
                x += size.width + spacing
            }
            y += row.height + spacing
        }
    }

    private func rows(of subviews: Subviews, fitting width: CGFloat) -> [Row] {
        var rows: [Row] = []
        var row = Row()
        for index in subviews.indices {
            let size = subviews[index].sizeThatFits(.unspecified)
            if !row.indices.isEmpty, row.width + spacing + size.width > width {
                rows.append(row)
                row = Row()
            }
            row.width += (row.indices.isEmpty ? 0 : spacing) + size.width
            row.height = max(row.height, size.height)
            row.indices.append(index)
        }
        if !row.indices.isEmpty { rows.append(row) }
        return rows
    }
}

// MARK: - Answer

private struct ClaudeResults: View {
    let model: ClaudeModel
    @Environment(AppModel.self) private var app

    var body: some View {
        if model.isAsking {
            VStack(spacing: 10) {
                ProgressView()
                Text("Asking Claude…").foregroundStyle(.secondary)
                Text("This usually takes 10 to 20 seconds.")
                    .font(.caption)
                    .foregroundStyle(.tertiary)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else if let message = model.errorMessage {
            ContentUnavailableView {
                Label("Claude Couldn't Answer", systemImage: "exclamationmark.triangle")
            } description: {
                Text(message)
            } actions: {
                Button("Try Again", action: app.askClaude)
            }
        } else if let answer = model.answer {
            if answer.picks.isEmpty {
                ContentUnavailableView(
                    "No Recommendations",
                    systemImage: "wand.and.stars",
                    description: Text("Claude didn't recommend anything. Try asking another way.")
                )
            } else {
                AnswerList(answer: answer)
            }
        } else {
            ContentUnavailableView(
                "Ask Claude",
                systemImage: "wand.and.stars",
                description: Text("Describe what you want to hear, or pick a song, album or artist and get more like it. Add a twist, such as “someone modern”, to steer the picks.")
            )
        }
    }
}

private struct AnswerList: View {
    let answer: ClaudeAnswer
    @Environment(AppModel.self) private var app

    var body: some View {
        let tracks = answer.tracks
        ScrollView {
            VStack(alignment: .leading, spacing: 0) {
                HStack(alignment: .firstTextBaseline, spacing: 12) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(answer.heading)
                            .font(.title2.bold())
                            .lineLimit(2)
                        if let twist = answer.twist {
                            Label(twist, systemImage: "dial.medium")
                                .foregroundStyle(.secondary)
                        }
                    }
                    Spacer()
                    if answer.picks.contains(where: { $0.recommendation.kind == .track }) {
                        Button {
                            app.player.play(tracks, startingAt: 0)
                        } label: {
                            Label("Play All", systemImage: "play.fill")
                        }
                        .disabled(tracks.isEmpty)
                        .help(tracks.isEmpty ? "Finding the songs on SoundCloud…" : "Play the \(tracks.count) songs found on SoundCloud")
                    }
                }
                .padding(.bottom, 8)

                ForEach(Array(answer.picks.enumerated()), id: \.element.id) { index, pick in
                    if index > 0 { Divider() }
                    PickRow(pick: pick, answer: answer)
                }
            }
            .padding(24)
            .frame(maxWidth: 960, alignment: .leading)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

/// One recommendation: Claude's reason, and its match on SoundCloud with ways to play it.
private struct PickRow: View {
    let pick: ClaudePick
    let answer: ClaudeAnswer
    @Environment(AppModel.self) private var app

    var body: some View {
        let rec = pick.recommendation
        HStack(alignment: .top, spacing: 14) {
            artwork
                .frame(width: 64, height: 64)

            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(pick.title)
                        .font(.headline)
                    if let year = rec.year {
                        Text(String(year)).foregroundStyle(.secondary)
                    }
                    KindBadge(kind: rec.kind)
                }
                if rec.kind != .artist {
                    Text(rec.artist).foregroundStyle(.secondary)
                }
                Text(rec.reason)
                    .font(.callout)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.top, 2)
                matchNote
                if let starterTitle = rec.starterAlbum {
                    StarterAlbumRow(title: starterTitle, match: pick.starter)
                        .padding(.top, 4)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            actions
        }
        .padding(.vertical, 12)
        .contentShape(Rectangle())
        .contextMenu { menu }
    }

    @ViewBuilder private var artwork: some View {
        switch pick.match {
        case let .track(track):
            ArtworkView(url: artworkURL(track.artworkUrl ?? track.user.avatarUrl, size: .medium))
        case let .album(album):
            ArtworkView(url: artworkURL(album.artworkUrl, size: .medium), placeholder: "square.stack")
        case let .artist(user):
            ArtworkView(url: artworkURL(user.avatarUrl, size: .medium), placeholder: "person.fill", circular: true)
        case .searching, .notFound, .failed:
            ArtworkView(url: nil, placeholder: placeholderSymbol, circular: pick.recommendation.kind == .artist)
        }
    }

    private var placeholderSymbol: String {
        switch pick.recommendation.kind {
        case .track: "music.note"
        case .album: "square.stack"
        case .artist: "person.fill"
        }
    }

    /// What was found, when it isn't obviously the same thing, or why nothing was
    @ViewBuilder private var matchNote: some View {
        switch pick.match {
        case .searching:
            HStack(spacing: 6) {
                ProgressView().controlSize(.mini)
                Text("Finding on SoundCloud…")
            }
            .font(.caption)
            .foregroundStyle(.secondary)
        case let .track(track):
            uploadNote(title: track.title, uploader: track.user.username)
        case let .album(album):
            uploadNote(title: album.title, uploader: album.user.username)
        case .artist:
            EmptyView()
        case .notFound:
            Label("Not found on SoundCloud", systemImage: "questionmark.circle")
                .font(.caption)
                .foregroundStyle(.secondary)
        case let .failed(message):
            Label(message, systemImage: "exclamationmark.triangle")
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(2)
        }
    }

    /// e.g. "On SoundCloud: Beartooth - I Made It [Official Audio] · Red Bull Records"
    @ViewBuilder private func uploadNote(title: String, uploader: String) -> some View {
        let rec = pick.recommendation
        let same = title.localizedCaseInsensitiveCompare(pick.title) == .orderedSame
            && uploader.localizedCaseInsensitiveCompare(rec.artist) == .orderedSame
        if !same {
            Text("On SoundCloud: \(title) · \(uploader)")
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .help("\(title) · \(uploader)")
        }
    }

    @ViewBuilder private var actions: some View {
        HStack(spacing: 10) {
            switch pick.match {
            case let .track(track):
                LikeButton(track: track)
                Button {
                    play(track)
                } label: {
                    Image(systemName: "play.circle.fill")
                        .font(.system(size: 26))
                        .foregroundStyle(Color.soundCloud)
                }
                .buttonStyle(.borderless)
                .help("Play")
            case let .album(album):
                Button {
                    app.playCollection(id: album.id)
                } label: {
                    if app.loadingCollectionID == album.id {
                        ProgressView().controlSize(.small).frame(width: 26, height: 26)
                    } else {
                        Image(systemName: "play.circle.fill")
                            .font(.system(size: 26))
                            .foregroundStyle(Color.soundCloud)
                    }
                }
                .buttonStyle(.borderless)
                .help("Play")
            case let .artist(user):
                Button("View Artist") { app.showArtist(user) }
            case .notFound:
                if let url = pick.searchURL {
                    Link("Search SoundCloud", destination: url)
                }
            case .failed:
                Button("Try Again") { Task { await pick.find() } }
            case .searching:
                EmptyView()
            }
        }
        .frame(minHeight: 64)
    }

    @ViewBuilder private var menu: some View {
        let rec = pick.recommendation
        switch pick.match {
        case let .track(track):
            Button("Play") { play(track) }
            Button(app.isLiked(track) ? "Unlike" : "Like") { app.toggleLike(track) }
            Divider()
        case let .album(album):
            Button("Play") { app.playCollection(id: album.id) }
            Divider()
        case let .artist(user):
            Button("View Artist") { app.showArtist(user) }
            if case let .found(album) = pick.starter {
                Button("Play \(album.title)") { app.playCollection(id: album.id) }
            }
            Divider()
        case .searching, .notFound, .failed:
            EmptyView()
        }

        Button("More Like This") { app.askClaude(ClaudeMode(rec.kind), about: pick.seed) }
        if rec.kind != .artist {
            Button("Artists Like \(rec.artist)") { app.askClaude(.artists, about: rec.artist) }
        }

        Divider()
        if let permalink = permalink {
            Button("Open on SoundCloud") { openOnSoundCloud(permalink) }
        } else if let url = pick.searchURL {
            Button("Search on SoundCloud") { NSWorkspace.shared.open(url) }
        }
    }

    private var permalink: String? {
        switch pick.match {
        case let .track(track): track.permalinkUrl
        case let .album(album): album.permalinkUrl
        case let .artist(user): user.permalinkUrl
        case .searching, .notFound, .failed: nil
        }
    }

    /// Play the recommended songs found so far, starting from this one
    private func play(_ track: Track) {
        let tracks = answer.tracks
        let index = tracks.firstIndex { $0.id == track.id } ?? 0
        app.player.play(tracks, startingAt: index)
    }
}

/// The fan-favourite album Claude suggests starting an artist with, playable once it's
/// found on SoundCloud.
private struct StarterAlbumRow: View {
    let title: String
    let match: ClaudePick.StarterMatch?
    @Environment(AppModel.self) private var app

    var body: some View {
        HStack(spacing: 8) {
            ArtworkView(url: artworkURL(album?.artworkUrl, size: .small), placeholder: "square.stack")
                .frame(width: 32, height: 32)
            VStack(alignment: .leading, spacing: 1) {
                Text("Start with")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Text(title)
                    .font(.callout.weight(.medium))
                    .lineLimit(1)
                    .help(title)
            }
            status
        }
    }

    private var album: Album? {
        if case let .found(album) = match { album } else { nil }
    }

    @ViewBuilder private var status: some View {
        switch match {
        case let .found(album):
            Button {
                app.playCollection(id: album.id)
            } label: {
                if app.loadingCollectionID == album.id {
                    ProgressView().controlSize(.small)
                } else {
                    Image(systemName: "play.circle.fill")
                        .font(.system(size: 20))
                        .foregroundStyle(Color.soundCloud)
                }
            }
            .buttonStyle(.borderless)
            .help("Play \(album.title)")
        case .searching, nil:
            ProgressView().controlSize(.mini)
        case .notFound:
            Text("Not on SoundCloud")
                .font(.caption)
                .foregroundStyle(.tertiary)
        }
    }
}

private struct KindBadge: View {
    let kind: RecommendationKind

    var body: some View {
        Text(label)
            .font(.caption2.weight(.medium))
            .textCase(.uppercase)
            .foregroundStyle(.secondary)
            .padding(.horizontal, 5)
            .padding(.vertical, 1)
            .overlay(Capsule().strokeBorder(.tertiary))
    }

    private var label: String {
        switch kind {
        case .track: "Song"
        case .album: "Album"
        case .artist: "Artist"
        }
    }
}
