// SPDX-License-Identifier: MPL-2.0

import Foundation
import Observation
import SoundCloudCore

enum ArtistTab: Hashable {
    case albums
    case tracks
    /// What Claude can say about them
    case about
}

/// Which kind of release the albums grid shows, matching SoundCloud's `set_type`.
enum AlbumFilter: String, CaseIterable, Identifiable {
    case albums
    case eps
    case singles
    case compilations
    case all

    var id: Self { self }

    var label: String {
        switch self {
        case .albums: "Albums"
        case .eps: "EPs"
        case .singles: "Singles"
        case .compilations: "Compilations"
        case .all: "All Releases"
        }
    }

    private var setType: String? {
        switch self {
        case .albums: "album"
        case .eps: "ep"
        case .singles: "single"
        case .compilations: "compilation"
        case .all: nil
        }
    }

    func matches(_ album: Album) -> Bool {
        guard let setType else { return true }
        return album.setType == setType
    }

    func noun(count: Int) -> String {
        let one = count == 1
        return switch self {
        case .albums: one ? "album" : "albums"
        case .eps: one ? "EP" : "EPs"
        case .singles: one ? "single" : "singles"
        case .compilations: one ? "compilation" : "compilations"
        case .all: one ? "release" : "releases"
        }
    }
}

@MainActor @Observable
final class ArtistModel {
    let id: UInt64
    private(set) var user: User?
    /// De-duplicated by the Rust core; empty releases are dropped here.
    private(set) var albums: [Album] = []
    private(set) var albumsLoaded = false
    private(set) var errorMessage: String?
    let tracks: Feed<Track>
    /// Their most played tracks, which Claude is told about
    private(set) var topTracks: [Track] = []
    var tab: ArtistTab = .albums
    var albumFilter: AlbumFilter = .albums
    /// What Claude says about them, asked in the background while the page is open
    private(set) var about: ArtistAboutState = .notAsked

    /// Shown until the profile loads (from Recent Artists or the link that was clicked).
    @ObservationIgnored private let placeholderName: String?
    @ObservationIgnored private let placeholderAvatarUrl: String?
    @ObservationIgnored private let client: SoundCloudClient
    @ObservationIgnored private var loading: Task<Void, Never>?
    @ObservationIgnored private var aboutTask: Task<Void, Never>?
    @ObservationIgnored private var aboutQuestion: ArtistAboutQuestion?

    init(id: UInt64, name: String?, avatarUrl: String?, client: SoundCloudClient) {
        self.id = id
        self.client = client
        placeholderName = name
        placeholderAvatarUrl = avatarUrl
        tracks = Feed { next in
            let page = try await client.userTracks(userId: id, nextHref: next)
            return (page.tracks, page.nextHref)
        }
    }

    var name: String { user?.username ?? placeholderName ?? "Artist" }
    var avatarUrl: String? { user?.avatarUrl ?? placeholderAvatarUrl }

    var filteredAlbums: [Album] {
        albums.filter(albumFilter.matches)
    }

    /// e.g. "12 albums · 2012–2024"
    var albumsHeading: String {
        let shown = filteredAlbums
        let count = "\(shown.count) \(albumFilter.noun(count: shown.count))"
        let years = shown.compactMap(\.releaseYear)
        guard let first = years.min(), let last = years.max() else { return count }
        return first == last ? "\(count) · \(first)" : "\(count) · \(first)–\(last)"
    }

    /// Load the profile, releases, most played tracks and first page of tracks together.
    /// Runs once: later calls wait for the first.
    func load() async {
        if loading == nil {
            loading = Task { await fetch() }
        }
        await loading?.value
    }

    private func fetch() async {
        let client = client
        let id = id
        let tracks = tracks
        async let fetchedUser = client.user(userId: id)
        async let fetchedAlbums = client.userAlbums(userId: id)
        async let fetchedTopTracks = client.userTopTracks(userId: id)
        async let firstTracks: Void = tracks.loadIfNeeded()

        do {
            user = try await fetchedUser
        } catch {
            errorMessage = error.localizedDescription
        }
        albums = ((try? await fetchedAlbums) ?? []).filter { $0.trackCount > 0 }
        albumsLoaded = true
        // Only Claude uses these, and the latest uploads stand in without them
        topTracks = (try? await fetchedTopTracks) ?? []
        await firstTracks

        // Open on something the artist actually has, unless another tab was picked meanwhile
        if albums.isEmpty {
            if tab == .albums { tab = .tracks }
        } else if !albums.contains(where: albumFilter.matches) {
            albumFilter = .all
        }
    }

    // MARK: About

    /// Ask Claude about the artist, unless it has answered or is already asking.
    func askAboutIfNeeded(likes: [Track]) {
        switch about {
        case .notAsked, .claudeNotInstalled: askAbout(likes: likes)
        case .asking, .answered, .failed: break
        }
    }

    /// Ask Claude about the artist once the page has loaded, replacing any answer.
    /// `likes` let it say how the artist fits the listener's taste.
    func askAbout(likes: [Track]) {
        cancelAbout()
        guard claudeCliPath() != nil else {
            about = .claudeNotInstalled
            return
        }
        about = .asking
        aboutTask = Task {
            await load()
            guard !Task.isCancelled else { return }

            let question = ArtistAboutQuestion(request: aboutRequest(likes: likes))
            aboutQuestion = question
            do {
                let reply = try await question.answer()
                guard aboutQuestion === question else { return }
                let answer = ArtistAboutAnswer(reply, page: self)
                about = .answered(answer)
                // Look for the songs that aren't among the tracks the page knows
                let artist = name
                for pick in answer.deepCuts where pick.isSearching {
                    Task { await pick.find(artist: artist, client: client) }
                }
            } catch CoreError.Cancelled {
                // Left the page, or asked again; whoever cancelled has moved on
            } catch {
                guard aboutQuestion === question else { return }
                about = .failed(error.localizedDescription)
            }
            if aboutQuestion === question {
                aboutQuestion = nil
                aboutTask = nil
            }
        }
    }

    /// Stop asking Claude, as when leaving the page. The next visit asks again.
    func cancelAbout() {
        aboutTask?.cancel()
        aboutTask = nil
        aboutQuestion?.cancel()
        aboutQuestion = nil
        if case .asking = about {
            about = .notAsked
        }
    }

    /// The artist's tracks the page knows: the most played, then the latest uploads
    var knownTracks: [Track] {
        var seen = Set<UInt64>()
        return (topTracks + tracks.items).filter { seen.insert($0.id).inserted }
    }

    private func aboutRequest(likes: [Track]) -> ArtistAboutRequest {
        let theirs = likes.filter { $0.user.id == id }
        let others = likes.filter { $0.user.id != id }
        return ArtistAboutRequest(
            name: name,
            profileUrl: user?.permalinkUrl,
            followers: user?.followersCount ?? 0,
            trackCount: user?.trackCount ?? 0,
            releases: albums.map {
                AboutRelease(id: $0.id, title: $0.title, kind: $0.setType, year: $0.releaseYear, trackCount: $0.trackCount)
            },
            tracks: knownTracks.map { AboutTrack(id: $0.id, title: $0.title, plays: $0.playbackCount) },
            likedTracks: theirs.map(\.title),
            otherLikes: others.map { "\($0.user.username) – \($0.title)" }
        )
    }
}

enum ArtistAboutState {
    case notAsked
    case asking
    case answered(ArtistAboutAnswer)
    case failed(String)
    case claudeNotInstalled
}

/// What Claude says about an artist, with the releases and songs it names found on the page.
struct ArtistAboutAnswer {
    struct Pick {
        let album: Album
        let reason: String
    }

    struct Era: Identifiable {
        let id: Int
        let years: String
        let summary: String
        let albums: [Album]
    }

    let about: ArtistAbout
    let startWith: Pick?
    let eras: [Era]
    let deepCuts: [DeepCutPick]

    @MainActor init(_ about: ArtistAbout, page: ArtistModel) {
        self.about = about
        let albums = Dictionary(page.albums.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let tracks = Dictionary(page.knownTracks.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })

        startWith = about.startWith.flatMap { start in
            albums[start.releaseId].map { Pick(album: $0, reason: start.reason) }
        }
        eras = about.eras.enumerated().map { index, era in
            Era(id: index, years: era.years, summary: era.summary, albums: era.releaseIds.compactMap { albums[$0] })
        }
        deepCuts = about.deepCuts.map { cut in
            DeepCutPick(cut, track: cut.trackId.flatMap { tracks[$0] }, album: cut.releaseId.flatMap { albums[$0] })
        }
    }

    /// The deep cuts found on SoundCloud so far, in Claude's order
    @MainActor var tracks: [Track] { deepCuts.compactMap(\.track) }
}

/// A song Claude says fans love, and its upload on SoundCloud.
@MainActor @Observable
final class DeepCutPick: Identifiable {
    enum Match {
        case searching
        case found(Track)
        case notFound
    }

    let id = UUID()
    let deepCut: AboutDeepCut
    /// The release on the page it's on
    let album: Album?
    private(set) var match: Match

    init(_ deepCut: AboutDeepCut, track: Track?, album: Album?) {
        self.deepCut = deepCut
        self.album = album
        match = track.map(Match.found) ?? .searching
    }

    var track: Track? {
        if case let .found(track) = match { track } else { nil }
    }

    var isSearching: Bool {
        if case .searching = match { true } else { false }
    }

    /// soundcloud.com's own search, for when the app couldn't find it
    func searchURL(artist: String) -> URL? {
        var components = URLComponents(string: "https://soundcloud.com/search/sounds")
        components?.queryItems = [URLQueryItem(name: "q", value: "\(artist) \(deepCut.title)")]
        return components?.url
    }

    /// Look in the album it's on, which is surer than searching: album tracks often don't
    /// come up in search. Then search.
    func find(artist: String, client: SoundCloudClient) async {
        // A failed lookup reads as not found: the link to soundcloud.com's search covers both
        var track: Track?
        if let album {
            track = try? await client.findTrackInCollection(playlistId: album.id, title: deepCut.title)
        }
        if track == nil {
            track = try? await client.findTrack(artist: artist, title: deepCut.title)
        }
        match = track.map(Match.found) ?? .notFound
    }
}
