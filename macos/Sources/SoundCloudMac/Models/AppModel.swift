// SPDX-License-Identifier: MPL-2.0

import Foundation
import Observation
import SoundCloudCore

enum SidebarItem: Hashable {
    case home
    case likes
    case history
    case search
    case recommendations
    case claude
    case artist(UInt64)
}

struct RecentArtist: Codable, Hashable, Identifiable {
    let id: UInt64
    var username: String
    var avatarUrl: String?
}

struct AppAlert: Identifiable {
    let id = UUID()
    let title: String
    let message: String
}

/// App-wide state: who is signed in, navigation, and the user's library.
@MainActor @Observable
final class AppModel {
    enum AuthState: Equatable {
        case signedOut
        case signingIn
        case signedIn
        case failed(String)
    }

    private static let maxRecentArtists = 10

    // MARK: Account

    private(set) var auth: AuthState = .signedOut
    private(set) var me: User?
    @ObservationIgnored private var client: SoundCloudClient?
    /// The last token tried, so a failed sign-in (e.g. while offline) can be retried.
    @ObservationIgnored private var lastToken: String?

    // MARK: Navigation

    var selection: SidebarItem? = .home
    var showQueue = false
    /// Incremented to ask the search page to focus its field.
    private(set) var searchFocusRequest = 0
    private(set) var recentArtists: [RecentArtist]
    var alert: AppAlert?

    // MARK: Library

    private(set) var likes = Feed<Track>.empty
    private(set) var history = Feed<Track>.empty
    private(set) var recommendations = Feed<Playlist>.empty
    /// Tracks known to be liked: the loaded pages of likes plus likes made in this session.
    private(set) var likedTrackIDs: Set<UInt64> = []
    let search = SearchModel()
    let claude = ClaudeModel()
    /// Album or playlist whose tracks are being fetched before playing.
    private(set) var loadingCollectionID: UInt64?
    @ObservationIgnored private var artists: [UInt64: ArtistModel] = [:]

    // MARK: Playback

    let player: PlayerModel
    let scrobbling: ScrobblingSettings

    init() {
        let player = PlayerModel()
        self.player = player
        scrobbling = ScrobblingSettings(player: player)
        recentArtists = Preferences.recentArtists

        if let token = Keychain.read(.oauthToken) {
            signIn(token: token)
        }
    }

    // MARK: Signing in and out

    func signIn(token rawToken: String) {
        let token = rawToken.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !token.isEmpty, auth != .signingIn else { return }
        lastToken = token
        auth = .signingIn

        let client = SoundCloudClient(oauthToken: token)
        Task {
            do {
                let me = try await client.me()
                Keychain.save(token, for: .oauthToken)
                didSignIn(client: client, me: me)
            } catch {
                auth = .failed(error.localizedDescription)
            }
        }
    }

    func retrySignIn() {
        guard let lastToken else { return signOut() }
        signIn(token: lastToken)
    }

    func signOut() {
        player.reset()
        player.setClient(nil)
        Keychain.delete(.oauthToken)
        client = nil
        lastToken = nil
        me = nil
        likes = .empty
        history = .empty
        recommendations = .empty
        likedTrackIDs = []
        artists = [:]
        search.reset()
        claude.reset()
        selection = .home
        showQueue = false
        auth = .signedOut
    }

    private func didSignIn(client: SoundCloudClient, me: User) {
        self.client = client
        self.me = me
        player.setClient(client)

        let userID = me.id
        likes = Feed { next in
            let page = try await client.likes(userId: userID, nextHref: next)
            return (page.tracks, page.nextHref)
        }
        likes.onPageLoaded = { [weak self] tracks in
            self?.likedTrackIDs.formUnion(tracks.map(\.id))
        }
        history = Feed { next in
            let page = try await client.history(nextHref: next)
            return (page.tracks, page.nextHref)
        }
        recommendations = Feed { _ in
            (try await client.recommendations(), nil)
        }

        auth = .signedIn
        // Load the first page of likes straight away so like buttons show the right state
        Task { await likes.loadIfNeeded() }
    }

    // MARK: Likes

    func isLiked(_ track: Track) -> Bool {
        likedTrackIDs.contains(track.id)
    }

    /// Like or unlike a track, updating the UI immediately and undoing it if the request fails.
    func toggleLike(_ track: Track) {
        guard let client else { return }
        let id = track.id
        let wasLiked = likedTrackIDs.contains(id)
        if wasLiked {
            likedTrackIDs.remove(id)
        } else {
            likedTrackIDs.insert(id)
        }

        Task {
            do {
                if wasLiked {
                    try await client.unlikeTrack(trackId: id)
                } else {
                    try await client.likeTrack(trackId: id)
                }
            } catch {
                if wasLiked {
                    likedTrackIDs.insert(id)
                } else {
                    likedTrackIDs.remove(id)
                }
                alert = AppAlert(
                    title: wasLiked ? "Couldn't Unlike Track" : "Couldn't Like Track",
                    message: error.localizedDescription
                )
            }
        }
    }

    // MARK: Navigation

    func showArtist(_ user: TrackUser) {
        showArtist(id: user.id, username: user.username, avatarUrl: user.avatarUrl)
    }

    func showArtist(_ user: User) {
        showArtist(id: user.id, username: user.username, avatarUrl: user.avatarUrl)
    }

    /// Open an artist's page and move them to the top of Recent Artists.
    func showArtist(id: UInt64, username: String, avatarUrl: String?) {
        var recents = recentArtists.filter { $0.id != id }
        recents.insert(RecentArtist(id: id, username: username, avatarUrl: avatarUrl), at: 0)
        recentArtists = Array(recents.prefix(Self.maxRecentArtists))
        Preferences.recentArtists = recentArtists
        selection = .artist(id)
    }

    func removeRecentArtist(_ id: UInt64) {
        recentArtists.removeAll { $0.id == id }
        Preferences.recentArtists = recentArtists
        if selection == .artist(id) {
            selection = .home
        }
    }

    /// The (cached) model for an artist page, so switching between artists is instant.
    func artistModel(for id: UInt64) -> ArtistModel? {
        guard let client else { return nil }
        if let model = artists[id] {
            return model
        }
        let recent = recentArtists.first { $0.id == id }
        let model = ArtistModel(id: id, name: recent?.username, avatarUrl: recent?.avatarUrl, client: client)
        artists[id] = model
        return model
    }

    func focusSearch() {
        selection = .search
        searchFocusRequest += 1
    }

    func submitSearch() {
        guard let client else { return }
        search.submit(client: client)
    }

    // MARK: Claude

    /// Ask Claude the question on the Claude page.
    func askClaude() {
        guard let client else { return }
        claude.ask(client: client, likes: likes.items)
    }

    /// Open the Claude page and ask for more like `seed`, e.g. songs like a track.
    func askClaude(_ mode: ClaudeMode, about seed: String) {
        guard let client else { return }
        selection = .claude
        claude.ask(mode, about: seed, client: client, likes: likes.items)
    }

    // MARK: Playing

    /// Fetch every track in an album or playlist and play it from the start.
    func playCollection(id: UInt64) {
        guard let client, loadingCollectionID == nil else { return }
        loadingCollectionID = id
        Task {
            defer { loadingCollectionID = nil }
            do {
                let tracks = try await client.playlistTracks(playlistId: id)
                if tracks.isEmpty {
                    alert = AppAlert(title: "Nothing to Play", message: "None of the tracks in this playlist can be played.")
                } else {
                    player.play(tracks, startingAt: 0)
                }
            } catch {
                alert = AppAlert(title: "Couldn't Load Tracks", message: error.localizedDescription)
            }
        }
    }
}

/// The search page's query and results, kept while navigating elsewhere.
@MainActor @Observable
final class SearchModel {
    var query = ""
    private(set) var submittedQuery = ""
    private(set) var results: Feed<User>?

    func submit(client: SoundCloudClient) {
        let query = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !query.isEmpty else { return }
        submittedQuery = query
        let feed = Feed<User> { next in
            let page = try await client.searchUsers(query: query, nextHref: next)
            return (page.users, page.nextHref)
        }
        results = feed
        Task { await feed.loadIfNeeded() }
    }

    func reset() {
        query = ""
        submittedQuery = ""
        results = nil
    }
}
