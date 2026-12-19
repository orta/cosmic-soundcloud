// SPDX-License-Identifier: MPL-2.0

//! DJ mode: the queue is filled five songs at a time, picked by Claude.
//!
//! The listener steers with a [`Direction`] for the next five, and lines up requests that
//! the DJ works into upcoming sets. [`Dj`] is the session: which queue entries make up the
//! set playing and the next one, the requests, and how songs went down. [`pick_set`] asks
//! Claude ([`crate::claude::dj`]) for a set and finds its songs on SoundCloud. The
//! [`Controller`] here joins the two to the queue.
//!
//! The next set is picked when the listener asks for a direction, or once the set playing
//! is down to its last two songs. Until a set starts it can be picked again, which a new
//! direction or a change to its requests does.

use super::{Controller, Internal, PlaybackStatus, PlayerEvent, Queue, RepeatMode};
use crate::api::{SoundCloudClient, Track};
use crate::claude::{ClaudeError, dj as claude};
use crate::claude::dj::{Listed, Opening, Outcome, Pick, Played, Requested, SET_SIZE};
use crate::matching;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;

pub use crate::claude::dj::Direction;

/// How many requests a set takes, leaving the DJ some songs of its own
const REQUESTS_PER_SET: usize = 2;
/// Pick the next set once this many songs are left after the one playing: from the fourth
/// of five, there's time for Claude to answer before the set ends
const PICK_WITH_LEFT: usize = 1;
/// How many of the listener's likes Claude chooses from for a set
const LIKES_OFFERED: usize = 40;
/// Wait this long after a change to the requests before picking again, so that lining up
/// several asks Claude once
const REPICK_DELAY: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 4_000 });
/// A song left after this much of it counts as heard to the end
const FINISHED_FRACTION: f32 = 0.8;

/// What to start a session from
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant, reason = "it's only passed along once")]
pub enum DjStart {
    /// Play this track, and follow on from it. If it's already playing, it carries on.
    Track(Track),
    /// Open with one of the listener's likes
    Likes,
}

/// Something the listener asked the DJ to play
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant, reason = "there are only ever a few, so boxing tracks isn't worth it")]
pub enum DjRequestItem {
    Track(Track),
    /// Any song by the artist
    Artist { id: u64, name: String },
    /// Any song on the album
    Album { id: u64, title: String, artist: String },
}

impl DjRequestItem {
    /// Tells requests for the same thing apart from others
    fn key(&self) -> (u8, u64) {
        match self {
            Self::Track(track) => (0, track.id),
            Self::Artist { id, .. } => (1, *id),
            Self::Album { id, .. } => (2, *id),
        }
    }

    /// How Claude is told about it, outside the set it's due in
    fn label(&self) -> String {
        match self {
            Self::Track(track) => label(track),
            Self::Artist { name, .. } => format!("something by {name}"),
            Self::Album { title, artist, .. } => format!("something from the album {}", album_name(artist, title)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DjRequest {
    pub id: u64,
    pub item: DjRequestItem,
    /// Due in the next set, rather than a later one
    pub in_next_set: bool,
}

/// The session, as shown to the user. Positions are in the queue.
#[derive(Debug, Clone)]
pub struct DjState {
    /// Counts up from 1. It's 0 while the opening track plays and the first set is picked.
    pub set_number: u32,
    /// Where the set playing starts
    pub set_start: usize,
    /// Where the next set starts, once it's been picked
    pub next_start: Option<usize>,
    /// Labels Claude gave for where the next set could go
    pub directions: Vec<String>,
    /// Where the next set is going, once it's being picked or has been
    pub next_direction: Option<Direction>,
    /// Claude is picking the next set
    pub picking: bool,
    pub requests: Vec<DjRequest>,
    /// Something the listener should know, such as why a request won't play
    pub note: Option<String>,
}

/// The session. Songs are known by their keys in the [`Queue`], as they can be moved.
pub(super) struct Dj {
    opening: Opening,
    likes: Vec<Track>,
    set_number: u32,
    current: Set,
    /// Picked, and not started
    next: Option<Set>,
    picking: Option<Picking>,
    /// Waiting to pick again after a change to the requests
    repick: Option<Task>,
    /// What the listener did with each song played
    outcomes: HashMap<u64, Outcome>,
    /// In the order they'll play
    requests: Vec<(u64, DjRequestItem)>,
    next_request_id: u64,
    /// Requests in the latest set, whose feel carries on for one more
    recent_requests: Vec<String>,
    /// Picks the listener passed over for another direction, or took out of the queue
    turned_down: Vec<Track>,
    note: Option<String>,
}

#[derive(Debug, Default)]
struct Set {
    keys: Vec<u64>,
    direction: Direction,
    /// Where Claude suggests going after it
    directions: Vec<String>,
    /// IDs of the requests in it
    requests: Vec<u64>,
}

struct Picking {
    id: u64,
    direction: Direction,
    requests: Vec<u64>,
    _task: Task,
}

/// Stops the work when dropped, which also kills any `claude` process it's waiting for
struct Task(tokio::task::AbortHandle);

impl Task {
    fn spawn(future: impl Future<Output = ()> + Send + 'static) -> Self {
        Self(tokio::spawn(future).abort_handle())
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// What [`pick_set`] needs to know to pick a set
#[derive(Debug, Clone)]
pub(super) struct Plan {
    /// Everything for Claude except `requests`, which need looking up
    ask: claude::Request,
    requests: Vec<(u64, DjRequestItem)>,
    /// The tracks in `ask.likes`
    likes: Vec<Track>,
    /// Tracks that have played, are lined up or were turned down
    exclude: HashSet<u64>,
    /// The set follows this one
    last: Track,
    /// The player can license FairPlay streams
    fairplay: bool,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Picked {
    tracks: Vec<Track>,
    /// IDs of the tracks that were requested
    requested: HashSet<u64>,
    /// Names of the requests no track was found for
    unfilled: Vec<String>,
    directions: Vec<String>,
    /// Why Claude didn't pick these
    note: Option<String>,
}

type PickResult = Result<Picked, String>;

/// [`pick_set`], or a stand-in for it in tests
pub(super) type Picker =
    Arc<dyn Fn(SoundCloudClient, Plan) -> Pin<Box<dyn Future<Output = PickResult> + Send>> + Send + Sync>;

pub(super) fn picker() -> Picker {
    Arc::new(|client, plan| Box::pin(pick_set(client, plan)))
}

/// What a [`Picking`] came back with
pub(super) struct PickDone {
    id: u64,
    result: PickResult,
}

impl Dj {
    fn new(opening: Opening, likes: Vec<Track>, opener: u64) -> Self {
        Self {
            opening,
            likes,
            set_number: 0,
            current: Set { keys: vec![opener], ..Set::default() },
            next: None,
            picking: None,
            repick: None,
            outcomes: HashMap::new(),
            requests: Vec::new(),
            next_request_id: 0,
            recent_requests: Vec::new(),
            turned_down: Vec::new(),
            note: None,
        }
    }

    pub(super) fn is_picking(&self) -> bool {
        self.picking.is_some()
    }

    fn state(&self, queue: &Queue) -> DjState {
        let first = |set: &Set| queue.positions(&set.keys).first().copied();
        let direction = self.picking.as_ref().map(|p| &p.direction).or(self.next.as_ref().map(|n| &n.direction));
        DjState {
            set_number: self.set_number,
            set_start: first(&self.current).unwrap_or(queue.index).min(queue.index),
            next_start: self.next.as_ref().and_then(first),
            directions: self.current.directions.clone(),
            next_direction: direction.cloned(),
            picking: self.is_picking(),
            requests: self
                .requests
                .iter()
                .enumerate()
                .map(|(i, (id, item))| DjRequest { id: *id, item: item.clone(), in_next_set: i < REQUESTS_PER_SET })
                .collect(),
            note: self.note.clone(),
        }
    }

    /// Catch up with the queue: songs may have been removed, or the next set started.
    fn follow(&mut self, queue: &Queue) {
        let queued: HashSet<u64> = queue.keys.iter().copied().collect();
        self.current.keys.retain(|key| queued.contains(key));
        let Some(next) = &mut self.next else { return };
        next.keys.retain(|key| queued.contains(key));
        match queue.positions(&next.keys).first() {
            // Every song was taken out of it
            None => self.next = None,
            Some(first) if *first <= queue.index => {
                let started = self.next.take().unwrap_or_default();
                self.start_set(started);
            }
            Some(_) => {}
        }
    }

    /// `set` is the one playing now, so its requests are done
    fn start_set(&mut self, set: Set) {
        self.set_number += 1;
        self.note = None;
        let (done, waiting) = std::mem::take(&mut self.requests).into_iter().partition(|(id, _)| set.requests.contains(id));
        self.requests = waiting;
        let done: Vec<(u64, DjRequestItem)> = done;
        self.recent_requests = done.iter().map(|(_, item)| item.label()).collect();
        self.current = set;
    }

    /// IDs of the requests for the next set
    fn due(&self) -> Vec<u64> {
        self.requests.iter().take(REQUESTS_PER_SET).map(|(id, _)| *id).collect()
    }

    /// The next set is picked, or being picked, without the requests that are now due
    fn needs_repick(&self) -> bool {
        let included = self.picking.as_ref().map(|p| &p.requests).or(self.next.as_ref().map(|n| &n.requests));
        // Their order doesn't matter: Claude decides where they go
        included.is_some_and(|included| {
            let due = self.due();
            included.len() != due.len() || !due.iter().all(|id| included.contains(id))
        })
    }

    /// Everything needed to pick the set that will follow what's lined up
    fn plan(&self, queue: &Queue, direction: Direction, fairplay: bool) -> Option<Plan> {
        // The next set gives way to the one being picked
        let replaced: &[u64] = self.next.as_ref().map_or(&[], |next| &next.keys);
        let kept = || queue.keys.iter().zip(&queue.tracks).enumerate().filter(|(_, (key, _))| !replaced.contains(key));

        let lined_up: Vec<&Track> = kept().filter(|(i, _)| *i >= queue.index).map(|(_, (_, track))| track).collect();
        let last = (*lined_up.last()?).clone();
        let played = kept()
            .filter(|(i, _)| *i < queue.index)
            .filter_map(|(_, (key, track))| Some(Played { song: label(track), outcome: *self.outcomes.get(key)? }))
            .collect();
        let exclude: HashSet<u64> =
            kept().map(|(_, (_, track))| track.id).chain(self.turned_down.iter().map(|t| t.id)).collect();

        // Offer different likes each time, so that sets vary
        let mut likes: Vec<Track> =
            self.likes.iter().filter(|t| !exclude.contains(&t.id) && is_playable(t, fairplay)).cloned().collect();
        fastrand::shuffle(&mut likes);
        likes.truncate(LIKES_OFFERED);

        let requests: Vec<(u64, DjRequestItem)> = self.requests.iter().take(REQUESTS_PER_SET).cloned().collect();
        Some(Plan {
            ask: claude::Request {
                opening: self.opening.clone(),
                direction,
                played,
                lined_up: lined_up.into_iter().map(label).collect(),
                likes: likes.iter().map(label).collect(),
                requests: Vec::new(),
                waiting: self.requests.iter().skip(REQUESTS_PER_SET).map(|(_, item)| item.label()).collect(),
                recent_requests: self.recent_requests.clone(),
                turned_down: self.turned_down.iter().map(label).collect(),
            },
            requests,
            likes,
            exclude,
            last,
            fairplay,
        })
    }
}

impl Controller {
    /// Start a session, replacing the queue and any session already going.
    pub(super) fn start_dj(&mut self, start: DjStart, likes: Vec<Track>) {
        let (opening, opener) = match start {
            DjStart::Track(track) => (Opening::Song(label(&track)), track),
            DjStart::Likes => {
                let playable: Vec<&Track> = likes.iter().filter(|t| is_playable(t, self.fairplay)).collect();
                let Some(opener) = fastrand::choice(playable) else {
                    self.emit(PlayerEvent::Error("None of your likes can be played here, so there's nothing to start from.".into()));
                    return;
                };
                (Opening::Likes, opener.clone())
            }
        };

        let playing = matches!(self.status, PlaybackStatus::Playing | PlaybackStatus::Paused)
            && self.queue.current().is_some_and(|current| current.id == opener.id);
        self.queue = Queue::new(vec![opener], 0);
        self.suggesting_after = None;
        self.waiting_for_suggestions = false;
        self.dj = Some(Dj::new(opening, likes, self.queue.keys[0]));
        if playing {
            self.queue_updated();
        } else {
            self.emit(PlayerEvent::QueueChanged { tracks: self.queue.tracks().to_vec(), index: self.queue.index() });
            self.emit_dj();
            self.start_current();
        }
    }

    /// End the session, leaving what it lined up in the queue.
    pub(super) async fn stop_dj(&mut self) {
        if !self.forget_dj() {
            return;
        }
        // Autoplay takes over, if it's on
        self.suggesting_after = None;
        self.suggest_if_at_end();
        if self.waiting_for_suggestions && !self.suggestions_pending {
            self.waiting_for_suggestions = false;
            self.stop().await;
        }
    }

    /// Returns whether there was a session to end
    pub(super) fn forget_dj(&mut self) -> bool {
        let was_on = self.dj.take().is_some();
        if was_on {
            self.emit(PlayerEvent::DjChanged(None));
        }
        was_on
    }

    /// After the queue or the song playing changes: see which set it's in, and pick the
    /// next one if it's time to.
    pub(super) fn update_dj(&mut self) {
        let Some(dj) = &mut self.dj else { return };
        dj.follow(&self.queue);
        let left = self.queue.tracks().len().saturating_sub(self.queue.index + 1);
        if dj.next.is_none() && dj.picking.is_none() && left <= PICK_WITH_LEFT {
            self.pick_next_set(Direction::KeepGoing);
        } else {
            self.emit_dj();
        }
    }

    fn emit_dj(&self) {
        if let Some(dj) = &self.dj {
            self.emit(PlayerEvent::DjChanged(Some(dj.state(&self.queue))));
        }
    }

    /// Start picking the next set, in place of one picked before or still being picked.
    fn pick_next_set(&mut self, direction: Direction) {
        let (Some(dj), Some(client)) = (&mut self.dj, self.client.clone()) else { return };
        let Some(plan) = dj.plan(&self.queue, direction.clone(), self.fairplay) else { return };
        self.picks_started += 1;
        let id = self.picks_started;
        let pick = (self.picker)(client, plan);
        let internal = self.internal.clone();
        let task = Task::spawn(async move {
            let _ = internal.send(Internal::DjPicked(PickDone { id, result: pick.await }));
        });
        dj.repick = None;
        dj.note = None;
        dj.picking = Some(Picking { id, direction, requests: dj.due(), _task: task });
        self.emit_dj();
    }

    /// Pick the next set to go this way. If it's been picked, what's in it is turned down.
    pub(super) fn direct_dj(&mut self, direction: Direction) {
        let Some(dj) = &mut self.dj else { return };
        dj.follow(&self.queue);
        if let Some(next) = &dj.next {
            let requested: HashSet<(u8, u64)> = dj.requests.iter().map(|(_, item)| item.key()).collect();
            let passed_over = self.queue.positions(&next.keys).into_iter().filter_map(|i| self.queue.get(i));
            // A requested song still has to play
            dj.turned_down.extend(passed_over.filter(|t| !requested.contains(&(0, t.id))).cloned());
        }
        self.pick_next_set(direction);
        // If the music stopped for want of a next set, start again with this one
        if self.more_is_coming() && self.status == PlaybackStatus::Stopped && self.queue.at_end() {
            self.waiting_for_suggestions = true;
            self.set_status(PlaybackStatus::Buffering);
        }
    }

    /// Put the songs still to play in another order, within each set.
    pub(super) fn shuffle_dj_sets(&mut self) {
        let Some(dj) = &self.dj else { return };
        let mut shuffled = false;
        for set in std::iter::once(&dj.current).chain(&dj.next) {
            let mut positions = self.queue.positions(&set.keys);
            positions.retain(|position| *position > self.queue.index);
            shuffled |= self.queue.shuffle_positions(&positions);
        }
        if shuffled {
            self.preload_triggered = false;
            self.queue_updated();
        }
    }

    pub(super) fn request_dj(&mut self, item: DjRequestItem) {
        let fairplay = self.fairplay;
        let Some(dj) = &mut self.dj else { return };
        if dj.requests.iter().any(|(_, other)| other.key() == item.key()) {
            return;
        }
        dj.note = None;
        if let DjRequestItem::Track(track) = &item {
            let next: &[u64] = dj.next.as_ref().map_or(&[], |next| &next.keys);
            let coming_up = self.queue.keys.iter().zip(&self.queue.tracks).skip(self.queue.index);
            if coming_up.filter(|(key, _)| !next.contains(key)).any(|(_, queued)| queued.id == track.id) {
                dj.note = Some(format!("“{}” is already in this set.", track.title));
            } else if !is_playable(track, fairplay) {
                dj.note = Some(format!("“{}” can't be played here.", track.title));
            }
        }
        if dj.note.is_none() {
            dj.requests.push((dj.next_request_id, item));
            dj.next_request_id += 1;
        }
        self.requests_changed();
    }

    pub(super) fn cancel_dj_request(&mut self, id: u64) {
        let Some(dj) = &mut self.dj else { return };
        dj.requests.retain(|(other, _)| *other != id);
        self.requests_changed();
    }

    /// Move a request so it ends up at `to` in the line
    pub(super) fn move_dj_request(&mut self, id: u64, to: usize) {
        let Some(dj) = &mut self.dj else { return };
        let Some(from) = dj.requests.iter().position(|(other, _)| *other == id) else { return };
        let request = dj.requests.remove(from);
        dj.requests.insert(to.min(dj.requests.len()), request);
        self.requests_changed();
    }

    fn requests_changed(&mut self) {
        let Some(dj) = &mut self.dj else { return };
        dj.repick = dj.needs_repick().then(|| {
            let internal = self.internal.clone();
            Task::spawn(async move {
                tokio::time::sleep(REPICK_DELAY).await;
                let _ = internal.send(Internal::DjRepick);
            })
        });
        self.emit_dj();
    }

    /// Pick the next set again if its requests have changed since, going the same way
    pub(super) fn repick_dj_set(&mut self) {
        let Some(dj) = &mut self.dj else { return };
        dj.follow(&self.queue);
        if !dj.needs_repick() {
            return;
        }
        let direction = dj.picking.as_ref().map(|p| &p.direction).or(dj.next.as_ref().map(|n| &n.direction));
        let direction = direction.cloned().unwrap_or_default();
        self.pick_next_set(direction);
    }

    /// The listener took a song out of the queue
    pub(super) fn dj_song_removed(&mut self, track: Track) {
        if let Some(dj) = &mut self.dj {
            dj.turned_down.push(track);
        }
    }

    /// Remember what the listener did with the song that was playing, before moving on
    pub(super) fn dj_song_left(&mut self, finished: bool) {
        // A song that never started says nothing about the listener
        if !self.scrobbled {
            return;
        }
        let (Some(dj), Some(track)) = (&mut self.dj, self.queue.current()) else { return };
        #[allow(clippy::cast_precision_loss)]
        let duration = track.duration as f32 / 1000.0;
        let outcome = if finished || (duration > 0.0 && self.position / duration >= FINISHED_FRACTION) {
            Outcome::Finished
        } else {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let after_seconds = self.position.max(0.0) as u32;
            Outcome::Skipped { after_seconds }
        };
        dj.outcomes.insert(self.queue.keys[self.queue.index], outcome);
    }

    /// Line up a set that's been picked, in place of the next one if there is one.
    pub(super) async fn dj_set_picked(&mut self, done: PickDone) {
        let Some(dj) = &mut self.dj else { return };
        let Some(picking) = dj.picking.take_if(|picking| picking.id == done.id) else { return };
        let waiting = std::mem::take(&mut self.waiting_for_suggestions);
        dj.follow(&self.queue);

        let replaced = dj.next.as_ref().map(|next| next.keys.clone()).unwrap_or_default();
        let result = done.result.and_then(|mut picked| {
            // The queue may have moved on since. A request can repeat a song that has played.
            let kept = self.queue.keys.iter().zip(&self.queue.tracks).enumerate();
            let kept: Vec<(usize, u64)> =
                kept.filter(|(_, (key, _))| !replaced.contains(key)).map(|(i, (_, t))| (i, t.id)).collect();
            let index = self.queue.index;
            picked.tracks.retain(|track| {
                let asked_for = picked.requested.contains(&track.id);
                !kept.iter().any(|(i, id)| *id == track.id && (!asked_for || *i >= index))
            });
            if picked.tracks.is_empty() { Err("Couldn't find any songs for the next set.".to_string()) } else { Ok(picked) }
        });

        let picked = match result {
            Ok(picked) => picked,
            Err(message) => {
                eprintln!("[dj] {message}");
                dj.note = Some(message);
                self.emit_dj();
                if waiting {
                    self.stop().await;
                }
                return;
            }
        };

        let at = self.queue.positions(&replaced).first().copied().unwrap_or(self.queue.tracks().len());
        self.queue.remove_keys(&replaced);
        let keys = self.queue.insert(at, picked.tracks);
        let mut set =
            Set { keys, direction: picking.direction, directions: picked.directions, requests: picking.requests };
        if dj.set_number == 0 {
            // The opening track is part of the first set
            set.keys.splice(0..0, std::mem::take(&mut dj.current.keys));
            dj.start_set(set);
        } else {
            if set.directions.is_empty() {
                // Claude couldn't be asked, so keep offering what it said last
                set.directions.clone_from(&dj.current.directions);
            }
            dj.next = Some(set);
        }
        dj.note = picked.note.or_else(|| {
            let names = picked.unfilled.join(" or ");
            (!names.is_empty()).then(|| format!("Couldn't find anything to play by {names}."))
        });
        self.preload_triggered = false;
        self.queue_updated();
        if waiting {
            self.jump_to(self.queue.index + 1);
        }
    }

    /// Repeating the queue would go back to the start of the session rather than on to
    /// the next set
    pub(super) fn repeat_mode(&self) -> RepeatMode {
        match self.repeat {
            RepeatMode::All if self.dj.is_some() => RepeatMode::None,
            mode => mode,
        }
    }
}

/// The parts of the queue only DJ mode needs: it keeps track of its sets by key.
impl Queue {
    /// Where the entries with these keys are, in order
    fn positions(&self, keys: &[u64]) -> Vec<usize> {
        self.keys.iter().enumerate().filter(|(_, key)| keys.contains(key)).map(|(i, _)| i).collect()
    }

    fn remove_keys(&mut self, keys: &[u64]) {
        for position in self.positions(keys).into_iter().rev() {
            self.remove(position);
        }
    }

    /// Rearrange the entries at `positions` among themselves, keeping songs by the same
    /// artist apart where possible. Returns whether the order changed.
    fn shuffle_positions(&mut self, positions: &[usize]) -> bool {
        let Some(first) = positions.first() else { return false };
        let before = first.checked_sub(1).map(|i| self.tracks[i].user.id);
        let entries: Vec<(u64, Track)> = positions.iter().map(|i| (self.keys[*i], self.tracks[*i].clone())).collect();
        // A shuffle of a few songs often leaves them as they were, so try a few times
        for _ in 0..10 {
            let mut shuffled = entries.clone();
            fastrand::shuffle(&mut shuffled);
            keep_artists_apart(&mut shuffled, before, |(_, track)| track.user.id);
            if shuffled.iter().zip(&entries).any(|(a, b)| a.0 != b.0) {
                for (position, (key, track)) in positions.iter().zip(shuffled) {
                    self.keys[*position] = key;
                    self.tracks[*position] = track;
                }
                return true;
            }
        }
        false
    }
}

/// Move songs that follow another by the same artist later on, if there's another to put
/// in their place. `before` is the artist of the song before them all.
fn keep_artists_apart<T>(songs: &mut [T], before: Option<u64>, artist: impl Fn(&T) -> u64) {
    let mut previous = before;
    for i in 0..songs.len() {
        if Some(artist(&songs[i])) == previous
            && let Some(other) = (i + 1..songs.len()).find(|j| Some(artist(&songs[*j])) != previous)
        {
            songs[i..=other].rotate_right(1);
        }
        previous = Some(artist(&songs[i]));
    }
}

/// "artist – title"
fn label(track: &Track) -> String {
    format!("{} – {}", track.user.username, track.title)
}

fn album_name(artist: &str, title: &str) -> String {
    format!("“{title}” by {artist}")
}

/// Whether the app can play all of a track itself, rather than a preview or in a browser
fn is_playable(track: &Track, fairplay: bool) -> bool {
    track.best_transcoding().or_else(|| track.fairplay_transcoding().filter(|_| fairplay)).is_some_and(|t| !t.snipped)
}

/// A request being worked into a set, with the tracks that would do
struct Candidates {
    item: DjRequestItem,
    tracks: Vec<Track>,
}

impl Candidates {
    async fn find(client: &SoundCloudClient, item: DjRequestItem, plan: &Plan) -> Self {
        let found = match &item {
            DjRequestItem::Track(track) => return Self { tracks: vec![track.clone()], item },
            DjRequestItem::Artist { id, .. } => client.get_user_top_tracks(*id).await,
            DjRequestItem::Album { id, .. } => client.get_playlist_tracks(*id).await,
        };
        let mut tracks = found.unwrap_or_else(|error| {
            eprintln!("[dj] Couldn't look up {}: {error}", item.label());
            Vec::new()
        });
        tracks.retain(|track| is_playable(track, plan.fairplay));
        // Something new if there is anything, but it's still a request if there isn't
        if tracks.iter().any(|track| !plan.exclude.contains(&track.id)) {
            tracks.retain(|track| !plan.exclude.contains(&track.id));
        }
        Self { item, tracks }
    }

    fn requested(&self) -> Requested {
        let titles = || self.tracks.iter().map(|track| track.title.clone()).collect();
        match &self.item {
            DjRequestItem::Track(track) => Requested::Song(label(track)),
            DjRequestItem::Artist { name, .. } => Requested::Artist { name: name.clone(), titles: titles() },
            DjRequestItem::Album { title, artist, .. } => {
                Requested::Album { name: album_name(artist, title), titles: titles() }
            }
        }
    }

    /// The track called `title`, or else the first: the artist's most played, or the
    /// album's opener
    fn choose(&self, title: &str) -> Option<&Track> {
        matching::best_titled_track(&self.tracks, title).or(self.tracks.first())
    }
}

/// Ask Claude for a set, and find its songs on SoundCloud.
async fn pick_set(client: SoundCloudClient, mut plan: Plan) -> PickResult {
    let mut requests = Vec::new();
    for (_, item) in std::mem::take(&mut plan.requests) {
        requests.push(Candidates::find(&client, item, &plan).await);
    }
    plan.ask.requests = requests.iter().map(Candidates::requested).collect();
    let answer = claude::pick(&plan.ask).await;
    fill_set(&client, &plan, &requests, answer).await
}

/// Find the songs Claude picked. Places that can't be filled go to tracks SoundCloud
/// suggests, as does the whole set if Claude couldn't be asked.
async fn fill_set(
    client: &SoundCloudClient,
    plan: &Plan,
    requests: &[Candidates],
    answer: Result<claude::Set, ClaudeError>,
) -> PickResult {
    let (set, note) = match answer {
        Ok(set) => (set, None),
        Err(error) => {
            eprintln!("[dj] {error}");
            let note = format!("These are similar tracks from SoundCloud. {error}");
            (claude::Set::default(), Some(note))
        }
    };

    let (songs, spares) =
        tokio::join!(find_songs(client, plan, requests, set.songs), find_songs(client, plan, requests, set.spares));
    let mut spares: Vec<Track> = spares.into_iter().flatten().collect();
    let mut tracks = arrange(&songs, &spares, requests, plan);
    if tracks.len() < SET_SIZE {
        match client.get_related_tracks(plan.last.id).await {
            Ok(related) => spares.extend(related.into_iter().filter(|track| is_playable(track, plan.fairplay))),
            Err(error) => eprintln!("[dj] Couldn't get similar tracks: {error}"),
        }
        tracks = arrange(&songs, &spares, requests, plan);
    }
    if tracks.is_empty() {
        return Err(note.map_or_else(
            || "Couldn't find any songs for the next set.".to_string(),
            |_| "Couldn't reach Claude or SoundCloud for the next set.".to_string(),
        ));
    }

    let fills = |request: &Candidates| tracks.iter().find(|t| request.tracks.iter().any(|r| r.id == t.id));
    let unfilled = requests.iter().filter(|r| fills(r).is_none());
    Ok(Picked {
        requested: requests.iter().filter_map(fills).map(|t| t.id).collect(),
        unfilled: unfilled
            .map(|request| match &request.item {
                DjRequestItem::Track(track) => track.title.clone(),
                DjRequestItem::Artist { name, .. } => name.clone(),
                DjRequestItem::Album { title, artist, .. } => album_name(artist, title),
            })
            .collect(),
        tracks,
        directions: set.directions,
        note,
    })
}

/// Find each pick on SoundCloud, all at once. `None` for those that aren't there.
async fn find_songs(
    client: &SoundCloudClient,
    plan: &Plan,
    requests: &[Candidates],
    picks: Vec<Pick>,
) -> Vec<Option<Track>> {
    let mut found: Vec<Option<Track>> = vec![None; picks.len()];
    let mut searches = JoinSet::new();
    for (i, pick) in picks.into_iter().enumerate() {
        match pick.listed {
            Some(Listed::Like(like)) => found[i] = plan.likes.get(like).cloned(),
            Some(Listed::Request(request)) => {
                found[i] = requests.get(request).and_then(|r| r.choose(&pick.title)).cloned();
            }
            None => {
                // Claude may name a like without giving its code
                if let Some(like) = matching::best_track(&plan.likes, &pick.artist, &pick.title) {
                    found[i] = Some(like.clone());
                    continue;
                }
                let (client, fairplay) = (client.clone(), plan.fairplay);
                searches.spawn(async move { (i, search(&client, &pick, fairplay).await) });
            }
        }
    }
    while let Some(result) = searches.join_next().await {
        if let Ok((i, track)) = result {
            found[i] = track;
        }
    }
    found
}

/// The best match for a pick that can be played here
async fn search(client: &SoundCloudClient, pick: &Pick, fairplay: bool) -> Option<Track> {
    match client.search_tracks(&format!("{} {}", pick.artist, pick.title), None).await {
        Ok((mut tracks, _)) => {
            tracks.retain(|track| is_playable(track, fairplay));
            matching::best_track(&tracks, &pick.artist, &pick.title).cloned()
        }
        Err(error) => {
            eprintln!("[dj] Couldn't search for {} by {}: {error}", pick.title, pick.artist);
            None
        }
    }
}

/// Put the set together: Claude's songs in its order, with spares in the places of songs
/// that weren't found or have played. Every request is in it, even if Claude forgot it.
fn arrange(songs: &[Option<Track>], spares: &[Track], requests: &[Candidates], plan: &Plan) -> Vec<Track> {
    let is_request = |track: &Track| requests.iter().any(|r| r.tracks.iter().any(|t| t.id == track.id));
    let mut used: HashSet<u64> = HashSet::new();
    let mut places: Vec<Option<Track>> = songs
        .iter()
        .take(SET_SIZE)
        .map(|song| {
            let song = song.as_ref()?;
            let allowed = is_request(song) || !plan.exclude.contains(&song.id);
            (allowed && used.insert(song.id)).then(|| song.clone())
        })
        .collect();
    places.resize(SET_SIZE, None);

    // Requests Claude left out go in the gaps, or in place of one of its own songs
    for request in requests {
        if places.iter().flatten().any(|track| request.tracks.iter().any(|t| t.id == track.id)) {
            continue;
        }
        let Some(track) = request.tracks.iter().find(|t| !used.contains(&t.id)) else { continue };
        let own = |place: &Option<Track>| place.as_ref().is_none_or(|track| !is_request(track));
        let gap = places.iter().position(Option::is_none).or_else(|| places.iter().rposition(own));
        if let Some(gap) = gap {
            used.insert(track.id);
            places[gap] = Some(track.clone());
        }
    }

    let mut spares = spares.iter().filter(|track| !plan.exclude.contains(&track.id));
    for place in &mut places {
        if place.is_none() {
            *place = spares.by_ref().find(|track| used.insert(track.id)).cloned();
        }
    }
    let mut tracks: Vec<Track> = places.into_iter().flatten().collect();
    keep_artists_apart(&mut tracks, Some(plan.last.user.id), |track| track.user.id);
    tracks
}

#[cfg(test)]
mod tests;
