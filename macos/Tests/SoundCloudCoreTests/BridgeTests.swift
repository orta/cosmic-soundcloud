// SPDX-License-Identifier: MPL-2.0

import Foundation
import SoundCloudCore
import SoundCloudPlayback
import Testing

/// Collects events from the Rust playback controller (delivered on a Rust thread).
private final class RecordingObserver: PlayerObserver, @unchecked Sendable {
    private let lock = NSLock()
    private var recorded: [PlayerEvent] = []

    var events: [PlayerEvent] { lock.withLock { recorded } }

    func onEvent(event: PlayerEvent) {
        lock.withLock { recorded.append(event) }
    }

    /// Wait (up to `timeout`) until `condition` holds for the events so far.
    func wait(timeout: Duration = .seconds(5), until condition: @Sendable ([PlayerEvent]) -> Bool) async -> Bool {
        let deadline = ContinuousClock.now + timeout
        while ContinuousClock.now < deadline {
            if condition(events) { return true }
            try? await Task.sleep(for: .milliseconds(20))
        }
        return condition(events)
    }
}

/// An audio output that only records what it was asked to do.
private final class RecordingOutput: AudioOutput, @unchecked Sendable {
    private let lock = NSLock()
    private var recorded: [String] = []
    var calls: [String] { lock.withLock { recorded } }

    func play(url: String, licenseToken: String?) { record("play") }
    func pause() { record("pause") }
    func resume() { record("resume") }
    func stop() { record("stop") }
    func setVolume(volume: Float) { record("volume \(volume)") }
    func seek(seconds: Float) { record("seek \(seconds)") }

    private func record(_ call: String) { lock.withLock { recorded.append(call) } }
}

private func makeTrack(id: UInt64) -> Track {
    Track(
        id: id,
        title: "Test Track \(id)",
        user: TrackUser(id: 1, username: "Tester", avatarUrl: nil),
        artworkUrl: nil,
        durationMs: 60_000,
        permalinkUrl: nil,
        playbackCount: 0,
        likesCount: 0,
        transcodings: [],
        trackAuthorization: nil
    )
}

@Test func controllerReportsQueueAndFailureThroughObserver() async {
    let observer = RecordingObserver()
    let output = RecordingOutput()
    let controller = PlaybackController(observer: observer, output: output)

    // No client is set, so resolving the stream fails without touching the network
    controller.playQueue(tracks: [makeTrack(id: 1), makeTrack(id: 2)], index: 1)

    let finished = await observer.wait { events in
        events.contains { if case .error = $0 { true } else { false } }
    }
    #expect(finished, "no error event arrived; events: \(observer.events)")

    let events = observer.events
    #expect(events.first == .queueChanged(tracks: [makeTrack(id: 1), makeTrack(id: 2)], index: 1))
    #expect(events.contains(.status(status: .buffering)))
    #expect(events.contains(.error(message: "Not signed in to SoundCloud")))
    let lastStatus = events.last { if case .status = $0 { true } else { false } }
    #expect(lastStatus == .status(status: .stopped))
    // The controller set the output's volume, and never asked it to play
    #expect(output.calls == ["volume 1.0"])
}

@Test func outputReportsDriveTheControllerState() async {
    let observer = RecordingObserver()
    let controller = PlaybackController(observer: observer, output: RecordingOutput())

    controller.report(event: .playing)
    controller.report(event: .position(seconds: 12.5))
    controller.report(event: .paused)

    let arrived = await observer.wait { $0.contains(.status(status: .paused)) }
    #expect(arrived, "events: \(observer.events)")
    #expect(observer.events == [.status(status: .playing), .position(seconds: 12.5), .status(status: .paused)])
}

@Test func seekingReachesTheOutputOnlyWhileATrackIsLoaded() async {
    let observer = RecordingObserver()
    let output = RecordingOutput()
    let controller = PlaybackController(observer: observer, output: output)

    // Nothing is playing, so there's nothing to seek in. Commands are handled in order, so
    // once the reset after it is done, so is the seek.
    controller.seek(seconds: 10)
    controller.reset()
    let reset = await observer.wait { $0.contains(.queueChanged(tracks: [], index: nil)) }
    #expect(reset, "events: \(observer.events)")

    controller.report(event: .playing)
    let playing = await observer.wait { $0.contains(.status(status: .playing)) }
    #expect(playing, "events: \(observer.events)")
    controller.seek(seconds: 30)

    let arrived = await observer.wait { $0.contains(.position(seconds: 30)) }
    #expect(arrived, "events: \(observer.events)")
    #expect(!output.calls.contains("seek 10.0"), "calls: \(output.calls)")
    #expect(output.calls.last == "seek 30.0", "calls: \(output.calls)")
}

@Test func djModeReportsItsStateAndRequests() async {
    let observer = RecordingObserver()
    let controller = PlaybackController(observer: observer, output: RecordingOutput())

    // Nobody's signed in, so no set is picked, but the session is there to make requests of
    controller.startDj(start: .track(track: makeTrack(id: 1)), likes: [makeTrack(id: 2)])
    controller.requestDj(item: .artist(id: 7, name: "Turnstile"))
    controller.requestDj(item: .album(id: 8, title: "GLOW ON", artist: "Turnstile"))
    controller.moveDjRequest(id: 1, to: 0)
    controller.cancelDjRequest(id: 0)
    controller.stopDj()

    let stopped = await observer.wait { $0.last == .djChanged(dj: nil) }
    #expect(stopped, "events: \(observer.events)")
    let events = observer.events
    #expect(events.first == .queueChanged(tracks: [makeTrack(id: 1)], index: 0))
    let states = events.compactMap { if case let .djChanged(dj) = $0 { dj } else { nil } }
    #expect(states.first == DjState(
        setNumber: 0, setStart: 0, nextStart: nil, directions: [], nextDirection: nil,
        picking: false, requests: [], note: nil
    ))
    let album = DjRequest(id: 1, item: .album(id: 8, title: "GLOW ON", artist: "Turnstile"), inNextSet: true)
    #expect(states.last?.requests == [album])
}

@Test func coreErrorUsesRustMessages() {
    #expect(CoreError.Unauthorized.localizedDescription == "SoundCloud rejected the sign-in. It may have expired.")
    #expect(CoreError.Network(message: "offline").localizedDescription == "Couldn't reach SoundCloud: offline")
}

private final class RecordingSessionObserver: SessionObserver, @unchecked Sendable {
    private let lock = NSLock()
    private var _renewals = 0
    private var _rejections = 0

    var renewals: Int { lock.withLock { _renewals } }
    var rejections: Int { lock.withLock { _rejections } }

    func tokensRenewed(tokens: SessionTokens) {
        lock.withLock { _renewals += 1 }
    }

    func sessionRejected() {
        lock.withLock { _rejections += 1 }
    }
}

@Test func clientReportsTheTokensItWasGivenUntilItRenewsThem() {
    let client = SoundCloudClient.withRefreshToken(
        oauthToken: "OAuth 2-310174-123456-AbCdEfGh\n",
        refreshToken: " refresh ",
        observer: RecordingSessionObserver()
    )
    #expect(client.tokens() == SessionTokens(accessToken: "2-310174-123456-AbCdEfGh", refreshToken: "refresh"))
    #expect(SoundCloudClient(oauthToken: "abc").tokens().refreshToken == nil)
}

@Test func cancelledClaudeQuestionThrowsWithoutAskingClaude() async {
    let question = ClaudeQuestion(request: ClaudeRequest(
        ask: .artist(artist: "Beartooth"),
        modifier: "someone modern",
        likes: []
    ))
    question.cancel()
    await #expect(throws: CoreError.Cancelled) {
        _ = try await question.answer()
    }
}

@Test func cancelledArtistAboutQuestionThrowsWithoutAskingClaude() async {
    let question = ArtistAboutQuestion(request: ArtistAboutRequest(
        name: "Beartooth",
        profileUrl: nil,
        followers: 0,
        trackCount: 0,
        releases: [AboutRelease(id: 1, title: "Disease", kind: "album", year: 2018, trackCount: 12)],
        tracks: [],
        likedTracks: [],
        otherLikes: []
    ))
    question.cancel()
    await #expect(throws: CoreError.Cancelled) {
        _ = try await question.answer()
    }
}

/// Runs the real `claude` CLI, so it only runs when CLAUDE_TESTS is set.
@Test(.enabled(if: ProcessInfo.processInfo.environment["CLAUDE_TESTS"] != nil))
func claudeRecommendsArtists() async throws {
    #expect(claudeCliPath() != nil)
    let question = ClaudeQuestion(request: ClaudeRequest(ask: .artist(artist: "Beartooth"), modifier: nil, likes: []))
    let recommendations = try await question.answer()
    #expect(!recommendations.isEmpty)
    #expect(recommendations.allSatisfy { $0.kind == .artist && $0.title == nil })
    #expect(recommendations.allSatisfy { $0.starterAlbum?.isEmpty == false }, "\(recommendations)")
}

/// Hits the real API, so it only runs when SOUNDCLOUD_NETWORK_TESTS is set.
@Test(.enabled(if: ProcessInfo.processInfo.environment["SOUNDCLOUD_NETWORK_TESTS"] != nil))
func invalidTokenIsRejectedAsUnauthorized() async {
    let observer = RecordingSessionObserver()
    let client = SoundCloudClient.withRefreshToken(oauthToken: "not-a-real-token", refreshToken: nil, observer: observer)
    await #expect(throws: CoreError.Unauthorized) {
        _ = try await client.me()
    }
    await #expect(throws: CoreError.Unauthorized) {
        _ = try await client.likes(userId: 1, nextHref: nil)
    }
    #expect(observer.rejections == 1)
}

/// Signs in with a real access token (SOUNDCLOUD_TOKEN) and loads the first page of likes.
@Test(.enabled(if: ProcessInfo.processInfo.environment["SOUNDCLOUD_TOKEN"] != nil))
func signsInWithARealToken() async throws {
    let token = ProcessInfo.processInfo.environment["SOUNDCLOUD_TOKEN"]!
    let observer = RecordingSessionObserver()
    let client = SoundCloudClient.withRefreshToken(oauthToken: token, refreshToken: nil, observer: observer)
    let me = try await client.me()
    let likes = try await client.likes(userId: me.id, nextHref: nil)
    #expect(!likes.tracks.isEmpty)
    #expect(observer.rejections == 0 && observer.renewals == 0)
    #expect(client.tokens().accessToken == token)
}

/// Real playback through the controller, AVPlayer and (for DRM-only tracks) FairPlay, at
/// volume 0. Needs SOUNDCLOUD_TOKEN (an OAuth token) and SOUNDCLOUD_TRACK_IDS (comma-separated).
@MainActor
@Test(.enabled(if: ProcessInfo.processInfo.environment["SOUNDCLOUD_TOKEN"] != nil
    && ProcessInfo.processInfo.environment["SOUNDCLOUD_TRACK_IDS"] != nil))
func playsRealTracksThroughAVPlayer() async throws {
    let environment = ProcessInfo.processInfo.environment
    let client = SoundCloudClient(oauthToken: environment["SOUNDCLOUD_TOKEN"]!)
    let ids = environment["SOUNDCLOUD_TRACK_IDS"]!.split(separator: ",").compactMap { UInt64($0) }
    let tracks = try await client.tracks(ids: ids)
    #expect(tracks.count == ids.count)

    for track in tracks {
        let engine = AVPlaybackEngine()
        let observer = RecordingObserver()
        let controller = PlaybackController(observer: observer, output: AudioOutputBridge(engine: engine))
        engine.report = { [weak controller] event in controller?.report(event: event) }
        controller.setVolume(volume: 0)
        controller.setClient(client: client)
        controller.playQueue(tracks: [track], index: 0)

        let played = await observer.wait(timeout: .seconds(30)) { events in
            events.contains { if case let .position(seconds) = $0 { seconds >= 3 } else { false } }
        }
        let protocols = Set(track.transcodings.map(\.format.protocol)).sorted()
        #expect(played, "'\(track.title)' \(protocols) didn't play; events: \(observer.events.filter { if case .queueChanged = $0 { false } else { true } })")
        #expect(observer.events.contains(.status(status: .playing)))
        controller.reset()
    }
}
