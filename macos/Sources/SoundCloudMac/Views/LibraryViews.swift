// SPDX-License-Identifier: MPL-2.0

import SoundCloudCore
import SwiftUI

struct HomeView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 28) {
                if let me = app.me {
                    HStack(spacing: 16) {
                        ArtworkView(url: artworkURL(me.avatarUrl, size: .medium), placeholder: "person.fill", circular: true)
                            .frame(width: 72, height: 72)
                        VStack(alignment: .leading, spacing: 4) {
                            Text("Welcome, \(me.username)!")
                                .font(.largeTitle.bold())
                            if let profile = me.permalinkUrl.flatMap(URL.init(string:)) {
                                Link("View your profile on SoundCloud", destination: profile)
                                    .font(.callout)
                            }
                        }
                    }

                    HStack(spacing: 12) {
                        StatTile(value: me.trackCount, label: "Tracks")
                        StatTile(value: me.playlistCount, label: "Playlists")
                        StatTile(value: me.followersCount, label: "Followers")
                        StatTile(value: me.followingsCount, label: "Following")
                    }
                }

                recentlyLiked
            }
            .padding(24)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .navigationTitle("Home")
    }

    @ViewBuilder private var recentlyLiked: some View {
        let likes = app.likes.items
        if !likes.isEmpty {
            VStack(alignment: .leading, spacing: 12) {
                HStack(alignment: .firstTextBaseline) {
                    Text("Recently Liked").font(.title2.bold())
                    Spacer()
                    Button("Show All") { app.selection = .likes }
                        .buttonStyle(.link)
                }
                CardGrid {
                    ForEach(Array(likes.prefix(12).enumerated()), id: \.offset) { index, track in
                        CollectionCard(
                            title: track.title,
                            artworkURL: artworkURL(track.artworkUrl, size: .medium)
                        ) {
                            app.player.play(likes, startingAt: index)
                        } subtitle: {
                            ArtistLink(user: track.user)
                        }
                    }
                }
            }
        }
    }
}

struct LikesView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        FeedTrackTable(
            feed: app.likes,
            emptyTitle: "No Likes Yet",
            emptySymbol: "heart",
            emptyMessage: "Tracks you like on SoundCloud appear here."
        )
        .navigationTitle("Likes")
        .toolbar {
            ToolbarItem {
                Button {
                    app.startDJ(from: .likes)
                } label: {
                    Label("DJ From My Likes", systemImage: "opticaldisc")
                }
                .disabled(app.likes.items.isEmpty)
                .help("Let Claude pick the songs, five at a time, starting from your likes")
            }
        }
    }
}

struct FeedView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        let feed = app.feed
        FeedTrackTable(
            feed: feed,
            track: \.track,
            reposter: \.repostedBy,
            emptyTitle: "Nothing in Your Feed",
            emptySymbol: "dot.radiowaves.up.forward",
            emptyMessage: "Tracks that the people you follow post or repost appear here."
        )
        .navigationTitle("Feed")
        .toolbar {
            ToolbarItem {
                Button {
                    Task { await feed.reload() }
                } label: {
                    Label("Refresh", systemImage: "arrow.clockwise")
                }
                .disabled(feed.isLoading)
                .help("Check for new tracks")
            }
        }
    }
}

struct FollowingView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        UserFeedList(feed: app.following) {
            ContentUnavailableView(
                "Not Following Anyone",
                systemImage: "person.2",
                description: Text("Artists you follow on SoundCloud appear here.")
            )
        }
        .navigationTitle("Following")
    }
}

struct HistoryView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        FeedTrackTable(
            feed: app.history,
            emptyTitle: "No Listening History",
            emptySymbol: "clock",
            emptyMessage: "Tracks you play on SoundCloud appear here."
        )
        .navigationTitle("History")
    }
}

struct RecommendationsView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        let feed = app.recommendations
        Group {
            if !feed.items.isEmpty {
                ScrollView {
                    CardGrid {
                        ForEach(feed.items) { playlist in
                            CollectionCard(
                                title: playlist.title,
                                subtitle: "\(playlist.trackCount) tracks · \(playlist.user.username)",
                                artworkURL: artworkURL(playlist.artworkUrl, size: .medium),
                                isLoading: app.loadingCollectionID == playlist.id
                            ) {
                                app.playCollection(id: playlist.id)
                            }
                        }
                    }
                    .padding(24)
                }
            } else if !feed.hasLoaded || feed.isLoading {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if let error = feed.errorMessage {
                LoadErrorView(message: error) { Task { await feed.reload() } }
            } else {
                ContentUnavailableView(
                    "No Recommendations",
                    systemImage: "sparkles",
                    description: Text("SoundCloud didn't suggest any playlists.")
                )
            }
        }
        .navigationTitle("Recommendations")
        .task { await feed.loadIfNeeded() }
    }
}

struct SearchView: View {
    @Environment(AppModel.self) private var app
    @FocusState private var fieldFocused: Bool

    var body: some View {
        @Bindable var search = app.search
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: "magnifyingglass")
                    .foregroundStyle(.secondary)
                TextField("Search for tracks, albums and artists", text: $search.query)
                    .textFieldStyle(.plain)
                    .font(.title3)
                    .focused($fieldFocused)
                    .onSubmit(submitSearch)
                    // Leave the field, so Space plays and pauses again
                    .onExitCommand { fieldFocused = false }
                if !search.query.isEmpty {
                    Button {
                        search.query = ""
                        fieldFocused = true
                    } label: {
                        Image(systemName: "xmark.circle.fill").foregroundStyle(.secondary)
                    }
                    .buttonStyle(.borderless)
                    .help("Clear")
                }
            }
            .padding(10)
            .background(.quaternary.opacity(0.6), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            .padding([.horizontal, .top], 16)

            Picker("Search For", selection: $search.scope) {
                ForEach(SearchScope.allCases) { scope in
                    Text(scope.rawValue).tag(scope)
                }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .fixedSize()
            .padding(12)

            Divider()
            // Fill the rest of the page, so the field stays at the top
            results
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .navigationTitle("Search")
        // Coming back to earlier results leaves Space for playback
        .onAppear { fieldFocused = search.query.isEmpty }
        .onChange(of: app.searchFocusRequest) { fieldFocused = true }
    }

    /// Search, and leave the field so Space goes back to playing and pausing
    private func submitSearch() {
        fieldFocused = false
        app.submitSearch()
    }

    @ViewBuilder private var results: some View {
        let search = app.search
        switch search.scope {
        case .tracks:
            if let feed = search.tracks {
                FeedTrackTable(
                    feed: feed,
                    emptyTitle: "No Tracks",
                    emptySymbol: "magnifyingglass",
                    emptyMessage: "No tracks match “\(search.submittedQuery)”."
                )
                // A new search is a new feed, which needs loading
                .id(ObjectIdentifier(feed))
            } else {
                prompt
            }
        case .albums:
            if let feed = search.albums {
                AlbumResults(feed: feed, query: search.submittedQuery)
                    .id(ObjectIdentifier(feed))
            } else {
                prompt
            }
        case .artists:
            if let feed = search.artists {
                ArtistResults(feed: feed, query: search.submittedQuery)
                    .id(ObjectIdentifier(feed))
            } else {
                prompt
            }
        }
    }

    private var prompt: some View {
        ContentUnavailableView(
            "Search SoundCloud",
            systemImage: "magnifyingglass",
            description: Text("Find tracks, albums and artists.")
        )
    }
}

private struct AlbumResults: View {
    let feed: Feed<Album>
    let query: String
    @Environment(AppModel.self) private var app

    var body: some View {
        Group {
            if !feed.items.isEmpty {
                ScrollView {
                    CardGrid {
                        ForEach(Array(feed.items.enumerated()), id: \.offset) { index, album in
                            CollectionCard(
                                title: album.title,
                                subtitle: subtitle(for: album),
                                artworkURL: artworkURL(album.artworkUrl, size: .medium),
                                isLoading: app.loadingCollectionID == album.id
                            ) {
                                app.playCollection(id: album.id)
                            }
                            .contextMenu { AlbumMenuItems(album: album, showsArtist: true) }
                            .onAppear {
                                if index == feed.items.count - 1 { Task { await feed.loadMore() } }
                            }
                        }
                    }
                    .padding(24)
                    if feed.isLoading {
                        ProgressView().padding(.bottom, 24)
                    }
                }
            } else if !feed.hasLoaded || feed.isLoading {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if let error = feed.errorMessage {
                LoadErrorView(message: error) { Task { await feed.reload() } }
            } else {
                ContentUnavailableView.search(text: query)
            }
        }
        .task { await feed.loadIfNeeded() }
    }

    /// "Artist · 2024"
    private func subtitle(for album: Album) -> String {
        guard let year = album.releaseYear else { return album.user.username }
        return "\(album.user.username) · \(year)"
    }
}

private struct ArtistResults: View {
    let feed: Feed<User>
    let query: String

    var body: some View {
        UserFeedList(feed: feed) {
            ContentUnavailableView.search(text: query)
        }
    }
}

/// A list of users from a paginated feed, with loading, empty and error states.
private struct UserFeedList<Empty: View>: View {
    let feed: Feed<User>
    @ViewBuilder let empty: () -> Empty

    var body: some View {
        Group {
            if !feed.items.isEmpty {
                List {
                    ForEach(Array(feed.items.enumerated()), id: \.offset) { index, user in
                        UserRow(user: user)
                            .onAppear {
                                if index == feed.items.count - 1 { Task { await feed.loadMore() } }
                            }
                    }
                    if feed.isLoading {
                        ProgressView().frame(maxWidth: .infinity)
                    }
                }
            } else if !feed.hasLoaded || feed.isLoading {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if let error = feed.errorMessage {
                LoadErrorView(message: error) { Task { await feed.reload() } }
            } else {
                empty()
            }
        }
        .task { await feed.loadIfNeeded() }
    }
}

private struct UserRow: View {
    let user: User
    @Environment(AppModel.self) private var app

    var body: some View {
        Button {
            app.showArtist(user)
        } label: {
            HStack(spacing: 12) {
                ArtworkView(url: artworkURL(user.avatarUrl, size: .original), placeholder: "person.fill", circular: true)
                    .frame(width: 44, height: 44)
                VStack(alignment: .leading, spacing: 2) {
                    Text(user.username).font(.headline)
                    Text(Format.artistStats(tracks: user.trackCount, followers: user.followersCount))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Image(systemName: "chevron.right").foregroundStyle(.tertiary)
            }
            .padding(.vertical, 4)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .contextMenu {
            Button("Go to \(user.username)") { app.showArtist(user) }
            DJRequestButton(item: .init(user))
        }
    }
}
