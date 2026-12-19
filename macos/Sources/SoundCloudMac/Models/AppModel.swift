// SPDX-License-Identifier: MPL-2.0

import Foundation
import Observation
import SoundCloudCore

enum SidebarItem: Hashable {
    case home
    case feed
    case likes
    case history
    case following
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
        /// SoundCloud stopped accepting the saved sign-in
        case expired
        /// Signing in failed for another reason, such as being offline
        case failed(String)
    }

    private static let maxRecentArtists = 10

    // MARK: Account

    private(set) var auth: AuthState = .signedOut
    private(set) var me: User?
    @ObservationIgnored private var client: SoundCloudClient?
    /// The client of the last sign-in, so a failed one (e.g. while offline) can be retried.
    /// It holds the latest tokens: the ones signed in with may have been renewed already.
    @ObservationIgnored private var signingInClient: SoundCloudClient?
    /// Saves the tokens whenever the client renews them
    @ObservationIgnored private var sessionStore: SessionStore?
    /// Whether the sign-in in progress uses the tokens saved at an earlier launch
    @ObservationIgnored private var signingInWithSavedTokens = false
    /// Why SoundCloud turned down the tokens pasted into the sign-in screen
    private(set) var signInError: String?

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
    /// Tracks the people the user follows posted or reposted
    private(set) var feed = Feed<FeedItem>.empty
    private(set) var following = Feed<User>.empty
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
            start(token: token, refreshToken: Keychain.read(.refreshToken), saved: true)
        }
    }

    // MARK: Signing in and out

    /// Sign in with soundcloud.com's `oauth_token` cookie, pasted into the sign-in screen.
    /// Its `oauth_refresh_token` cookie renews it, so the sign-in lasts beyond the day the
    /// access token is good for.
    func signIn(token: String, refreshToken: String?) {
        start(token: token, refreshToken: refreshToken, saved: false)
    }

    private func start(token rawToken: String, refreshToken: String?, saved: Bool) {
        let token = rawToken.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !token.isEmpty, auth != .signingIn else { return }

        sessionStore?.invalidate()
        let store = SessionStore(model: self)
        sessionStore = store
        signingInWithSavedTokens = saved
        let client = SoundCloudClient.withRefreshToken(oauthToken: token, refreshToken: refreshToken, observer: store)
        authenticate(client, store: store)
    }

    func retrySignIn() {
        guard let signingInClient, let sessionStore else { return signOut() }
        authenticate(signingInClient, store: sessionStore)
    }

    private func authenticate(_ client: SoundCloudClient, store: SessionStore) {
        guard auth != .signingIn else { return }
        signingInClient = client
        signInError = nil
        auth = .signingIn

        Task {
            do {
                let me = try await client.me()
                store.save(from: client)
                didSignIn(client: client, me: me)
            } catch CoreError.Unauthorized {
                signInWasRejected()
            } catch {
                auth = .failed(error.localizedDescription)
            }
        }
    }

    /// SoundCloud turned down the tokens being signed in with
    private func signInWasRejected() {
        if signingInWithSavedTokens {
            auth = .expired
        } else {
            sessionStore?.invalidate()
            sessionStore = nil
            signingInClient = nil
            signInError = "SoundCloud didn't accept those tokens. Log in again in a new private window and copy them from there."
            auth = .signedOut
        }
    }

    /// SoundCloud stopped accepting the sign-in while the app was using it. What's playing
    /// carries on until signing in again.
    func sessionWasRejected(by store: SessionStore) {
        guard store === sessionStore, auth == .signedIn else { return }
        auth = .expired
    }

    func signOut() {
        player.reset()
        player.setClient(nil)
        sessionStore?.invalidate()
        sessionStore = nil
        Keychain.delete(.oauthToken)
        Keychain.delete(.refreshToken)
        client = nil
        signingInClient = nil
        signInError = nil
        me = nil
        likes = .empty
        history = .empty
        feed = .empty
        following = .empty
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
        feed = Feed { next in
            let page = try await client.feed(nextHref: next)
            return (page.items, page.nextHref)
        }
        following = Feed { next in
            let page = try await client.followings(userId: userID, nextHref: next)
            return (page.users, page.nextHref)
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
        guard let client, let me else { return }
        let userID = me.id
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
                    try await client.unlikeTrack(userId: userID, trackId: id)
                    likes.removeAll { $0.id == id }
                } else {
                    try await client.likeTrack(userId: userID, trackId: id)
                    if !likes.items.contains(where: { $0.id == id }) {
                        likes.prepend(track)
                    }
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

    // MARK: DJ

    /// Start DJ mode from a track, or from the user's likes, and show what it lines up.
    func startDJ(from start: DjStart) {
        guard client != nil else { return }
        claude.checkForCLI()
        guard claude.cliPath != nil else {
            alert = AppAlert(
                title: "The DJ Needs Claude Code",
                message: "Claude picks the songs through the Claude Code CLI. Install it from claude.com/claude-code, then run “claude” once in Terminal to sign in."
            )
            return
        }
        player.startDJ(from: start, likes: likes.items)
        showQueue = true
    }

    // MARK: Playing

    /// Fetch every track in an album or playlist and play it from the start.
    func playCollection(id: UInt64) {
        withCollectionTracks(id: id) { [player] tracks in player.play(tracks, startingAt: 0) }
    }

    /// Queue every track in an album or playlist, after the current track (`next`) or at the end.
    func queueCollection(id: UInt64, next: Bool) {
        withCollectionTracks(id: id) { [player] tracks in
            if next { player.playNext(tracks) } else { player.addToQueue(tracks) }
        }
    }

    private func withCollectionTracks(id: UInt64, then use: @escaping @MainActor ([Track]) -> Void) {
        guard let client, loadingCollectionID == nil else { return }
        loadingCollectionID = id
        Task {
            defer { loadingCollectionID = nil }
            do {
                let tracks = try await client.playlistTracks(playlistId: id)
                if tracks.isEmpty {
                    alert = AppAlert(title: "Nothing to Play", message: "None of the tracks in this playlist can be played.")
                } else {
                    use(tracks)
                }
            } catch {
                alert = AppAlert(title: "Couldn't Load Tracks", message: error.localizedDescription)
            }
        }
    }
}

enum SearchScope: String, CaseIterable, Identifiable {
    case tracks = "Tracks"
    case albums = "Albums"
    case artists = "Artists"

    var id: Self { self }
}

/// The search page's query and results, kept while navigating elsewhere.
@MainActor @Observable
final class SearchModel {
    var query = ""
    var scope = SearchScope.tracks
    private(set) var submittedQuery = ""
    /// Results for the submitted query in each scope. Each loads when it's first shown.
    private(set) var tracks: Feed<Track>?
    private(set) var albums: Feed<Album>?
    private(set) var artists: Feed<User>?

    var hasSubmitted: Bool { tracks != nil }

    func submit(client: SoundCloudClient) {
        let query = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !query.isEmpty else { return }
        submittedQuery = query
        tracks = Feed { next in
            let page = try await client.searchTracks(query: query, nextHref: next)
            return (page.tracks, page.nextHref)
        }
        albums = Feed { next in
            let page = try await client.searchAlbums(query: query, nextHref: next)
            return (page.albums, page.nextHref)
        }
        artists = Feed { next in
            let page = try await client.searchUsers(query: query, nextHref: next)
            return (page.users, page.nextHref)
        }
    }

    func reset() {
        query = ""
        submittedQuery = ""
        tracks = nil
        albums = nil
        artists = nil
    }
}
