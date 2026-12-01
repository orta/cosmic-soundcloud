// SPDX-License-Identifier: MPL-2.0

import Observation
import SoundCloudCore

enum ArtistTab: Hashable {
    case albums
    case tracks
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
    var tab: ArtistTab = .albums
    var albumFilter: AlbumFilter = .albums

    /// Shown until the profile loads (from Recent Artists or the link that was clicked).
    @ObservationIgnored private let placeholderName: String?
    @ObservationIgnored private let placeholderAvatarUrl: String?
    @ObservationIgnored private let client: SoundCloudClient
    @ObservationIgnored private var started = false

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

    /// Load the profile, releases and first page of tracks together. Runs once.
    func load() async {
        guard !started else { return }
        started = true

        let client = client
        let id = id
        let tracks = tracks
        async let fetchedUser = client.user(userId: id)
        async let fetchedAlbums = client.userAlbums(userId: id)
        async let firstTracks: Void = tracks.loadIfNeeded()

        do {
            user = try await fetchedUser
        } catch {
            errorMessage = error.localizedDescription
        }
        albums = ((try? await fetchedAlbums) ?? []).filter { $0.trackCount > 0 }
        albumsLoaded = true
        await firstTracks

        // Open on something the artist actually has
        if albums.isEmpty {
            tab = .tracks
        } else if !albums.contains(where: albumFilter.matches) {
            albumFilter = .all
        }
    }
}
