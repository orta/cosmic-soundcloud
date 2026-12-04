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

    /// Thread-safe: every call just queues a command for the Rust side.
    @ObservationIgnored let controller: PlaybackController
    @ObservationIgnored private let engine: AVPlaybackEngine
    @ObservationIgnored private let nowPlaying = NowPlaying()
    @ObservationIgnored private var spaceBarMonitor: Any?

    init() {
        volume = Preferences.volume
        repeatMode = Preferences.repeatMode
        let engine = AVPlaybackEngine()
        let forwarder = EventForwarder()
        let controller = PlaybackController(observer: forwarder, output: AudioOutputBridge(engine: engine))
        engine.report = { [weak controller] event in controller?.report(event: event) }
        self.engine = engine
        self.controller = controller
        forwarder.model = self

        controller.setVolume(volume: Float(volume))
        controller.setRepeatMode(mode: repeatMode)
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

    func togglePlayPause() { controller.togglePlayPause() }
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
        case let .indexChanged(index):
            currentIndex = Int(index)
            position = 0
            errorMessage = nil
        case let .status(status):
            self.status = status
        case let .position(seconds):
            position = Double(seconds)
            // The system extrapolates elapsed time from the playback rate; no need to update
            return
        case let .drmProtected(trackUrl):
            // FairPlay tracks play here; this is the rare track offered only with Widevine/PlayReady
            errorMessage = "This track's DRM only works in a browser, so it was opened there."
            if let url = URL(string: trackUrl), !trackUrl.isEmpty {
                NSWorkspace.shared.open(url)
            }
        case let .error(message):
            errorMessage = message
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
