// SPDX-License-Identifier: MPL-2.0

//! Play queue and playback controller.
//!
//! [`Queue`] is the pure "what plays next" logic. [`PlaybackController`] drives an
//! [`AudioBackend`] from a queue: it resolves streams, auto-advances when a track finishes,
//! preloads the next track a quarter of the way through the current one, and scrobbles to
//! Rocksky once a track actually starts playing. Front-ends send it commands and render the
//! [`PlayerEvent`]s it emits.
//!
//! The backend is either the built-in [`AudioPlayer`] (rodio) or a platform player speaking
//! the same `AudioCommand`/`AudioEvent` protocol, such as AVPlayer on macOS, which can also
//! play FairPlay-protected tracks.

use crate::api::{SoundCloudClient, Stream, Track};
use crate::audio::{AudioCommand, AudioEvent, AudioPlayer, cache};
use crate::rocksky;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

/// How far through a track (as a fraction of its duration) to start preloading the next one.
const PRELOAD_AT_FRACTION: f32 = 0.25;

/// What happens when the end of a track or of the queue is reached.
#[derive(Debug, Default, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum RepeatMode {
    #[default]
    None,
    /// Replay the current track when it finishes (skipping still moves on)
    One,
    /// Wrap around to the start of the queue
    All,
}

/// Playback state as shown to the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlaybackStatus {
    #[default]
    Stopped,
    Playing,
    Paused,
    Buffering,
}

/// An ordered list of tracks and the position of the current one.
#[derive(Debug, Clone, Default)]
pub struct Queue {
    tracks: Vec<Track>,
    index: usize,
}

impl Queue {
    /// Create a queue starting at `index`, which is clamped into range.
    #[must_use]
    pub fn new(tracks: Vec<Track>, index: usize) -> Self {
        let index = index.min(tracks.len().saturating_sub(1));
        Self { tracks, index }
    }

    #[must_use]
    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// Position of the current track, or `None` for an empty queue.
    #[must_use]
    pub fn index(&self) -> Option<usize> {
        (!self.tracks.is_empty()).then_some(self.index)
    }

    #[must_use]
    pub fn current(&self) -> Option<&Track> {
        self.tracks.get(self.index)
    }

    #[must_use]
    pub fn get(&self, index: usize) -> Option<&Track> {
        self.tracks.get(index)
    }

    /// Make `index` the current track. Returns false, changing nothing, if it is out of range.
    pub fn select(&mut self, index: usize) -> bool {
        let in_range = index < self.tracks.len();
        if in_range {
            self.index = index;
        }
        in_range
    }

    /// The track to play after the current one, or `None` at the end of the queue.
    ///
    /// `track_finished` separates auto-advance from the user pressing next:
    /// repeat-one replays a track when it ends, but still lets the user skip.
    #[must_use]
    pub fn next_index(&self, repeat: RepeatMode, track_finished: bool) -> Option<usize> {
        if self.tracks.is_empty() {
            return None;
        }
        if track_finished && repeat == RepeatMode::One {
            return Some(self.index);
        }
        let next = (self.index + 1) % self.tracks.len();
        (next != 0 || repeat == RepeatMode::All).then_some(next)
    }

    /// The track before the current one, wrapping round to the end of the queue.
    #[must_use]
    pub fn previous_index(&self) -> Option<usize> {
        if self.tracks.is_empty() {
            None
        } else if self.index == 0 {
            Some(self.tracks.len() - 1)
        } else {
            Some(self.index - 1)
        }
    }
}

/// Something the UI should reflect.
#[derive(Debug, Clone)]
pub enum PlayerEvent {
    /// The queue was replaced. `index` is the current track (`None` once the queue is cleared).
    QueueChanged { tracks: Vec<Track>, index: Option<usize> },
    /// A different track in the current queue became current.
    IndexChanged(usize),
    Status(PlaybackStatus),
    /// Elapsed seconds in the current track.
    Position(f32),
    /// The track is DRM-protected and no unencrypted stream could be found.
    /// `track_url` is its SoundCloud page (may be empty) so it can be opened in a browser.
    DrmProtected { track_url: String },
    /// The current track couldn't be played; playback has stopped.
    Error(String),
}

/// Credentials for scrobbling to Rocksky.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RockskyCredentials {
    pub api_key: String,
    pub shared_secret: String,
    pub session_key: String,
}

/// Where the controller's audio goes.
pub struct AudioBackend {
    pub commands: mpsc::Sender<AudioCommand>,
    pub events: mpsc::Receiver<AudioEvent>,
    /// Can play FairPlay streams given `AudioCommand::Play { license_token, .. }`
    pub fairplay: bool,
    /// Handles `AudioCommand::Preload` (the built-in engine's disk cache)
    pub preload: bool,
}

impl AudioBackend {
    /// The built-in rodio engine, on its own thread.
    #[must_use]
    pub fn builtin() -> Self {
        let (commands, events) = AudioPlayer::spawn();
        Self { commands, events, fairplay: false, preload: true }
    }
}

enum Command {
    SetClient(Option<SoundCloudClient>),
    SetScrobbler(Option<RockskyCredentials>),
    PlayQueue { tracks: Vec<Track>, index: usize },
    PlayIndex(usize),
    TogglePlayPause,
    Play,
    Pause,
    Next,
    Previous,
    Reset,
    SetVolume(f32),
    SetRepeatMode(RepeatMode),
}

/// Results of work the controller spawned, fed back into its loop.
enum Internal {
    StreamResolved {
        /// The `Controller::generation` the lookup was started for
        generation: u64,
        result: Result<Stream, String>,
    },
    PreloadResolved { track_id: u64, result: Result<String, String> },
}

type EventHandler = Box<dyn Fn(PlayerEvent) + Send + Sync>;

/// Handle to a running playback controller. Cheap to call from any thread: every method
/// just queues a command. The controller (and its audio thread) shuts down once this is dropped.
pub struct PlaybackController {
    commands: mpsc::UnboundedSender<Command>,
}

impl PlaybackController {
    /// Start the controller on `runtime`, playing through `backend`
    /// (usually [`AudioBackend::builtin`]).
    ///
    /// `on_event` is called on a runtime worker thread, so it should hand events over to the
    /// UI thread rather than do work itself.
    pub fn spawn(
        runtime: &tokio::runtime::Handle,
        backend: AudioBackend,
        on_event: impl Fn(PlayerEvent) + Send + Sync + 'static,
    ) -> Self {
        let (commands, receiver) = mpsc::unbounded_channel();
        runtime.spawn(run(receiver, backend, Box::new(on_event)));
        Self { commands }
    }

    /// The client used to resolve stream URLs; `None` when signed out.
    pub fn set_client(&self, client: Option<SoundCloudClient>) {
        self.send(Command::SetClient(client));
    }

    /// Scrobble each track that starts playing; `None` turns scrobbling off.
    pub fn set_scrobbler(&self, credentials: Option<RockskyCredentials>) {
        self.send(Command::SetScrobbler(credentials));
    }

    /// Replace the queue and start playing `tracks[index]`.
    pub fn play_queue(&self, tracks: Vec<Track>, index: usize) {
        self.send(Command::PlayQueue { tracks, index });
    }

    /// Play another track in the current queue.
    pub fn play_index(&self, index: usize) {
        self.send(Command::PlayIndex(index));
    }

    pub fn toggle_play_pause(&self) {
        self.send(Command::TogglePlayPause);
    }

    pub fn play(&self) {
        self.send(Command::Play);
    }

    pub fn pause(&self) {
        self.send(Command::Pause);
    }

    pub fn next(&self) {
        self.send(Command::Next);
    }

    pub fn previous(&self) {
        self.send(Command::Previous);
    }

    /// Stop playback, clear the queue and drop preloaded audio (e.g. on logout).
    pub fn reset(&self) {
        self.send(Command::Reset);
    }

    /// Player volume, 0.0 to 1.0.
    pub fn set_volume(&self, volume: f32) {
        self.send(Command::SetVolume(volume));
    }

    pub fn set_repeat_mode(&self, mode: RepeatMode) {
        self.send(Command::SetRepeatMode(mode));
    }

    fn send(&self, command: Command) {
        // Only fails if the controller task has gone, and then there is nothing to control.
        let _ = self.commands.send(command);
    }
}

async fn run(mut commands: mpsc::UnboundedReceiver<Command>, backend: AudioBackend, on_event: EventHandler) {
    let AudioBackend { commands: audio, events: mut audio_events, fairplay, preload } = backend;
    let (internal, mut internal_events) = mpsc::unbounded_channel();
    let mut controller = Controller {
        on_event,
        audio,
        fairplay,
        preload,
        internal,
        http: reqwest::Client::new(),
        client: None,
        scrobbler: None,
        queue: Queue::default(),
        repeat: RepeatMode::default(),
        status: PlaybackStatus::Stopped,
        volume: 1.0,
        generation: 0,
        starting: false,
        scrobbled: false,
        preload_triggered: false,
    };
    // The engine starts at 0.8; make it match what the controller reports.
    controller.send_audio(AudioCommand::SetVolume(controller.volume)).await;

    loop {
        tokio::select! {
            command = commands.recv() => match command {
                Some(command) => controller.handle_command(command).await,
                // Every handle is gone. Returning drops `audio`, which ends the audio thread.
                None => break,
            },
            Some(event) = audio_events.recv() => controller.handle_audio_event(event),
            Some(message) = internal_events.recv() => controller.handle_internal(message).await,
        }
    }
}

struct Controller {
    on_event: EventHandler,
    audio: mpsc::Sender<AudioCommand>,
    /// The backend can license FairPlay streams
    fairplay: bool,
    /// The backend can preload into the disk cache
    preload: bool,
    internal: mpsc::UnboundedSender<Internal>,
    /// For Rocksky requests
    http: reqwest::Client,
    client: Option<SoundCloudClient>,
    scrobbler: Option<RockskyCredentials>,
    queue: Queue,
    repeat: RepeatMode,
    status: PlaybackStatus,
    volume: f32,
    /// Bumped whenever a track is started or playback stops, so stream lookups that finish
    /// after the user has moved on are ignored instead of playing the wrong track.
    generation: u64,
    /// A track was requested and the engine hasn't reported it playing (or failing) yet.
    starting: bool,
    scrobbled: bool,
    preload_triggered: bool,
}

impl Controller {
    async fn handle_command(&mut self, command: Command) {
        match command {
            Command::SetClient(client) => self.client = client,
            Command::SetScrobbler(credentials) => self.scrobbler = credentials,
            Command::PlayQueue { tracks, index } => {
                if tracks.is_empty() {
                    return;
                }
                self.queue = Queue::new(tracks, index);
                self.emit(PlayerEvent::QueueChanged {
                    tracks: self.queue.tracks().to_vec(),
                    index: self.queue.index(),
                });
                self.start_current();
            }
            Command::PlayIndex(index) => self.jump_to(index),
            Command::TogglePlayPause => match self.status {
                PlaybackStatus::Playing => self.send_audio(AudioCommand::Pause).await,
                PlaybackStatus::Paused => self.send_audio(AudioCommand::Resume).await,
                PlaybackStatus::Stopped => self.start_current(),
                PlaybackStatus::Buffering => {}
            },
            Command::Play => match self.status {
                PlaybackStatus::Paused => self.send_audio(AudioCommand::Resume).await,
                PlaybackStatus::Stopped => self.start_current(),
                PlaybackStatus::Playing | PlaybackStatus::Buffering => {}
            },
            Command::Pause => {
                if self.status == PlaybackStatus::Playing {
                    self.send_audio(AudioCommand::Pause).await;
                }
            }
            Command::Next => match self.queue.next_index(self.repeat, false) {
                Some(index) => self.jump_to(index),
                // Skipping past the last track ends playback
                None => self.stop().await,
            },
            Command::Previous => {
                if let Some(index) = self.queue.previous_index() {
                    self.jump_to(index);
                }
            }
            Command::Reset => {
                self.stop().await;
                self.queue = Queue::default();
                self.preload_triggered = false;
                cache::clear_cache();
                self.emit(PlayerEvent::QueueChanged { tracks: Vec::new(), index: None });
            }
            Command::SetVolume(volume) => {
                self.volume = volume.clamp(0.0, 1.0);
                self.send_audio(AudioCommand::SetVolume(self.volume)).await;
            }
            Command::SetRepeatMode(mode) => self.repeat = mode,
        }
    }

    fn handle_audio_event(&mut self, event: AudioEvent) {
        match event {
            AudioEvent::Ready | AudioEvent::Buffering(false) | AudioEvent::PreloadComplete(_) => {}
            AudioEvent::Playing => {
                self.starting = false;
                self.set_status(PlaybackStatus::Playing);
                if !self.scrobbled {
                    self.scrobbled = true;
                    self.scrobble_current();
                }
            }
            AudioEvent::Paused => self.set_status(PlaybackStatus::Paused),
            AudioEvent::Stopped => {
                // The engine stops the old track before starting a new one; that isn't a stop
                // the user should see.
                if !self.starting {
                    self.set_status(PlaybackStatus::Stopped);
                    self.emit(PlayerEvent::Position(0.0));
                }
            }
            AudioEvent::Buffering(true) => self.set_status(PlaybackStatus::Buffering),
            AudioEvent::Finished => match self.queue.next_index(self.repeat, true) {
                Some(index) => self.jump_to(index),
                None => {
                    self.set_status(PlaybackStatus::Stopped);
                    self.emit(PlayerEvent::Position(0.0));
                }
            },
            AudioEvent::Error(error) => self.fail(error),
            AudioEvent::DrmProtected { drm_type, track_url } => {
                eprintln!("[playback] DRM-protected content ({drm_type})");
                self.starting = false;
                self.set_status(PlaybackStatus::Stopped);
                self.emit(PlayerEvent::DrmProtected { track_url });
            }
            AudioEvent::Position(seconds) => {
                self.emit(PlayerEvent::Position(seconds));
                self.maybe_preload(seconds);
            }
        }
    }

    async fn handle_internal(&mut self, message: Internal) {
        match message {
            Internal::StreamResolved { generation, result } => {
                if generation != self.generation {
                    return;
                }
                let Some(track) = self.queue.current() else { return };
                let (stream_url, license_token) = match result {
                    Ok(Stream::Clear { url }) => (url, None),
                    Ok(Stream::FairPlay { url, license_token }) => (url, Some(license_token)),
                    Ok(Stream::UnsupportedDrm) => {
                        let track_url = track.permalink_url.clone().unwrap_or_default();
                        self.starting = false;
                        self.set_status(PlaybackStatus::Stopped);
                        self.emit(PlayerEvent::DrmProtected { track_url });
                        return;
                    }
                    Err(error) => {
                        self.fail(format!("Couldn't get a stream for this track: {error}"));
                        return;
                    }
                };
                let command = AudioCommand::Play {
                    track_id: Some(track.id),
                    stream_url,
                    permalink_url: track.permalink_url.clone(),
                    license_token,
                };
                self.send_audio(command).await;
            }
            Internal::PreloadResolved { track_id, result } => match result {
                Ok(stream_url) => {
                    self.send_audio(AudioCommand::Preload { track_id, stream_url }).await;
                }
                Err(error) => {
                    eprintln!("[preload] Failed to get stream URL for track {track_id}: {error}");
                }
            },
        }
    }

    fn jump_to(&mut self, index: usize) {
        if self.queue.select(index) {
            self.emit(PlayerEvent::IndexChanged(index));
            self.start_current();
        }
    }

    /// Resolve the current track's stream; `handle_internal` passes it to the engine.
    fn start_current(&mut self) {
        let Some(track) = self.queue.current().cloned() else { return };
        self.generation += 1;
        self.starting = true;
        self.scrobbled = false;
        self.preload_triggered = false;
        self.set_status(PlaybackStatus::Buffering);
        self.emit(PlayerEvent::Position(0.0));

        let Some(client) = self.client.clone() else {
            self.fail("Not signed in to SoundCloud".to_string());
            return;
        };
        let generation = self.generation;
        let fairplay = self.fairplay;
        let internal = self.internal.clone();
        tokio::spawn(async move {
            let result = client.get_stream(&track, fairplay).await.map_err(|e| e.to_string());
            let _ = internal.send(Internal::StreamResolved { generation, result });
        });
    }

    async fn stop(&mut self) {
        self.generation += 1;
        self.starting = false;
        self.send_audio(AudioCommand::Stop).await;
        self.set_status(PlaybackStatus::Stopped);
        self.emit(PlayerEvent::Position(0.0));
    }

    fn fail(&mut self, message: String) {
        eprintln!("[playback] {message}");
        self.starting = false;
        self.set_status(PlaybackStatus::Stopped);
        self.emit(PlayerEvent::Error(message));
    }

    /// Once the current track is a quarter of the way through, download the next one into
    /// the disk cache so it starts instantly.
    #[allow(clippy::cast_precision_loss)]
    fn maybe_preload(&mut self, position: f32) {
        if !self.preload || self.preload_triggered {
            return;
        }
        let Some(current) = self.queue.current() else { return };
        let duration = current.duration as f32 / 1000.0;
        if duration <= 0.0 || position / duration < PRELOAD_AT_FRACTION {
            return;
        }
        self.preload_triggered = true;

        let next = self
            .queue
            .next_index(self.repeat, true)
            .and_then(|index| self.queue.get(index))
            .cloned();
        let (Some(next), Some(client)) = (next, self.client.clone()) else { return };
        if cache::has_cached(next.id) {
            return;
        }
        let internal = self.internal.clone();
        tokio::spawn(async move {
            let result = client.get_stream_url(&next).await.map_err(|e| e.to_string());
            let _ = internal.send(Internal::PreloadResolved { track_id: next.id, result });
        });
    }

    fn scrobble_current(&self) {
        let (Some(credentials), Some(track)) = (self.scrobbler.clone(), self.queue.current()) else {
            return;
        };
        let http = self.http.clone();
        let artist = track.user.username.clone();
        let title = track.title.clone();
        let timestamp = rocksky::current_timestamp();
        tokio::spawn(async move {
            let result = rocksky::scrobble(
                &http,
                &credentials.api_key,
                &credentials.shared_secret,
                &credentials.session_key,
                &artist,
                &title,
                timestamp,
            )
            .await;
            if let Err(error) = result {
                eprintln!("[rocksky] Scrobble failed: {error}");
            }
        });
    }

    fn set_status(&mut self, status: PlaybackStatus) {
        if self.status != status {
            self.status = status;
            self.emit(PlayerEvent::Status(status));
        }
    }

    fn emit(&self, event: PlayerEvent) {
        (self.on_event)(event);
    }

    async fn send_audio(&self, command: AudioCommand) {
        if self.audio.send(command).await.is_err() {
            eprintln!("[playback] Audio engine is not running");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(len: u64, index: usize) -> Queue {
        let tracks = (0..len)
            .map(|id| serde_json::from_value(serde_json::json!({ "id": id })).unwrap())
            .collect();
        Queue::new(tracks, index)
    }

    #[test]
    fn empty_queue_has_nowhere_to_go() {
        let q = queue(0, 0);
        assert_eq!(q.index(), None);
        assert_eq!(q.next_index(RepeatMode::All, false), None);
        assert_eq!(q.previous_index(), None);
    }

    #[test]
    fn start_index_is_clamped() {
        assert_eq!(queue(3, 10).index(), Some(2));
    }

    #[test]
    fn advances_through_the_middle() {
        assert_eq!(queue(3, 0).next_index(RepeatMode::None, true), Some(1));
        assert_eq!(queue(3, 1).next_index(RepeatMode::None, false), Some(2));
    }

    #[test]
    fn stops_at_the_end_unless_repeating_all() {
        let q = queue(3, 2);
        assert_eq!(q.next_index(RepeatMode::None, true), None);
        assert_eq!(q.next_index(RepeatMode::None, false), None);
        assert_eq!(q.next_index(RepeatMode::All, true), Some(0));
    }

    #[test]
    fn repeat_one_replays_on_finish_but_allows_skipping() {
        let q = queue(3, 1);
        assert_eq!(q.next_index(RepeatMode::One, true), Some(1));
        assert_eq!(q.next_index(RepeatMode::One, false), Some(2));
    }

    #[test]
    fn single_track_queue() {
        let q = queue(1, 0);
        assert_eq!(q.next_index(RepeatMode::None, true), None);
        assert_eq!(q.next_index(RepeatMode::All, true), Some(0));
        assert_eq!(q.previous_index(), Some(0));
    }

    #[test]
    fn previous_wraps_to_the_end() {
        assert_eq!(queue(3, 0).previous_index(), Some(2));
        assert_eq!(queue(3, 2).previous_index(), Some(1));
    }

    #[test]
    fn select_ignores_out_of_range() {
        let mut q = queue(3, 0);
        assert!(!q.select(3));
        assert_eq!(q.index(), Some(0));
        assert!(q.select(2));
        assert_eq!(q.current().map(|t| t.id), Some(2));
    }
}
