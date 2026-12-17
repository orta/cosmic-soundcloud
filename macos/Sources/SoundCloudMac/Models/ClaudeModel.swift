// SPDX-License-Identifier: MPL-2.0

import Foundation
import Observation
import SoundCloudCore

/// What the Claude page asks for: anything, or more like a song, album or artist.
enum ClaudeMode: CaseIterable, Identifiable {
    case anything
    case songs
    case albums
    case artists

    var id: Self { self }

    var label: String {
        switch self {
        case .anything: "Anything"
        case .songs: "Similar Songs"
        case .albums: "Similar Albums"
        case .artists: "Similar Artists"
        }
    }

    var placeholder: String {
        switch self {
        case .anything: "What do you want to hear? e.g. “loud music for a long night drive”"
        case .songs: "A song, e.g. “I Made It by Beartooth”"
        case .albums: "An album, e.g. “Disease by Beartooth”"
        case .artists: "An artist, e.g. “Beartooth”"
        }
    }

    var symbol: String {
        switch self {
        case .anything: "text.bubble"
        case .songs: "music.note"
        case .albums: "square.stack"
        case .artists: "music.mic"
        }
    }

    /// The mode that asks for more of this kind
    init(_ kind: RecommendationKind) {
        switch kind {
        case .track: self = .songs
        case .album: self = .albums
        case .artist: self = .artists
        }
    }

    func ask(_ text: String) -> ClaudeAsk {
        switch self {
        case .anything: .freeform(prompt: text)
        case .songs: .track(track: text)
        case .albums: .album(album: text)
        case .artists: .artist(artist: text)
        }
    }

    /// Heading for the answer, e.g. "Songs like “I Made It by Beartooth”"
    func heading(for text: String) -> String {
        switch self {
        case .anything: "“\(text)”"
        case .songs: "Songs like “\(text)”"
        case .albums: "Albums like “\(text)”"
        case .artists: "Artists like “\(text)”"
        }
    }
}

/// One of Claude's recommendations, and what it matched on SoundCloud.
@MainActor @Observable
final class ClaudePick: Identifiable {
    enum Match {
        case searching
        case track(Track)
        case album(Album)
        case artist(User)
        case notFound
        case failed(String)
    }

    /// The album to start an artist with, as found on SoundCloud
    enum StarterMatch {
        case searching
        case found(Album)
        case notFound
    }

    /// The SoundCloud account of a song's or album's artist
    enum AccountMatch {
        case searching
        case found(User)
        case notFound
    }

    let id = UUID()
    let recommendation: Recommendation
    private(set) var match: Match = .searching
    /// `nil` unless Claude named an album to start with
    private(set) var starter: StarterMatch?
    /// `nil` for an artist, who is the match itself
    private(set) var account: AccountMatch?
    @ObservationIgnored private let client: SoundCloudClient

    init(_ recommendation: Recommendation, client: SoundCloudClient) {
        self.recommendation = recommendation
        self.client = client
    }

    /// The song or album title, or the artist's name
    var title: String { recommendation.title ?? recommendation.artist }

    /// How to ask Claude for more like this, e.g. "I Made It by Beartooth"
    var seed: String {
        guard let title = recommendation.title else { return recommendation.artist }
        return "\(title) by \(recommendation.artist)"
    }

    var track: Track? {
        if case let .track(track) = match { track } else { nil }
    }

    /// The artist's SoundCloud account, once found
    var artistAccount: User? {
        if case let .artist(user) = match { return user }
        if case let .found(user) = account { return user }
        return nil
    }

    /// soundcloud.com's own search, for when the app couldn't find a good match
    var searchURL: URL? {
        let section = switch recommendation.kind {
        case .track: "sounds"
        case .album: "albums"
        case .artist: "people"
        }
        var components = URLComponents(string: "https://soundcloud.com/search/\(section)")
        components?.queryItems = [URLQueryItem(name: "q", value: [recommendation.artist, recommendation.title].compactMap(\.self).joined(separator: " "))]
        return components?.url
    }

    /// Find the recommendation, its artist's account and any album to start with, on SoundCloud.
    func find() async {
        async let starter: Void = findStarterAlbum()
        async let account: Void = findAccount()
        await findMatch()
        await starter
        await account
    }

    /// Search for the artist rather than use the upload's account, which is often a
    /// label's or a fan's
    private func findAccount() async {
        guard recommendation.kind != .artist else { return }
        account = .searching
        // Without an account the name just isn't a link, so errors count as not found
        let user = try? await client.findArtist(name: recommendation.artist)
        account = user.map(AccountMatch.found) ?? .notFound
    }

    private func findStarterAlbum() async {
        guard let title = recommendation.starterAlbum else { return }
        starter = .searching
        // A missing starter album doesn't stop the artist being found, so errors count as not found
        let album = try? await client.findAlbum(artist: recommendation.artist, title: title)
        starter = album.map(StarterMatch.found) ?? .notFound
    }

    private func findMatch() async {
        match = .searching
        let rec = recommendation
        do {
            switch rec.kind {
            case .track:
                match = try await client.findTrack(artist: rec.artist, title: title).map(Match.track) ?? .notFound
            case .album:
                match = try await client.findAlbum(artist: rec.artist, title: title).map(Match.album) ?? .notFound
            case .artist:
                match = try await client.findArtist(name: rec.artist).map(Match.artist) ?? .notFound
            }
        } catch {
            match = .failed(error.localizedDescription)
        }
    }
}

/// Claude's answer to one question.
struct ClaudeAnswer {
    let heading: String
    let twist: String?
    let picks: [ClaudePick]

    /// The recommended songs found so far, in Claude's order
    @MainActor var tracks: [Track] { picks.compactMap { $0.track } }
}

/// The Claude page: a question for `claude -p`, and the answer found on SoundCloud.
@MainActor @Observable
final class ClaudeModel {
    static let suggestedTwists = [
        "Someone modern",
        "Older classics",
        "Lesser known",
        "Heavier",
        "Mellower",
        "From another country",
    ]

    var mode: ClaudeMode = .anything
    /// What's typed for each mode, so switching modes doesn't lose it
    private var texts: [ClaudeMode: String] = [:]
    var twist = ""
    /// Send recent likes along, so Claude can match the listener's taste
    var includeLikes = false

    private(set) var answer: ClaudeAnswer?
    private(set) var isAsking = false
    private(set) var errorMessage: String?
    /// Where the `claude` CLI is; `nil` when Claude Code isn't installed
    private(set) var cliPath = claudeCliPath()

    @ObservationIgnored private var question: ClaudeQuestion?

    var text: String {
        get { texts[mode, default: ""] }
        set { texts[mode] = newValue }
    }

    var canAsk: Bool { !text.trimmed.isEmpty }

    func checkForCLI() {
        cliPath = claudeCliPath()
    }

    /// Ask Claude about what's on the page, replacing any question still being asked.
    func ask(client: SoundCloudClient, likes: [Track]) {
        let text = self.text.trimmed
        guard !text.isEmpty else { return }
        checkForCLI()
        guard cliPath != nil else { return }

        let twist = self.twist.trimmed
        let request = ClaudeRequest(
            ask: mode.ask(text),
            modifier: twist.isEmpty ? nil : twist,
            likes: includeLikes ? likes.map { "\($0.user.username) – \($0.title)" } : []
        )
        let heading = mode.heading(for: text)

        self.question?.cancel()
        let question = ClaudeQuestion(request: request)
        self.question = question
        isAsking = true
        errorMessage = nil

        Task {
            do {
                let recommendations = try await question.answer()
                guard self.question === question else { return }
                let picks = recommendations.map { ClaudePick($0, client: client) }
                answer = ClaudeAnswer(heading: heading, twist: twist.isEmpty ? nil : twist, picks: picks)
                for pick in picks {
                    Task { await pick.find() }
                }
            } catch CoreError.Cancelled {
                // Superseded or cancelled; whoever cancelled has already moved on
            } catch {
                guard self.question === question else { return }
                errorMessage = error.localizedDescription
            }
            if self.question === question {
                self.question = nil
                isAsking = false
            }
        }
    }

    /// Ask about `seed` in `mode`, e.g. songs like a track picked from a list.
    func ask(_ mode: ClaudeMode, about seed: String, client: SoundCloudClient, likes: [Track]) {
        self.mode = mode
        text = seed
        ask(client: client, likes: likes)
    }

    /// Stop the question being asked, keeping the previous answer.
    func cancel() {
        question?.cancel()
        question = nil
        isAsking = false
    }

    func reset() {
        cancel()
        texts = [:]
        twist = ""
        answer = nil
        errorMessage = nil
        mode = .anything
    }
}

extension Track {
    /// How to ask Claude about this track, e.g. "I Made It by BEARTOOTH"
    var claudeSeed: String { "\(title) by \(user.username)" }
}

extension Album {
    var claudeSeed: String { "\(title) by \(user.username)" }
}

extension String {
    var trimmed: String { trimmingCharacters(in: .whitespacesAndNewlines) }
}
