// SPDX-License-Identifier: MPL-2.0

//! Play queue and playback controller.
//!
//! [`Queue`] is the pure "what plays next" logic. [`PlaybackController`] drives an
//! [`AudioBackend`] from a queue: it resolves streams, auto-advances when a track finishes,
//! preloads the next track a quarter of the way through the current one, and scrobbles to
//! Rocksky once a track actually starts playing. With autoplay on, it keeps going past the
//! end of the queue with tracks SoundCloud suggests. In [DJ mode](dj), Claude fills the
//! queue five songs at a time instead. Front-ends send it commands and render the
//! [`PlayerEvent`]s it emits.
//!
//! The backend is either the built-in [`AudioPlayer`] (rodio) or a platform player speaking
//! the same `AudioCommand`/`AudioEvent` protocol, such as AVPlayer on macOS, which can also
//! play FairPlay-protected tracks.

mod dj;

pub use dj::{Direction, DjRequest, DjRequestItem, DjStart, DjState};

use crate::api::{SoundCloudClient, Stream, Track};
use crate::audio::{AudioCommand, AudioEvent, AudioPlayer, cache};
use crate::rocksky;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

/// How far through a track (as a fraction of its duration) to start preloading the next one.
const PRELOAD_AT_FRACTION: f32 = 0.25;

/// How many suggested tracks autoplay adds when the queue runs out
const AUTOPLAY_TRACKS: usize = 10;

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
///
/// Shuffling puts the current track first and the rest in a random order after it, and
/// remembers the order before, so turning shuffle off goes back to it. Edits made while
/// shuffled are kept when unshuffling: tracks added are placed where they were added, and
/// tracks removed stay removed.
#[derive(Debug, Clone, Default)]
pub struct Queue {
    tracks: Vec<Track>,
    /// Tells entries apart, since one track can be queued twice. Parallel to `tracks`.
    keys: Vec<u64>,
    index: usize,
    next_key: u64,
    /// While shuffled, the order of the entries before shuffling
    unshuffled: Option<Vec<u64>>,
}

impl Queue {
    /// Create a queue starting at `index`, which is clamped into range.
    #[must_use]
    pub fn new(tracks: Vec<Track>, index: usize) -> Self {
        let index = index.min(tracks.len().saturating_sub(1));
        let keys = (0..tracks.len() as u64).collect();
        Self { next_key: tracks.len() as u64, tracks, keys, index, unshuffled: None }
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

    #[must_use]
    pub fn is_shuffled(&self) -> bool {
        self.unshuffled.is_some()
    }

    /// The current track is the last one
    #[must_use]
    pub fn at_end(&self) -> bool {
        !self.tracks.is_empty() && self.index == self.tracks.len() - 1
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

    /// Put the current track first, and the others after it in a random order.
    pub fn shuffle(&mut self) {
        if self.tracks.is_empty() {
            return;
        }
        if self.unshuffled.is_none() {
            self.unshuffled = Some(self.keys.clone());
        }
        let mut entries: Vec<(u64, Track)> = self.keys.drain(..).zip(self.tracks.drain(..)).collect();
        let current = entries.remove(self.index);
        fastrand::shuffle(&mut entries);
        entries.insert(0, current);
        (self.keys, self.tracks) = entries.into_iter().unzip();
        self.index = 0;
    }

    /// Go back to the order before shuffling, keeping the current track current.
    pub fn unshuffle(&mut self) {
        let Some(order) = self.unshuffled.take() else { return };
        let current = self.keys.get(self.index).copied();
        let mut entries: std::collections::HashMap<u64, Track> =
            self.keys.drain(..).zip(self.tracks.drain(..)).collect();
        for key in order {
            if let Some(track) = entries.remove(&key) {
                self.keys.push(key);
                self.tracks.push(track);
            }
        }
        self.index = current.and_then(|key| self.keys.iter().position(|k| *k == key)).unwrap_or(0);
    }

    /// Queue `tracks` to play straight after the current one.
    pub fn play_next(&mut self, tracks: Vec<Track>) {
        let at = if self.tracks.is_empty() { 0 } else { self.index + 1 };
        let current = self.keys.get(self.index).copied();
        let keys = self.insert(at, tracks);
        // Unshuffling keeps them after the track they were queued behind
        if let Some(order) = &mut self.unshuffled {
            let at = current.and_then(|key| order.iter().position(|k| *k == key)).map_or(order.len(), |i| i + 1);
            order.splice(at..at, keys);
        }
    }

    /// Queue `tracks` after everything else.
    pub fn add(&mut self, tracks: Vec<Track>) {
        let keys = self.insert(self.tracks.len(), tracks);
        if let Some(order) = &mut self.unshuffled {
            order.extend(keys);
        }
    }

    fn insert(&mut self, at: usize, tracks: Vec<Track>) -> Vec<u64> {
        let keys: Vec<u64> = (self.next_key..self.next_key + tracks.len() as u64).collect();
        self.next_key += tracks.len() as u64;
        self.keys.splice(at..at, keys.iter().copied());
        self.tracks.splice(at..at, tracks);
        keys
    }

    /// Take the track at `index` out of the queue. The current track can't be removed.
    /// Returns false, changing nothing, if it is the current track or out of range.
    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.tracks.len() || index == self.index {
            return false;
        }
        self.tracks.remove(index);
        let key = self.keys.remove(index);
        if index < self.index {
            self.index -= 1;
        }
        if let Some(order) = &mut self.unshuffled {
            order.retain(|k| *k != key);
        }
        true
    }

    /// Move the track at `from` so it ends up at `to`. The current track stays current,
    /// wherever it ends up. Returns false, changing nothing, if either is out of range.
    pub fn move_track(&mut self, from: usize, to: usize) -> bool {
        let len = self.tracks.len();
        if from >= len || to >= len {
            return false;
        }
        let current = self.keys[self.index];
        let track = self.tracks.remove(from);
        let key = self.keys.remove(from);
        self.tracks.insert(to, track);
        self.keys.insert(to, key);
        self.index = self.keys.iter().position(|k| *k == current).unwrap_or(0);
        true
    }
}

/// Something the UI should reflect.
#[derive(Debug, Clone)]
pub enum PlayerEvent {
    /// The queue was replaced. `index` is the current track (`None` once the queue is cleared).
    QueueChanged { tracks: Vec<Track>, index: Option<usize> },
    /// The queue was edited, shuffled or extended by autoplay. The current track hasn't
    /// changed, though its `index` may have.
    QueueUpdated { tracks: Vec<Track>, index: Option<usize> },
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
    /// DJ mode started, or something about the session changed; `None` once it's over.
    /// Its positions are in the queue of the latest queue event.
    DjChanged(Option<DjState>),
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
    Seek(f32),
    SetShuffle(bool),
    SetAutoplay(bool),
    PlayNext(Vec<Track>),
    AddToQueue(Vec<Track>),
    RemoveFromQueue(usize),
    MoveInQueue { from: usize, to: usize },
    StartDj { start: DjStart, likes: Vec<Track> },
    StopDj,
    DirectDj(Direction),
    ShuffleDjSets,
    RequestDj(DjRequestItem),
    CancelDjRequest(u64),
    MoveDjRequest { id: u64, to: usize },
}

/// Results of work the controller spawned, fed back into its loop.
enum Internal {
    StreamResolved {
        /// The `Controller::generation` the lookup was started for
        generation: u64,
        result: Result<Stream, String>,
    },
    PreloadResolved { track_id: u64, result: Result<String, String> },
    /// Suggestions to follow the track `after`, the last in the queue when they were asked for
    Suggested { after: u64, result: Result<Vec<Track>, String> },
    /// DJ mode has its next set, or couldn't pick one
    DjPicked(dj::PickDone),
    /// DJ requests changed a moment ago
    DjRepick,
}

type EventHandler = Box<dyn Fn(PlayerEvent) + Send + Sync>;

/// Handle to a running playback controller. Cheap to call from any thread: every method
/// just queues a command. Clones control the same controller, which (with its audio thread)
/// shuts down once every clone is dropped.
#[derive(Clone)]
pub struct PlaybackController {
    commands: mpsc::UnboundedSender<Command>,
}

impl std::fmt::Debug for PlaybackController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaybackController").finish_non_exhaustive()
    }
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
        Self::spawn_with_picker(runtime, backend, dj::picker(), on_event)
    }

    /// [`Self::spawn`], with something else picking the songs in DJ mode
    fn spawn_with_picker(
        runtime: &tokio::runtime::Handle,
        backend: AudioBackend,
        picker: dj::Picker,
        on_event: impl Fn(PlayerEvent) + Send + Sync + 'static,
    ) -> Self {
        let (commands, receiver) = mpsc::unbounded_channel();
        runtime.spawn(run(receiver, backend, picker, Box::new(on_event)));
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

    /// Replace the queue and start playing `tracks[index]`. This ends DJ mode.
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

    /// Jump to `seconds` into the current track, if one is playing or paused.
    pub fn seek(&self, seconds: f32) {
        self.send(Command::Seek(seconds));
    }

    /// Shuffle the queue (and queues played from now on), or put it back in order.
    pub fn set_shuffle(&self, on: bool) {
        self.send(Command::SetShuffle(on));
    }

    /// When the queue runs out, keep playing tracks SoundCloud suggests. Off by default.
    pub fn set_autoplay(&self, on: bool) {
        self.send(Command::SetAutoplay(on));
    }

    /// Queue `tracks` straight after the current one. With nothing queued, play them.
    pub fn play_next(&self, tracks: Vec<Track>) {
        self.send(Command::PlayNext(tracks));
    }

    /// Queue `tracks` at the end. With nothing queued, play them.
    pub fn add_to_queue(&self, tracks: Vec<Track>) {
        self.send(Command::AddToQueue(tracks));
    }

    /// Take a track out of the queue. The current track can't be removed.
    pub fn remove_from_queue(&self, index: usize) {
        self.send(Command::RemoveFromQueue(index));
    }

    /// Move the track at `from` in the queue so it ends up at `to`.
    pub fn move_in_queue(&self, from: usize, to: usize) {
        self.send(Command::MoveInQueue { from, to });
    }

    /// Start DJ mode: Claude picks the songs, five at a time, some of them from `likes`.
    /// Until it's stopped, or something else is played, shuffle, repeating the queue and
    /// autoplay don't apply.
    pub fn start_dj(&self, start: DjStart, likes: Vec<Track>) {
        self.send(Command::StartDj { start, likes });
    }

    /// End DJ mode. What's lined up stays in the queue.
    pub fn stop_dj(&self) {
        self.send(Command::StopDj);
    }

    /// Pick the next five songs now, going this way. Until they start playing, another
    /// direction replaces them.
    pub fn direct_dj(&self, direction: Direction) {
        self.send(Command::DirectDj(direction));
    }

    /// Shuffle the songs still to play in DJ mode, within each set.
    pub fn shuffle_dj_sets(&self) {
        self.send(Command::ShuffleDjSets);
    }

    /// Ask the DJ for something. It's worked into an upcoming set, and influences the
    /// songs around it.
    pub fn request_dj(&self, item: DjRequestItem) {
        self.send(Command::RequestDj(item));
    }

    pub fn cancel_dj_request(&self, id: u64) {
        self.send(Command::CancelDjRequest(id));
    }

    /// Move a request so it ends up at `to` in the line.
    pub fn move_dj_request(&self, id: u64, to: usize) {
        self.send(Command::MoveDjRequest { id, to });
    }

    fn send(&self, command: Command) {
        // Only fails if the controller task has gone, and then there is nothing to control.
        let _ = self.commands.send(command);
    }
}

async fn run(
    mut commands: mpsc::UnboundedReceiver<Command>,
    backend: AudioBackend,
    picker: dj::Picker,
    on_event: EventHandler,
) {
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
        shuffle: false,
        autoplay: false,
        suggesting_after: None,
        suggestions_pending: false,
        waiting_for_suggestions: false,
        dj: None,
        picker,
        picks_started: 0,
        status: PlaybackStatus::Stopped,
        position: 0.0,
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
    shuffle: bool,
    autoplay: bool,
    /// The track autoplay last asked for suggestions to follow, so it asks once per track
    suggesting_after: Option<u64>,
    /// Suggestions have been asked for and haven't arrived
    suggestions_pending: bool,
    /// The queue ran out before the suggestions (or the DJ's next set) arrived: play them
    /// as soon as they do
    waiting_for_suggestions: bool,
    /// DJ mode, while it's on
    dj: Option<dj::Dj>,
    picker: dj::Picker,
    /// Tells the sets being picked apart, so one that has been replaced is ignored
    picks_started: u64,
    status: PlaybackStatus,
    /// Elapsed seconds in the current track
    position: f32,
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
                self.forget_dj();
                self.queue = Queue::new(tracks, index);
                if self.shuffle {
                    self.queue.shuffle();
                }
                self.suggesting_after = None;
                self.waiting_for_suggestions = false;
                self.emit(PlayerEvent::QueueChanged {
                    tracks: self.queue.tracks().to_vec(),
                    index: self.queue.index(),
                });
                self.start_current();
            }
            Command::PlayIndex(index) => {
                self.dj_song_left(false);
                self.jump_to(index);
            }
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
            Command::Next => {
                self.dj_song_left(false);
                match self.queue.next_index(self.repeat_mode(), false) {
                    Some(index) => self.jump_to(index),
                    // Keep playing until what's next arrives, then skip to it
                    None if self.more_is_coming() => self.waiting_for_suggestions = true,
                    // Skipping past the last track ends playback
                    None => self.stop().await,
                }
            }
            Command::Previous => {
                let index = match self.queue.index() {
                    // Wrapping round would skip ahead to the DJ's next set
                    Some(0) if self.dj.is_some() => Some(0),
                    _ => self.queue.previous_index(),
                };
                if let Some(index) = index {
                    self.jump_to(index);
                }
            }
            Command::Reset => {
                self.stop().await;
                self.forget_dj();
                self.queue = Queue::default();
                self.suggesting_after = None;
                self.waiting_for_suggestions = false;
                self.preload_triggered = false;
                cache::clear_cache();
                self.emit(PlayerEvent::QueueChanged { tracks: Vec::new(), index: None });
            }
            Command::SetVolume(volume) => {
                self.volume = volume.clamp(0.0, 1.0);
                self.send_audio(AudioCommand::SetVolume(self.volume)).await;
            }
            Command::SetRepeatMode(mode) => {
                self.repeat = mode;
                self.suggest_if_at_end();
            }
            Command::Seek(seconds) => {
                if matches!(self.status, PlaybackStatus::Playing | PlaybackStatus::Paused) {
                    let seconds = seconds.max(0.0);
                    self.position = seconds;
                    self.send_audio(AudioCommand::Seek(seconds)).await;
                    // Show the new position now, rather than at the engine's next tick
                    self.emit(PlayerEvent::Position(seconds));
                }
            }
            Command::SetShuffle(on) => {
                self.shuffle = on;
                // The DJ's sets stay in order; this is for the next queue
                if self.dj.is_some() {
                    return;
                }
                if on {
                    self.queue.shuffle();
                } else {
                    self.queue.unshuffle();
                }
                self.queue_updated();
            }
            Command::SetAutoplay(on) => {
                self.autoplay = on;
                self.suggest_if_at_end();
            }
            Command::PlayNext(tracks) => self.enqueue(tracks, true),
            Command::AddToQueue(tracks) => self.enqueue(tracks, false),
            Command::RemoveFromQueue(index) => {
                let track = self.queue.get(index).cloned();
                if self.queue.remove(index) {
                    if let Some(track) = track {
                        self.dj_song_removed(track);
                    }
                    self.queue_updated();
                }
            }
            Command::MoveInQueue { from, to } => {
                if self.queue.move_track(from, to) {
                    self.queue_updated();
                }
            }
            Command::StartDj { start, likes } => self.start_dj(start, likes),
            Command::StopDj => self.stop_dj().await,
            Command::DirectDj(direction) => self.direct_dj(direction),
            Command::ShuffleDjSets => self.shuffle_dj_sets(),
            Command::RequestDj(item) => self.request_dj(item),
            Command::CancelDjRequest(id) => self.cancel_dj_request(id),
            Command::MoveDjRequest { id, to } => self.move_dj_request(id, to),
        }
    }

    /// Add tracks after the current one (`next`) or at the end. With nothing queued, play them.
    fn enqueue(&mut self, tracks: Vec<Track>, next: bool) {
        if tracks.is_empty() {
            return;
        }
        if self.queue.tracks().is_empty() {
            self.queue = Queue::new(tracks, 0);
            self.emit(PlayerEvent::QueueChanged { tracks: self.queue.tracks().to_vec(), index: self.queue.index() });
            self.start_current();
            return;
        }
        if next {
            self.queue.play_next(tracks);
        } else {
            self.queue.add(tracks);
        }
        // The track after this one may have changed, so preload again
        self.preload_triggered = false;
        self.queue_updated();
    }

    fn queue_updated(&mut self) {
        self.emit(PlayerEvent::QueueUpdated { tracks: self.queue.tracks().to_vec(), index: self.queue.index() });
        self.look_ahead();
    }

    /// Make sure there's something to play once the queue runs out
    fn look_ahead(&mut self) {
        if self.dj.is_some() {
            self.update_dj();
        } else {
            self.suggest_if_at_end();
        }
    }

    /// Tracks to follow the end of the queue have been asked for and haven't arrived
    fn more_is_coming(&self) -> bool {
        self.dj.as_ref().map_or(self.suggestions_pending, dj::Dj::is_picking)
    }

    /// With autoplay on, once the last track in the queue is playing, ask SoundCloud what
    /// should follow it.
    fn suggest_if_at_end(&mut self) {
        if self.dj.is_some()
            || !self.autoplay
            || self.repeat == RepeatMode::All
            || !self.queue.at_end()
            || self.suggestions_pending
        {
            return;
        }
        let (Some(track), Some(client)) = (self.queue.current(), self.client.clone()) else { return };
        if self.suggesting_after == Some(track.id) {
            return;
        }
        let after = track.id;
        self.suggesting_after = Some(after);
        self.suggestions_pending = true;
        let internal = self.internal.clone();
        tokio::spawn(async move {
            let result = client.get_related_tracks(after).await.map_err(|e| e.to_string());
            let _ = internal.send(Internal::Suggested { after, result });
        });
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
            AudioEvent::Finished => {
                // Unless it was skipped, and only played on until there was something to skip to
                if !self.waiting_for_suggestions {
                    self.dj_song_left(true);
                }
                match self.queue.next_index(self.repeat_mode(), true) {
                    Some(index) => self.jump_to(index),
                    None if self.more_is_coming() => {
                        self.waiting_for_suggestions = true;
                        self.set_status(PlaybackStatus::Buffering);
                    }
                    None => {
                        self.set_status(PlaybackStatus::Stopped);
                        self.emit(PlayerEvent::Position(0.0));
                    }
                }
            }
            AudioEvent::Error(error) => self.fail(error),
            AudioEvent::DrmProtected { drm_type, track_url } => {
                eprintln!("[playback] DRM-protected content ({drm_type})");
                self.starting = false;
                self.set_status(PlaybackStatus::Stopped);
                self.emit(PlayerEvent::DrmProtected { track_url });
            }
            AudioEvent::Position(seconds) => {
                self.position = seconds;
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
            Internal::Suggested { after, result } => {
                self.suggestions_pending = false;
                if self.dj.is_some() {
                    return;
                }
                let waiting = std::mem::take(&mut self.waiting_for_suggestions);
                // Only if the track they follow is still the last
                let still_last = self.queue.at_end() && self.queue.current().map(|t| t.id) == Some(after);
                let mut queued: std::collections::HashSet<u64> = self.queue.tracks().iter().map(|t| t.id).collect();
                let suggestions: Vec<Track> = match result {
                    Ok(tracks) => tracks.into_iter().filter(|t| queued.insert(t.id)).take(AUTOPLAY_TRACKS).collect(),
                    Err(error) => {
                        eprintln!("[autoplay] Couldn't get suggestions: {error}");
                        Vec::new()
                    }
                };
                if still_last && !suggestions.is_empty() {
                    self.queue.add(suggestions);
                    self.preload_triggered = false;
                    self.queue_updated();
                    if waiting {
                        self.jump_to(self.queue.index().map_or(0, |i| i + 1));
                    }
                } else if waiting {
                    // The queue ran out and there's nothing to follow it
                    self.stop().await;
                } else if !still_last {
                    // These were for an earlier queue; the current one may want its own
                    self.suggest_if_at_end();
                }
            }
            Internal::DjPicked(done) => self.dj_set_picked(done).await,
            Internal::DjRepick => self.repick_dj_set(),
        }
    }

    fn jump_to(&mut self, index: usize) {
        if self.queue.select(index) {
            self.waiting_for_suggestions = false;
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
        self.position = 0.0;
        self.set_status(PlaybackStatus::Buffering);
        self.emit(PlayerEvent::Position(0.0));

        let Some(client) = self.client.clone() else {
            self.fail("Not signed in to SoundCloud".to_string());
            return;
        };
        self.look_ahead();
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
            .next_index(self.repeat_mode(), true)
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

    fn track(id: u64) -> Track {
        serde_json::from_value(serde_json::json!({ "id": id })).unwrap()
    }

    fn ids(q: &Queue) -> Vec<u64> {
        q.tracks().iter().map(|t| t.id).collect()
    }

    fn current(q: &Queue) -> Option<u64> {
        q.current().map(|t| t.id)
    }

    #[test]
    fn shuffle_puts_the_current_track_first_and_keeps_every_track() {
        let mut q = queue(20, 7);
        q.shuffle();
        assert!(q.is_shuffled());
        assert_eq!((q.index(), current(&q)), (Some(0), Some(7)));
        let mut shuffled = ids(&q);
        shuffled.sort_unstable();
        assert_eq!(shuffled, (0..20).collect::<Vec<_>>());
    }

    #[test]
    fn unshuffle_restores_the_order_and_keeps_the_current_track() {
        let mut q = queue(20, 7);
        q.shuffle();
        q.select(5);
        let playing = current(&q);
        q.unshuffle();
        assert!(!q.is_shuffled());
        assert_eq!(ids(&q), (0..20).collect::<Vec<_>>());
        assert_eq!(current(&q), playing);
        assert_eq!(q.index(), playing.map(|id| usize::try_from(id).unwrap()));
    }

    #[test]
    fn shuffling_keeps_a_track_queued_twice() {
        let mut q = Queue::new(vec![track(1), track(2), track(1)], 2);
        q.shuffle();
        q.unshuffle();
        assert_eq!(ids(&q), vec![1, 2, 1]);
        // Still the second copy
        assert_eq!(q.index(), Some(2));
    }

    #[test]
    fn play_next_goes_straight_after_the_current_track() {
        let mut q = queue(4, 1);
        q.play_next(vec![track(10), track(11)]);
        assert_eq!(ids(&q), vec![0, 1, 10, 11, 2, 3]);
        assert_eq!(current(&q), Some(1));

        let mut empty = Queue::default();
        empty.play_next(vec![track(10)]);
        assert_eq!((ids(&empty), current(&empty)), (vec![10], Some(10)));
    }

    #[test]
    fn tracks_queued_while_shuffled_stay_put_when_unshuffling() {
        let mut q = queue(6, 2);
        q.shuffle();
        q.play_next(vec![track(10)]);
        assert_eq!(q.get(1).map(|t| t.id), Some(10));
        q.add(vec![track(11)]);
        assert_eq!(q.tracks().last().map(|t| t.id), Some(11));
        q.unshuffle();
        // 10 was queued behind 2, which was playing; 11 went on the end
        assert_eq!(ids(&q), vec![0, 1, 2, 10, 3, 4, 5, 11]);
        assert_eq!(current(&q), Some(2));
    }

    #[test]
    fn removes_any_track_but_the_current_one() {
        let mut q = queue(5, 2);
        assert!(!q.remove(2));
        assert!(!q.remove(5));
        assert!(q.remove(0));
        assert_eq!((ids(&q), current(&q)), (vec![1, 2, 3, 4], Some(2)));
        assert!(q.remove(3));
        assert_eq!((ids(&q), current(&q)), (vec![1, 2, 3], Some(2)));

        // Removed while shuffled stays removed
        q.shuffle();
        let gone = q.get(1).map(|t| t.id).unwrap();
        assert!(q.remove(1));
        q.unshuffle();
        assert!(!ids(&q).contains(&gone));
        assert_eq!(current(&q), Some(2));
    }

    #[test]
    fn moving_tracks_keeps_the_current_one_current() {
        let mut q = queue(5, 2);
        assert!(q.move_track(4, 0));
        assert_eq!((ids(&q), current(&q)), (vec![4, 0, 1, 2, 3], Some(2)));
        assert!(q.move_track(3, 4));
        assert_eq!((ids(&q), current(&q)), (vec![4, 0, 1, 3, 2], Some(2)));
        assert!(!q.move_track(0, 5));
    }

    #[test]
    fn knows_when_it_is_at_the_end() {
        assert!(queue(3, 2).at_end());
        assert!(!queue(3, 1).at_end());
        assert!(!Queue::default().at_end());
    }

    /// A controller with no audio engine behind it, recording the events it emits.
    struct Harness {
        controller: PlaybackController,
        events: mpsc::UnboundedReceiver<PlayerEvent>,
        // Kept so the controller's audio channels stay open
        _audio_commands: mpsc::Receiver<AudioCommand>,
        _audio_events: mpsc::Sender<AudioEvent>,
    }

    impl Harness {
        fn new() -> Self {
            let (commands, audio_commands) = mpsc::channel(32);
            let (audio_events, events) = mpsc::channel(32);
            let backend = AudioBackend { commands, events, fairplay: false, preload: false };
            let (sender, receiver) = mpsc::unbounded_channel();
            let controller = PlaybackController::spawn(&tokio::runtime::Handle::current(), backend, move |event| {
                let _ = sender.send(event);
            });
            Self { controller, events: receiver, _audio_commands: audio_commands, _audio_events: audio_events }
        }

        /// The track IDs and index of the next `QueueUpdated`
        async fn queue_update(&mut self) -> (Vec<u64>, Option<usize>) {
            loop {
                let event = tokio::time::timeout(std::time::Duration::from_secs(5), self.events.recv())
                    .await
                    .expect("no queue update arrived")
                    .expect("the controller stopped");
                if let PlayerEvent::QueueUpdated { tracks, index } = event {
                    return (tracks.iter().map(|t| t.id).collect(), index);
                }
            }
        }
    }

    #[tokio::test]
    async fn controller_edits_and_shuffles_the_queue() {
        let mut h = Harness::new();
        // Nobody's signed in, so nothing plays, but the queue is still there to edit
        h.controller.play_queue(vec![track(1), track(2), track(3)], 0);
        h.controller.play_next(vec![track(9)]);
        assert_eq!(h.queue_update().await, (vec![1, 9, 2, 3], Some(0)));
        h.controller.add_to_queue(vec![track(8)]);
        assert_eq!(h.queue_update().await, (vec![1, 9, 2, 3, 8], Some(0)));
        h.controller.move_in_queue(4, 0);
        assert_eq!(h.queue_update().await, (vec![8, 1, 9, 2, 3], Some(1)));
        h.controller.remove_from_queue(0);
        assert_eq!(h.queue_update().await, (vec![1, 9, 2, 3], Some(0)));

        h.controller.set_shuffle(true);
        let (mut shuffled, index) = h.queue_update().await;
        assert_eq!((shuffled[0], index), (1, Some(0)));
        shuffled.sort_unstable();
        assert_eq!(shuffled, vec![1, 2, 3, 9]);
        h.controller.set_shuffle(false);
        assert_eq!(h.queue_update().await, (vec![1, 9, 2, 3], Some(0)));
    }

    #[tokio::test]
    async fn autoplay_follows_the_last_track_with_suggestions() {
        let related = serde_json::json!({
            // 1 is already queued, and 5 is suggested twice
            "collection": [{ "id": 1 }, { "id": 5 }, { "id": 6 }, { "id": 5 }],
            "next_href": null,
        });
        let (base_url, _) = crate::api::test_server::serve(vec![(200, related.to_string())]).await;
        let client = SoundCloudClient::new("test-token").with_api_base(base_url);

        let mut h = Harness::new();
        h.controller.set_client(Some(client));
        h.controller.set_autoplay(true);
        // The tracks have no streams, so they fail to play without asking the server
        h.controller.play_queue(vec![track(1), track(2)], 1);
        assert_eq!(h.queue_update().await, (vec![1, 2, 5, 6], Some(1)));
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
