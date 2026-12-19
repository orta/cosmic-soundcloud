// SPDX-License-Identifier: MPL-2.0

import AppKit
import Observation
import SoundCloudCore
import SoundCloudPlayback

/// Playback state for the UI, mirrored from the Rust `PlaybackController`.
///
/// The controller owns the queue and decides what plays; it plays through an AVPlayer
/// engine (`AVPlaybackEngine`), which also handles FairPlay-protected tracks. This model
/// sends the controller commands and applies the events it reports, which arrive on a
/// Rust thread and are replayed here on the main thread in order.
@MainActor @Observable
final class PlayerModel {
    private(set) var queue: [Track] = []
    private(set) var currentIndex: Int?
    private(set) var status: PlaybackStatus = .stopped
    /// Elapsed seconds in the current track
    private(set) var position: Double = 0
    /// Why the current track isn't playing, until another track starts
    private(set) var errorMessage: String?
    /// DJ mode, while it's on: Claude fills the queue five songs at a time
    private(set) var dj: DjState?

    var volume: Double {
        didSet {
            controller.setVolume(volume: Float(volume))
            Preferences.volume = volume
        }
    }

    var repeatMode: RepeatMode {
        didSet {
            controller.setRepeatMode(mode: repeatMode)
            Preferences.repeatMode = repeatMode
        }
    }

    var shuffle: Bool {
        didSet {
            controller.setShuffle(on: shuffle)
            Preferences.shuffle = shuffle
        }
    }

    /// When the queue runs out, keep playing tracks SoundCloud suggests
    var autoplay: Bool {
        didSet {
            controller.setAutoplay(on: autoplay)
            Preferences.autoplay = autoplay
        }
    }

    /// Thread-safe: every call just queues a command for the Rust side.
    @ObservationIgnored let controller: PlaybackController
    @ObservationIgnored private let engine: AVPlaybackEngine
    @ObservationIgnored private let nowPlaying = NowPlaying()
    @ObservationIgnored private var spaceBarMonitor: Any?

    init() {
        volume = Preferences.volume
        repeatMode = Preferences.repeatMode
        shuffle = Preferences.shuffle
        autoplay = Preferences.autoplay
        let engine = AVPlaybackEngine()
        let forwarder = EventForwarder()
        let controller = PlaybackController(observer: forwarder, output: AudioOutputBridge(engine: engine))
        engine.report = { [weak controller] event in controller?.report(event: event) }
        self.engine = engine
        self.controller = controller
        forwarder.model = self

        controller.setVolume(volume: Float(volume))
        controller.setRepeatMode(mode: repeatMode)
        controller.setShuffle(on: shuffle)
        controller.setAutoplay(on: autoplay)
        nowPlaying.registerRemoteCommands(controller: controller)
        installSpaceBarShortcut()
    }

    var currentTrack: Track? {
        guard let currentIndex, queue.indices.contains(currentIndex) else { return nil }
        return queue[currentIndex]
    }

    var isPlaying: Bool { status == .playing }

    // MARK: Commands

    /// Replace the queue with `tracks` and play from `index`.
    func play(_ tracks: [Track], startingAt index: Int) {
        guard tracks.indices.contains(index) else { return }
        errorMessage = nil
        controller.playQueue(tracks: tracks, index: UInt32(index))
    }

    /// Jump to another track in the current queue.
    func playQueueItem(at index: Int) {
        controller.playIndex(index: UInt32(index))
    }

    /// Queue `tracks` straight after the current one. With nothing queued, play them.
    func playNext(_ tracks: [Track]) {
        controller.playNext(tracks: tracks)
    }

    /// Queue `tracks` at the end. With nothing queued, play them.
    func addToQueue(_ tracks: [Track]) {
        controller.addToQueue(tracks: tracks)
    }

    func removeFromQueue(at index: Int) {
        controller.removeFromQueue(index: UInt32(index))
    }

    /// Move one track in the queue, as `List.onMove` describes it: `destination` is the
    /// position before the move, so moving down lands one before it.
    func moveInQueue(from source: Int, to destination: Int) {
        let target = destination > source ? destination - 1 : destination
        guard target != source else { return }
        controller.moveInQueue(from: UInt32(source), to: UInt32(target))
    }

    // MARK: DJ

    /// Start DJ mode from a track, or from one of `likes`, some of which go into each set.
    func startDJ(from start: DjStart, likes: [Track]) {
        errorMessage = nil
        controller.startDj(start: start, likes: likes)
    }

    func stopDJ() { controller.stopDj() }

    /// Pick the next five songs now, going this way.
    func directDJ(_ direction: DjDirection) { controller.directDj(direction: direction) }

    /// Shuffle the songs still to play, within each set.
    func shuffleDJSets() { controller.shuffleDjSets() }

    func requestFromDJ(_ item: DjRequestItem) { controller.requestDj(item: item) }

    func cancelDJRequest(_ id: UInt64) { controller.cancelDjRequest(id: id) }

    /// Move a request in the line, as `List.onMove` describes it.
    func moveDJRequest(from source: Int, to destination: Int) {
        guard let requests = dj?.requests, requests.indices.contains(source) else { return }
        let target = destination > source ? destination - 1 : destination
        guard target != source else { return }
        controller.moveDjRequest(id: requests[source].id, to: UInt32(target))
    }

    func togglePlayPause() { controller.togglePlayPause() }

    /// Jump within the current track.
    func seek(to seconds: Double) {
        position = seconds
        controller.seek(seconds: Float(seconds))
    }

    /// A track is loaded and can be scrubbed
    var canSeek: Bool { status == .playing || status == .paused }
    func next() { controller.next() }
    func previous() { controller.previous() }
    func reset() { controller.reset() }

    func setClient(_ client: SoundCloudClient?) {
        controller.setClient(client: client)
    }

    func setScrobbler(_ credentials: RockskyCredentials?) {
        controller.setScrobbler(credentials: credentials)
    }

    /// Off → All → One → Off, like Music.
    func cycleRepeatMode() {
        repeatMode = switch repeatMode {
        case .off: .all
        case .all: .one
        case .one: .off
        }
    }

    // MARK: Events

    fileprivate func handle(_ event: PlayerEvent) {
        switch event {
        case let .queueChanged(tracks, index):
            queue = tracks
            currentIndex = index.map(Int.init)
            position = 0
            errorMessage = nil
        case let .queueUpdated(tracks, index):
            // Same track, so the position and any error still apply
            queue = tracks
            currentIndex = index.map(Int.init)
        case let .indexChanged(index):
            currentIndex = Int(index)
            position = 0
            errorMessage = nil
        case let .status(status):
            self.status = status
        case let .position(seconds):
            let jumped = abs(Double(seconds) - position) > 2
            position = Double(seconds)
            // The system extrapolates elapsed time from the playback rate, so Now Playing
            // only needs to hear about jumps, as after seeking
            guard jumped else { return }
        case let .drmProtected(trackUrl):
            // FairPlay tracks play here; this is the rare track offered only with Widevine/PlayReady
            errorMessage = "This track's DRM only works in a browser, so it was opened there."
            if let url = URL(string: trackUrl), !trackUrl.isEmpty {
                NSWorkspace.shared.open(url)
            }
        case let .error(message):
            errorMessage = message
        case let .djChanged(dj):
            self.dj = dj
        }
        nowPlaying.update(track: currentTrack, status: status, position: position)
    }

    // MARK: Keyboard

    /// Space toggles playback anywhere except while typing in a text field.
    ///
    /// Registering Space as a menu shortcut would swallow it in text fields too, so this
    /// uses an event monitor that lets the key through to a text field with something in it.
    /// An empty field gives it up: nothing typed starts with a space, and the Search and
    /// Claude pages focus their field as they open.
    private func installSpaceBarShortcut() {
        let controller = controller
        spaceBarMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            let modifiers = event.modifierFlags
                .intersection(.deviceIndependentFlagsMask)
                .subtracting([.capsLock, .numericPad, .function])
            let spaceKeyCode: UInt16 = 49
            guard event.keyCode == spaceKeyCode, modifiers.isEmpty else { return event }
            let isTyping = MainActor.assumeIsolated {
                (event.window?.firstResponder as? NSText).map { !$0.string.isEmpty } ?? false
            }
            if isTyping { return event }
            controller.togglePlayPause()
            return nil
        }
    }
}

/// Receives events from Rust (on a background thread) and replays them on the main
/// thread. `DispatchQueue.main` is FIFO, which keeps queue/index/status updates in order.
private final class EventForwarder: PlayerObserver, @unchecked Sendable {
    /// Set once, on the main thread, before the controller is given any command.
    weak var model: PlayerModel?

    func onEvent(event: PlayerEvent) {
        DispatchQueue.main.async { [weak self] in
            MainActor.assumeIsolated {
                self?.model?.handle(event)
            }
        }
    }
}
