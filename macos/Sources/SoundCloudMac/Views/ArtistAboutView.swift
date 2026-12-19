// SPDX-License-Identifier: MPL-2.0

import SoundCloudCore
import SwiftUI

/// The About tab of an artist page: what Claude can say about them, asked through the
/// Claude Code CLI in the background while the page is open.
struct ArtistAboutView: View {
    let model: ArtistModel
    @Environment(AppModel.self) private var app

    var body: some View {
        switch model.about {
        case .notAsked, .asking:
            VStack(spacing: 10) {
                ProgressView()
                Text("Asking Claude about \(model.name)…").foregroundStyle(.secondary)
                Text("This usually takes 20 to 30 seconds.")
                    .font(.caption)
                    .foregroundStyle(.tertiary)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        case .claudeNotInstalled:
            ContentUnavailableView {
                Label("Claude Code Isn't Installed", systemImage: "terminal")
            } description: {
                Text("Claude tells you about artists through the Claude Code CLI, using your own Claude account. Install it, run `claude` once in Terminal to sign in, then check again.")
            } actions: {
                Link("Get Claude Code", destination: URL(string: "https://claude.com/claude-code")!)
                Button("Check Again", action: askAgain)
            }
        case let .failed(message):
            ContentUnavailableView {
                Label("Claude Couldn't Answer", systemImage: "exclamationmark.triangle")
            } description: {
                Text(message)
            } actions: {
                Button("Try Again", action: askAgain)
            }
        case let .answered(answer):
            AboutAnswerView(answer: answer, artist: model.name, askAgain: askAgain)
        }
    }

    private func askAgain() {
        model.askAbout(likes: app.likes.items)
    }
}

private struct AboutAnswerView: View {
    let answer: ArtistAboutAnswer
    let artist: String
    let askAgain: () -> Void

    var body: some View {
        let about = answer.about
        ScrollView {
            VStack(alignment: .leading, spacing: 28) {
                VStack(alignment: .leading, spacing: 12) {
                    if let note = about.identityNote {
                        Callout(symbol: "person.crop.circle.badge.questionmark", tint: .orange) {
                            Text(note)
                        }
                    }
                    familiarityNote(about.familiarity)
                    Text(about.bio)
                        .font(.title3)
                        .fixedSize(horizontal: false, vertical: true)
                    if let forYou = about.forYou {
                        Callout(symbol: "heart.fill", tint: .soundCloud) {
                            VStack(alignment: .leading, spacing: 2) {
                                Text("For You").font(.caption.weight(.semibold)).textCase(.uppercase).foregroundStyle(.secondary)
                                Text(forYou)
                            }
                        }
                    }
                }

                if let start = answer.startWith {
                    AboutSection("Start With") {
                        StartWithRow(pick: start)
                    }
                }

                if !answer.eras.isEmpty {
                    AboutSection("How Their Sound Changed") {
                        VStack(alignment: .leading, spacing: 16) {
                            ForEach(answer.eras) { era in
                                EraRow(era: era)
                            }
                        }
                    }
                }

                if !answer.deepCuts.isEmpty {
                    AboutSection("Deep Cuts", subtitle: "Fan favourites beyond the most played") {
                        VStack(alignment: .leading, spacing: 0) {
                            ForEach(Array(answer.deepCuts.enumerated()), id: \.element.id) { index, pick in
                                if index > 0 { Divider() }
                                DeepCutRow(pick: pick, answer: answer, artist: artist)
                            }
                        }
                    }
                }

                if let scene = about.scene {
                    AboutSection("Scene and Influences") {
                        Text(scene).fixedSize(horizontal: false, vertical: true)
                    }
                }

                if !about.stories.isEmpty {
                    AboutSection("Stories") {
                        VStack(alignment: .leading, spacing: 8) {
                            ForEach(Array(about.stories.enumerated()), id: \.offset) { _, story in
                                HStack(alignment: .firstTextBaseline, spacing: 8) {
                                    Text("•").foregroundStyle(.secondary)
                                    Text(story).fixedSize(horizontal: false, vertical: true)
                                }
                            }
                        }
                    }
                }

                HStack(alignment: .firstTextBaseline) {
                    Label("Claude wrote this from what it already knew, without looking anything up, so it can be wrong.", systemImage: "wand.and.stars")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    Spacer()
                    Button("Ask Again", action: askAgain)
                }
            }
            .textSelection(.enabled)
            .padding(24)
            .frame(maxWidth: 760, alignment: .leading)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    @ViewBuilder private func familiarityNote(_ familiarity: ArtistFamiliarity) -> some View {
        switch familiarity {
        case .wellKnown:
            EmptyView()
        case .somewhatKnown:
            Label("Claude only knows a little about \(artist).", systemImage: "info.circle")
                .font(.callout)
                .foregroundStyle(.secondary)
        case .unknown:
            Label("Claude doesn't know \(artist), so this only describes their SoundCloud page.", systemImage: "questionmark.circle")
                .font(.callout)
                .foregroundStyle(.secondary)
        }
    }
}

private struct AboutSection<Content: View>: View {
    let title: String
    let subtitle: String?
    @ViewBuilder let content: Content

    init(_ title: String, subtitle: String? = nil, @ViewBuilder content: () -> Content) {
        self.title = title
        self.subtitle = subtitle
        self.content = content()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            VStack(alignment: .leading, spacing: 1) {
                Text(title).font(.title3.weight(.semibold))
                if let subtitle {
                    Text(subtitle).font(.callout).foregroundStyle(.secondary)
                }
            }
            content
        }
    }
}

/// Highlighted text, such as a doubt about who the account is
private struct Callout<Content: View>: View {
    let symbol: String
    let tint: Color
    @ViewBuilder let content: Content

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Image(systemName: symbol).foregroundStyle(tint)
            content.fixedSize(horizontal: false, vertical: true)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(tint.opacity(0.1), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }
}

/// The release Claude suggests starting with
private struct StartWithRow: View {
    let pick: ArtistAboutAnswer.Pick

    var body: some View {
        let album = pick.album
        HStack(alignment: .top, spacing: 14) {
            ArtworkView(url: artworkURL(album.artworkUrl, size: .medium), placeholder: "square.stack")
                .frame(width: 72, height: 72)
            VStack(alignment: .leading, spacing: 3) {
                Text(album.title).font(.headline)
                Text(album.kindAndYear)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                Text(pick.reason)
                    .font(.callout)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.top, 2)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            PlayAlbumButton(album: album, size: 26)
                .frame(minHeight: 72)
        }
        .contextMenu { AlbumMenuItems(album: album) }
    }
}

private struct EraRow: View {
    let era: ArtistAboutAnswer.Era

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 16) {
            Text(era.years)
                .font(.headline.monospacedDigit())
                .foregroundStyle(.secondary)
                .frame(width: 96, alignment: .leading)
            VStack(alignment: .leading, spacing: 8) {
                Text(era.summary).fixedSize(horizontal: false, vertical: true)
                if !era.albums.isEmpty {
                    FlowLayout(spacing: 6) {
                        ForEach(era.albums, id: \.id) { album in
                            AlbumChip(album: album)
                        }
                    }
                }
            }
        }
    }
}

/// A release named in the text, which plays when clicked
private struct AlbumChip: View {
    let album: Album
    @Environment(AppModel.self) private var app

    var body: some View {
        Button {
            app.playCollection(id: album.id)
        } label: {
            HStack(spacing: 6) {
                ArtworkView(url: artworkURL(album.artworkUrl, size: .small), placeholder: "square.stack", cornerRadius: 3)
                    .frame(width: 22, height: 22)
                Text(album.title).lineLimit(1)
                if app.loadingCollectionID == album.id {
                    ProgressView().controlSize(.mini)
                } else {
                    Image(systemName: "play.fill")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            }
            .padding(.leading, 3)
            .padding(.trailing, 8)
            .padding(.vertical, 3)
            .background(.quaternary.opacity(0.6), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help("Play \(album.title)")
        .contextMenu { AlbumMenuItems(album: album) }
    }
}

/// A song fans love, playable once it's found on SoundCloud
private struct DeepCutRow: View {
    let pick: DeepCutPick
    let answer: ArtistAboutAnswer
    let artist: String
    @Environment(AppModel.self) private var app

    var body: some View {
        let cut = pick.deepCut
        HStack(alignment: .top, spacing: 12) {
            ArtworkView(url: artworkURL(pick.track?.artworkUrl ?? pick.album?.artworkUrl, size: .small))
                .frame(width: 44, height: 44)
            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(cut.title).font(.headline)
                    if let album = pick.album {
                        Text("from \(album.title)").foregroundStyle(.secondary).lineLimit(1)
                    }
                }
                Text(cut.reason)
                    .font(.callout)
                    .fixedSize(horizontal: false, vertical: true)
                status
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            actions.frame(minHeight: 44)
        }
        .padding(.vertical, 10)
        .contentShape(Rectangle())
        .contextMenu { menu }
    }

    @ViewBuilder private var status: some View {
        switch pick.match {
        case .searching:
            HStack(spacing: 6) {
                ProgressView().controlSize(.mini)
                Text("Finding on SoundCloud…")
            }
            .font(.caption)
            .foregroundStyle(.secondary)
        case .notFound:
            Label("Not found on SoundCloud", systemImage: "questionmark.circle")
                .font(.caption)
                .foregroundStyle(.secondary)
        case .found:
            EmptyView()
        }
    }

    @ViewBuilder private var actions: some View {
        switch pick.match {
        case let .found(track):
            HStack(spacing: 10) {
                LikeButton(track: track)
                Button {
                    play(track)
                } label: {
                    Image(systemName: "play.circle.fill")
                        .font(.system(size: 24))
                        .foregroundStyle(Color.soundCloud)
                }
                .buttonStyle(.borderless)
                .help("Play")
            }
        case .notFound:
            if let album = pick.album {
                PlayAlbumButton(album: album, size: 24)
            } else if let url = pick.searchURL(artist: artist) {
                Link("Search SoundCloud", destination: url)
            }
        case .searching:
            EmptyView()
        }
    }

    @ViewBuilder private var menu: some View {
        if let track = pick.track {
            Button("Play") { play(track) }
            DJTrackButtons(track: track)
            Button(app.isLiked(track) ? "Unlike" : "Like") { app.toggleLike(track) }
            Divider()
            Button("Ask Claude for Similar Songs") { app.askClaude(.songs, about: track.claudeSeed) }
        }
        if let album = pick.album {
            Button("Play \(album.title)") { app.playCollection(id: album.id) }
        }
        if let permalink = pick.track?.permalinkUrl {
            Divider()
            Button("Open on SoundCloud") { openOnSoundCloud(permalink) }
        }
    }

    /// Play the deep cuts found so far, starting from this one
    private func play(_ track: Track) {
        let tracks = answer.tracks
        let index = tracks.firstIndex { $0.id == track.id } ?? 0
        app.player.play(tracks, startingAt: index)
    }
}

/// Plays an album, with a spinner while its tracks load
private struct PlayAlbumButton: View {
    let album: Album
    let size: CGFloat
    @Environment(AppModel.self) private var app

    var body: some View {
        Button {
            app.playCollection(id: album.id)
        } label: {
            if app.loadingCollectionID == album.id {
                ProgressView().controlSize(.small).frame(width: size, height: size)
            } else {
                Image(systemName: "play.circle.fill")
                    .font(.system(size: size))
                    .foregroundStyle(Color.soundCloud)
            }
        }
        .buttonStyle(.borderless)
        .help("Play \(album.title)")
    }
}

private extension Album {
    /// e.g. "Album · 2018"
    var kindAndYear: String {
        let kind = switch setType?.lowercased() {
        case "ep": "EP"
        case let .some(kind) where !kind.isEmpty: kind.capitalized
        default: "Release"
        }
        let tracks = trackCount == 1 ? "1 track" : "\(trackCount) tracks"
        return [kind, releaseYear.map(String.init), tracks].compactMap(\.self).joined(separator: " · ")
    }
}
