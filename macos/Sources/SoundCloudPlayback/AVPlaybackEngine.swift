// SPDX-License-Identifier: MPL-2.0

import AVFoundation
import Combine
import SoundCloudCore

/// Plays the Rust controller's streams with AVPlayer: unencrypted AAC HLS, and
/// FairPlay-protected tracks licensed through `FairPlayKeyLoader`.
///
/// The controller decides what plays (queue, repeat, skipping); this just plays one stream
/// at a time and reports back through `report`. Lives on the main actor; AVFoundation
/// callbacks are delivered to the main queue before touching it.
@MainActor
public final class AVPlaybackEngine {
    /// Where to send what the player is doing (`PlaybackController.report`).
    public var report: (AudioOutputEvent) -> Void = { _ in }

    private let player = AVPlayer()
    private let keyLoader = FairPlayKeyLoader()
    private let keySession = AVContentKeySession(keySystem: .fairPlayStreaming)
    private var playerObservers: Set<AnyCancellable> = []
    private var itemObservers: Set<AnyCancellable> = []
    private var timeObserver: Any?
    /// Cleared when the controller pauses or stops us. AVPlayer also pauses on its own (at
    /// the end of a track, when swapping items), which mustn't be reported as a user pause.
    private var wantsToPlay = false

    public init() {
        keySession.setDelegate(keyLoader, queue: keyLoader.queue)

        player.publisher(for: \.timeControlStatus)
            .receive(on: DispatchQueue.main)
            .sink { [weak self] status in self?.timeControlStatusChanged(status) }
            .store(in: &playerObservers)

        timeObserver = player.addPeriodicTimeObserver(
            forInterval: CMTime(value: 1, timescale: 2),
            queue: .main
        ) { [weak self] time in
            MainActor.assumeIsolated { self?.tick(time) }
        }
    }

    /// Start `url`, replacing whatever was playing. FairPlay streams pass their license token.
    public func play(url: URL, licenseToken: String?) {
        wantsToPlay = true
        itemObservers.removeAll()
        report(.buffering)

        let asset = AVURLAsset(url: url)
        keyLoader.licenseToken = licenseToken
        let isProtected = licenseToken != nil
        if isProtected {
            keySession.addContentKeyRecipient(asset)
        }

        let item = AVPlayerItem(asset: asset)
        item.publisher(for: \.status)
            .receive(on: DispatchQueue.main)
            .sink { [weak self, weak item] status in
                guard status == .failed, let self, let item, self.player.currentItem === item else { return }
                self.failed(item, isProtected: isProtected)
            }
            .store(in: &itemObservers)
        NotificationCenter.default.publisher(for: AVPlayerItem.didPlayToEndTimeNotification, object: item)
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.report(.finished) }
            .store(in: &itemObservers)
        NotificationCenter.default.publisher(for: AVPlayerItem.failedToPlayToEndTimeNotification, object: item)
            .receive(on: DispatchQueue.main)
            .sink { [weak self, weak item] _ in
                guard let self, let item else { return }
                self.failed(item, isProtected: isProtected)
            }
            .store(in: &itemObservers)

        player.replaceCurrentItem(with: item)
        player.play()
    }

    public func pause() {
        wantsToPlay = false
        player.pause()
    }

    public func resume() {
        guard player.currentItem != nil else { return }
        wantsToPlay = true
        player.play()
    }

    public func stop() {
        wantsToPlay = false
        itemObservers.removeAll()
        player.replaceCurrentItem(with: nil)
        keyLoader.licenseToken = nil
        report(.stopped)
    }

    public func setVolume(_ volume: Float) {
        player.volume = volume
    }

    public func seek(to seconds: Double) {
        guard let item = player.currentItem else { return }
        let time = CMTime(seconds: max(0, seconds), preferredTimescale: 600)
        Task {
            guard await item.seek(to: time), player.currentItem === item else { return }
            let now = player.currentTime()
            if now.isNumeric { report(.position(seconds: Float(now.seconds))) }
        }
    }

    private func timeControlStatusChanged(_ status: AVPlayer.TimeControlStatus) {
        guard player.currentItem != nil else { return }
        switch status {
        case .playing:
            report(.playing)
        case .waitingToPlayAtSpecifiedRate:
            if wantsToPlay { report(.buffering) }
        case .paused:
            if !wantsToPlay { report(.paused) }
        @unknown default:
            break
        }
    }

    private func tick(_ time: CMTime) {
        guard player.timeControlStatus == .playing, time.isNumeric else { return }
        report(.position(seconds: Float(time.seconds)))
    }

    private func failed(_ item: AVPlayerItem, isProtected: Bool) {
        wantsToPlay = false
        let reason = item.error?.localizedDescription ?? "Unknown error."
        report(.failed(message: isProtected
            ? "Couldn't unlock this DRM-protected track. \(reason)"
            : "Couldn't play this track. \(reason)"))
    }
}

/// Connects the Rust controller's `AudioOutput` calls (made on a Rust thread) to the
/// engine on the main thread, in order.
public final class AudioOutputBridge: AudioOutput, @unchecked Sendable {
    private let engine: AVPlaybackEngine

    public init(engine: AVPlaybackEngine) {
        self.engine = engine
    }

    public func play(url: String, licenseToken: String?) {
        onMain { engine in
            guard let streamURL = URL(string: url) else {
                engine.report(.failed(message: "SoundCloud returned an invalid stream URL."))
                return
            }
            engine.play(url: streamURL, licenseToken: licenseToken)
        }
    }

    public func pause() { onMain { $0.pause() } }
    public func resume() { onMain { $0.resume() } }
    public func stop() { onMain { $0.stop() } }
    public func setVolume(volume: Float) { onMain { $0.setVolume(volume) } }
    public func seek(seconds: Float) { onMain { $0.seek(to: Double(seconds)) } }

    private func onMain(_ work: @escaping @MainActor @Sendable (AVPlaybackEngine) -> Void) {
        let engine = engine
        DispatchQueue.main.async {
            MainActor.assumeIsolated { work(engine) }
        }
    }
}
