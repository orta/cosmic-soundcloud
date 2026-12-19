// SPDX-License-Identifier: MPL-2.0

import SoundCloudCore
import SwiftUI

struct ArtistView: View {
    let model: ArtistModel
    @Environment(AppModel.self) private var app

    var body: some View {
        @Bindable var model = model
        VStack(alignment: .leading, spacing: 0) {
            ArtistHeader(model: model)
                .padding([.horizontal, .top], 24)
                .padding(.bottom, 16)

            Picker("Show", selection: $model.tab) {
                Text("Albums").tag(ArtistTab.albums)
                Text("Tracks").tag(ArtistTab.tracks)
                Text("About").tag(ArtistTab.about)
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .fixedSize()
            .padding(.horizontal, 24)
            .padding(.bottom, 12)

            Divider()

            switch model.tab {
            case .albums:
                ArtistAlbums(model: model)
            case .tracks:
                FeedTrackTable(
                    feed: model.tracks,
                    emptyTitle: "No Tracks",
                    emptySymbol: "waveform",
                    emptyMessage: "\(model.name) hasn't uploaded any tracks."
                )
            case .about:
                ArtistAboutView(model: model)
            }
        }
        .navigationTitle(model.name)
        .task { await model.load() }
        // Claude takes a while, so ask while the page is open, and stop on leaving it
        .onAppear { model.askAboutIfNeeded(likes: app.likes.items) }
        .onDisappear { model.cancelAbout() }
    }
}

private struct ArtistHeader: View {
    let model: ArtistModel
    @Environment(AppModel.self) private var app

    var body: some View {
        HStack(spacing: 18) {
            ArtworkView(url: artworkURL(model.avatarUrl, size: .medium), placeholder: "person.fill", circular: true)
                .frame(width: 88, height: 88)
            VStack(alignment: .leading, spacing: 6) {
                Text(model.name)
                    .font(.largeTitle.bold())
                    .lineLimit(1)
                if let user = model.user {
                    HStack(spacing: 12) {
                        Text(Format.artistStats(tracks: user.trackCount, followers: user.followersCount))
                            .foregroundStyle(.secondary)
                        if let profile = user.permalinkUrl.flatMap(URL.init(string:)) {
                            Link(destination: profile) {
                                Label("SoundCloud", systemImage: "arrow.up.right.square")
                            }
                        }
                        Button {
                            app.askClaude(.artists, about: model.name)
                        } label: {
                            Label("Similar Artists", systemImage: "wand.and.stars")
                        }
                        .buttonStyle(.link)
                        .help("Ask Claude for artists like \(model.name)")
                        if app.player.dj != nil {
                            Button {
                                app.player.requestFromDJ(.init(user))
                            } label: {
                                Label("Request", systemImage: "opticaldisc")
                            }
                            .buttonStyle(.link)
                            .help("Ask the DJ to play something by \(model.name)")
                        }
                    }
                } else if let error = model.errorMessage {
                    Text(error).foregroundStyle(.secondary)
                } else {
                    ProgressView().controlSize(.small)
                }
            }
        }
    }
}

private struct ArtistAlbums: View {
    let model: ArtistModel
    @Environment(AppModel.self) private var app

    var body: some View {
        @Bindable var model = model
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                HStack {
                    Text(model.albumsHeading).font(.headline)
                    Spacer()
                    Picker("Show", selection: $model.albumFilter) {
                        ForEach(AlbumFilter.allCases) { filter in
                            Text(filter.label).tag(filter)
                        }
                    }
                    .fixedSize()
                }

                if !model.albumsLoaded {
                    ProgressView().frame(maxWidth: .infinity)
                } else if model.filteredAlbums.isEmpty {
                    Text("No \(model.albumFilter.label.lowercased()) found.")
                        .foregroundStyle(.secondary)
                } else {
                    CardGrid {
                        ForEach(model.filteredAlbums) { album in
                            CollectionCard(
                                title: album.title,
                                subtitle: subtitle(for: album),
                                artworkURL: artworkURL(album.artworkUrl, size: .medium),
                                isLoading: app.loadingCollectionID == album.id
                            ) {
                                app.playCollection(id: album.id)
                            }
                            .contextMenu { AlbumMenuItems(album: album) }
                        }
                    }
                }
            }
            .padding(24)
        }
    }

    /// "2024 · 12 tracks"
    private func subtitle(for album: Album) -> String {
        let tracks = album.trackCount == 1 ? "1 track" : "\(album.trackCount) tracks"
        guard let year = album.releaseYear else { return tracks }
        return "\(year) · \(tracks)"
    }
}
