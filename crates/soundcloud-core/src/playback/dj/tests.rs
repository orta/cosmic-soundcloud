// SPDX-License-Identifier: MPL-2.0

use super::super::{AudioBackend, PlaybackController};
use super::*;
use crate::audio::{AudioCommand, AudioEvent};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

const WAIT: Duration = Duration::from_secs(5);

/// A three-minute track with an unencrypted stream, by the artist with the same ID
fn track(id: u64) -> Track {
    track_by(id, id)
}

fn track_by(id: u64, artist: u64) -> Track {
    serde_json::from_value(json!({
        "id": id,
        "title": format!("Song {id}"),
        "user": { "id": artist, "username": format!("Artist {artist}") },
        "duration": 180_000,
        "media": { "transcodings": [{
            "url": "http://127.0.0.1:1/", "format": { "protocol": "hls", "mime_type": "audio/mp4" },
        }] },
    }))
    .unwrap()
}

fn tracks(ids: impl IntoIterator<Item = u64>) -> Vec<Track> {
    ids.into_iter().map(track).collect()
}

fn ids(tracks: &[Track]) -> Vec<u64> {
    tracks.iter().map(|t| t.id).collect()
}

fn picked(ids: impl IntoIterator<Item = u64>) -> Picked {
    Picked { tracks: tracks(ids), directions: vec!["Heavier".into(), "Slower".into()], ..Picked::default() }
}

/// A set the controller is waiting for
struct Pending {
    plan: Plan,
    reply: oneshot::Sender<PickResult>,
}

/// A controller with no audio engine, whose sets the test picks.
struct Harness {
    controller: PlaybackController,
    events: mpsc::UnboundedReceiver<PlayerEvent>,
    picks: mpsc::UnboundedReceiver<Pending>,
    audio: mpsc::Sender<AudioEvent>,
    _audio_commands: mpsc::Receiver<AudioCommand>,
    /// As of the latest events
    queue: Vec<u64>,
    index: Option<usize>,
    dj: Option<DjState>,
}

impl Harness {
    fn new() -> Self {
        let (commands, audio_commands) = mpsc::channel(256);
        let (audio, audio_events) = mpsc::channel(32);
        let backend = AudioBackend { commands, events: audio_events, fairplay: false, preload: false };
        let (pending, picks) = mpsc::unbounded_channel();
        let picker: Picker = Arc::new(move |_, plan| {
            let (reply, answer) = oneshot::channel();
            let _ = pending.send(Pending { plan, reply });
            Box::pin(async move { answer.await.unwrap_or_else(|_| Err("no answer".into())) })
        });
        let (sender, events) = mpsc::unbounded_channel();
        let controller =
            PlaybackController::spawn_with_picker(&tokio::runtime::Handle::current(), backend, picker, move |event| {
                let _ = sender.send(event);
            });
        controller.set_client(Some(SoundCloudClient::new("test-token")));
        Self { controller, events, picks, audio, _audio_commands: audio_commands, queue: vec![], index: None, dj: None }
    }

    /// With the opening track 1 and the first set, 11 to 15, lined up
    async fn with_first_set() -> Self {
        let mut h = Self::new();
        h.controller.start_dj(DjStart::Track(track(1)), tracks(100..110));
        h.pending().await.reply.send(Ok(picked(11..16))).unwrap();
        h.until(|h| h.queue.len() == 6 && h.state().set_number == 1).await;
        h
    }

    async fn pending(&mut self) -> Pending {
        tokio::time::timeout(WAIT, self.picks.recv()).await.expect("no set was asked for").unwrap()
    }

    /// Nothing is asked for, even after the time it would take to pick again
    async fn assert_no_pick(&mut self) {
        tokio::time::sleep(REPICK_DELAY * 4).await;
        assert!(self.picks.try_recv().is_err(), "a set was asked for");
    }

    /// Apply events until `done`
    async fn until(&mut self, done: impl Fn(&Self) -> bool) {
        while !done(self) {
            let event = tokio::time::timeout(WAIT, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("stuck at {:?} {:?} {:?}", self.queue, self.index, self.dj))
                .expect("the controller stopped");
            match event {
                PlayerEvent::QueueChanged { tracks, index } | PlayerEvent::QueueUpdated { tracks, index } => {
                    self.queue = ids(&tracks);
                    self.index = index;
                }
                PlayerEvent::IndexChanged(index) => self.index = Some(index),
                PlayerEvent::DjChanged(state) => self.dj = state,
                _ => {}
            }
        }
    }

    fn state(&self) -> &DjState {
        self.dj.as_ref().expect("DJ mode is off")
    }

    async fn play_index(&mut self, index: usize) {
        self.controller.play_index(index);
        self.until(|h| h.index == Some(index)).await;
    }
}

#[tokio::test]
async fn the_first_set_joins_the_opening_track() {
    let mut h = Harness::new();
    h.controller.start_dj(DjStart::Track(track(1)), tracks([1, 100, 101]));
    let pick = h.pending().await;
    assert_eq!(pick.plan.ask.opening, Opening::Song("Artist 1 – Song 1".into()));
    assert_eq!(pick.plan.ask.lined_up, vec!["Artist 1 – Song 1"]);
    // The opening track has played, so it isn't a like to offer
    let mut offered = ids(&pick.plan.likes);
    offered.sort_unstable();
    assert_eq!(offered, vec![100, 101]);

    h.until(|h| h.dj.as_ref().is_some_and(|dj| dj.picking)).await;
    assert_eq!((h.queue.clone(), h.state().set_number), (vec![1], 0));

    pick.reply.send(Ok(picked(11..16))).unwrap();
    h.until(|h| h.state().set_number == 1).await;
    assert_eq!(h.queue, vec![1, 11, 12, 13, 14, 15]);
    let state = h.state();
    assert_eq!((state.set_start, state.next_start, state.picking), (0, None, false));
    assert_eq!(state.directions, vec!["Heavier", "Slower"]);
    assert_eq!(state.next_direction, None);
}

#[tokio::test]
async fn opens_with_a_like_when_started_from_likes() {
    let mut h = Harness::new();
    let mut drm_only = track(50);
    drm_only.media.as_mut().unwrap().transcodings[0].format.protocol = "ctr-encrypted-hls".into();
    h.controller.start_dj(DjStart::Likes, vec![drm_only, track(100)]);
    let pick = h.pending().await;
    assert_eq!((pick.plan.last.id, pick.plan.ask.opening), (100, Opening::Likes));
    // This backend can't play it, so it's never offered
    assert!(pick.plan.likes.is_empty());
}

#[tokio::test]
async fn picks_the_next_set_as_the_last_songs_start() {
    let mut h = Harness::with_first_set().await;
    h.play_index(3).await;
    h.assert_no_pick().await;

    h.play_index(4).await;
    let pick = h.pending().await;
    assert_eq!(pick.plan.ask.direction, Direction::KeepGoing);
    assert_eq!(pick.plan.ask.lined_up, vec!["Artist 14 – Song 14", "Artist 15 – Song 15"]);
    assert_eq!(pick.plan.last.id, 15);
    // 14 has been added since
    h.controller.add_to_queue(tracks([21]));
    pick.reply.send(Ok(picked([21, 22, 14, 23]))).unwrap();
    h.until(|h| h.state().next_start.is_some()).await;
    assert_eq!(h.queue, vec![1, 11, 12, 13, 14, 15, 21, 22, 23]);
    assert_eq!((h.state().set_number, h.state().next_start), (1, Some(7)));

    // The next set becomes the current one as it starts
    h.play_index(7).await;
    h.until(|h| h.state().set_number == 2).await;
    assert_eq!((h.state().set_start, h.state().next_start), (7, None));
}

#[tokio::test]
async fn a_direction_replaces_the_next_set_until_it_starts() {
    let mut h = Harness::with_first_set().await;
    h.controller.direct_dj(Direction::Toward("Heavier".into()));
    let heavier = h.pending().await;
    h.until(|h| h.state().picking).await;
    assert_eq!(h.state().next_direction, Some(Direction::Toward("Heavier".into())));

    // Changing your mind before it's picked stops the first pick
    h.controller.direct_dj(Direction::Toward("Slower".into()));
    let slower = h.pending().await;
    let mut abandoned = heavier.reply;
    tokio::time::timeout(WAIT, abandoned.closed()).await.expect("the first pick carried on");

    slower.reply.send(Ok(picked(21..26))).unwrap();
    h.until(|h| h.state().next_start == Some(6)).await;
    // The buttons are still the ways on from the set playing
    assert_eq!(h.state().directions, vec!["Heavier", "Slower"]);

    // And after it's picked, those songs are turned down
    h.controller.direct_dj(Direction::SurpriseMe);
    let surprise = h.pending().await;
    assert_eq!(surprise.plan.ask.turned_down.len(), 5);
    assert_eq!(surprise.plan.last.id, 15);
    assert!((21..26).all(|id| surprise.plan.exclude.contains(&id)));
    // They stay lined up while the new set is being picked
    h.until(|h| h.state().picking).await;
    assert_eq!(h.queue.len(), 11);
    surprise.reply.send(Ok(picked(31..36))).unwrap();
    h.until(|h| h.queue.len() == 11 && h.queue[6] == 31).await;
    assert_eq!(h.queue, vec![1, 11, 12, 13, 14, 15, 31, 32, 33, 34, 35]);
}

#[tokio::test]
async fn a_set_that_started_is_followed_rather_than_replaced() {
    let mut h = Harness::with_first_set().await;
    h.controller.direct_dj(Direction::KeepGoing);
    h.pending().await.reply.send(Ok(picked(21..26))).unwrap();
    h.until(|h| h.queue.len() == 11).await;

    h.controller.direct_dj(Direction::SurpriseMe);
    let late = h.pending().await;
    h.play_index(6).await;
    h.until(|h| h.state().set_number == 2).await;
    late.reply.send(Ok(picked(31..36))).unwrap();
    h.until(|h| h.state().next_start == Some(11)).await;
    assert_eq!(h.queue[6..], [21, 22, 23, 24, 25, 31, 32, 33, 34, 35]);
}

#[tokio::test]
async fn claude_hears_how_songs_went_down() {
    let mut h = Harness::with_first_set().await;
    h.audio.send(AudioEvent::Playing).await.unwrap();
    h.audio.send(AudioEvent::Finished).await.unwrap();
    h.until(|h| h.index == Some(1)).await;
    h.audio.send(AudioEvent::Playing).await.unwrap();
    h.audio.send(AudioEvent::Position(20.5)).await.unwrap();
    // Wait for the position to arrive before skipping
    loop {
        if let PlayerEvent::Position(seconds) = h.events.recv().await.unwrap()
            && seconds > 20.0
        {
            break;
        }
    }
    h.controller.next();
    h.until(|h| h.index == Some(2)).await;
    // This one never played, so it says nothing about the listener
    h.play_index(3).await;
    h.controller.remove_from_queue(5);
    h.until(|h| h.queue.len() == 5).await;

    let plan = h.pending().await.plan;
    assert_eq!(
        plan.ask.played,
        vec![
            Played { song: "Artist 1 – Song 1".into(), outcome: Outcome::Finished },
            Played { song: "Artist 11 – Song 11".into(), outcome: Outcome::Skipped { after_seconds: 20 } },
        ]
    );
    // Taking a song out is turning it down
    assert_eq!(plan.ask.turned_down, vec!["Artist 15 – Song 15"]);
    assert!([1, 11, 12, 13, 14, 15].iter().all(|id| plan.exclude.contains(id)));
}

#[tokio::test]
async fn requests_are_worked_into_upcoming_sets() {
    let mut h = Harness::with_first_set().await;
    // Nothing has been picked yet, so they just wait in line
    h.controller.request_dj(DjRequestItem::Track(track(61)));
    h.controller.request_dj(DjRequestItem::Artist { id: 7, name: "Turnstile".into() });
    h.controller.request_dj(DjRequestItem::Track(track(62)));
    h.controller.request_dj(DjRequestItem::Track(track(61)));
    h.until(|h| h.state().requests.len() == 3).await;
    assert_eq!(h.state().requests.iter().map(|r| r.in_next_set).collect::<Vec<_>>(), vec![true, true, false]);
    h.assert_no_pick().await;

    h.controller.direct_dj(Direction::KeepGoing);
    let pick = h.pending().await;
    assert_eq!(pick.plan.requests.iter().map(|(_, item)| item.key()).collect::<Vec<_>>(), vec![(0, 61), (1, 7)]);
    assert_eq!(pick.plan.ask.waiting, vec!["Artist 62 – Song 62"]);
    pick.reply.send(Ok(picked([21, 61, 22, 71, 23]))).unwrap();
    h.until(|h| h.state().next_start == Some(6)).await;
    assert_eq!(h.state().requests.len(), 3);

    // Once the set starts, they're done and the next is due
    h.play_index(6).await;
    h.until(|h| h.state().set_number == 2).await;
    let requests = &h.state().requests;
    assert_eq!((requests.len(), requests[0].item.key(), requests[0].in_next_set), (1, (0, 62), true));
    h.controller.direct_dj(Direction::KeepGoing);
    let plan = h.pending().await.plan;
    assert_eq!(plan.ask.recent_requests, vec!["Artist 61 – Song 61", "something by Turnstile"]);
}

#[tokio::test]
async fn changing_whats_due_picks_the_next_set_again_once() {
    let mut h = Harness::with_first_set().await;
    h.controller.direct_dj(Direction::SurpriseMe);
    h.pending().await.reply.send(Ok(picked(21..26))).unwrap();
    h.until(|h| h.state().next_start.is_some()).await;

    h.controller.request_dj(DjRequestItem::Track(track(61)));
    h.controller.request_dj(DjRequestItem::Track(track(62)));
    let pick = h.pending().await;
    assert_eq!(pick.plan.requests.len(), 2);
    // Going the same way, and it isn't the listener turning the songs down
    assert_eq!(pick.plan.ask.direction, Direction::SurpriseMe);
    assert!(pick.plan.ask.turned_down.is_empty());
    pick.reply.send(Ok(picked([61, 31, 62, 32, 33]))).unwrap();
    h.until(|h| h.queue.contains(&61)).await;
    assert_eq!(h.queue[6..], [61, 31, 62, 32, 33]);

    // One for a later set leaves it as it is, until it's moved up the line
    h.controller.request_dj(DjRequestItem::Track(track(63)));
    h.until(|h| h.state().requests.len() == 3).await;
    h.assert_no_pick().await;
    let id = h.state().requests[2].id;
    h.controller.move_dj_request(id, 0);
    let pick = h.pending().await;
    assert_eq!(pick.plan.requests.iter().map(|(_, item)| item.key().1).collect::<Vec<_>>(), vec![63, 61]);

    // Putting it back while that's being picked goes back to the first two
    h.controller.cancel_dj_request(id);
    assert_eq!(h.pending().await.plan.requests.len(), 2);
}

#[tokio::test]
async fn a_request_already_in_the_set_is_not_played_twice() {
    let mut h = Harness::with_first_set().await;
    h.controller.request_dj(DjRequestItem::Track(track(13)));
    h.until(|h| h.state().note.is_some()).await;
    assert_eq!(h.state().note.as_deref(), Some("“Song 13” is already in this set."));
    assert!(h.state().requests.is_empty());

    // One that has played can be asked for again
    h.play_index(2).await;
    h.controller.request_dj(DjRequestItem::Track(track(11)));
    h.until(|h| h.state().requests.len() == 1).await;
    h.controller.direct_dj(Direction::KeepGoing);
    let pick = h.pending().await;
    pick.reply.send(Ok(Picked { requested: HashSet::from([11]), ..picked([11, 12, 21]) })).unwrap();
    h.until(|h| h.state().next_start.is_some()).await;
    assert_eq!(h.queue[6..], [11, 21]);
}

#[tokio::test]
async fn waits_for_the_next_set_when_the_queue_runs_out() {
    let mut h = Harness::with_first_set().await;
    h.play_index(5).await;
    let pick = h.pending().await;
    h.audio.send(AudioEvent::Finished).await.unwrap();
    pick.reply.send(Ok(picked(21..26))).unwrap();
    h.until(|h| h.index == Some(6)).await;
    h.until(|h| h.state().set_number == 2).await;
}

#[tokio::test]
async fn says_why_there_is_no_next_set_and_can_try_again() {
    let mut h = Harness::with_first_set().await;
    h.controller.direct_dj(Direction::KeepGoing);
    h.pending().await.reply.send(Err("Couldn't reach anyone".into())).unwrap();
    h.until(|h| h.state().note.is_some()).await;
    assert!(!h.state().picking);
    h.assert_no_pick().await;

    h.controller.direct_dj(Direction::KeepGoing);
    h.pending().await.reply.send(Ok(picked(21..26))).unwrap();
    h.until(|h| h.state().next_start.is_some()).await;
    assert_eq!(h.state().note, None);
}

#[tokio::test]
async fn choosing_a_direction_starts_the_music_again() {
    let mut h = Harness::with_first_set().await;
    h.play_index(5).await;
    let pick = h.pending().await;
    h.audio.send(AudioEvent::Finished).await.unwrap();
    pick.reply.send(Err("Couldn't reach anyone".into())).unwrap();
    h.until(|h| h.state().note.is_some()).await;

    h.controller.direct_dj(Direction::KeepGoing);
    h.pending().await.reply.send(Ok(picked(21..26))).unwrap();
    h.until(|h| h.index == Some(6)).await;
}

#[tokio::test]
async fn shuffling_stays_within_each_set() {
    let mut h = Harness::with_first_set().await;
    h.controller.direct_dj(Direction::KeepGoing);
    h.pending().await.reply.send(Ok(picked(21..26))).unwrap();
    h.until(|h| h.queue.len() == 11).await;
    h.play_index(2).await;

    let before = h.queue.clone();
    h.controller.shuffle_dj_sets();
    h.until(|h| h.queue != before).await;
    // What has played, and what's playing, stay put
    assert_eq!(h.queue[..3], [1, 11, 12]);
    let sorted = |ids: &[u64]| {
        let mut ids = ids.to_vec();
        ids.sort_unstable();
        ids
    };
    assert_eq!(sorted(&h.queue[3..6]), vec![13, 14, 15]);
    assert_eq!(sorted(&h.queue[6..]), vec![21, 22, 23, 24, 25]);
    assert_eq!(h.state().next_start, Some(6));
}

#[tokio::test]
async fn shuffle_and_repeat_leave_the_sets_alone() {
    let mut h = Harness::with_first_set().await;
    h.controller.set_shuffle(true);
    h.controller.set_repeat_mode(RepeatMode::All);
    h.play_index(5).await;
    let pick = h.pending().await;
    // Not back to the start
    h.controller.next();
    pick.reply.send(Ok(picked([21]))).unwrap();
    h.until(|h| h.index == Some(6)).await;
    assert_eq!(h.queue, vec![1, 11, 12, 13, 14, 15, 21]);
}

#[tokio::test]
async fn stopping_leaves_the_queue_and_playing_something_else_ends_it() {
    let mut h = Harness::with_first_set().await;
    h.controller.direct_dj(Direction::KeepGoing);
    let mut pick = h.pending().await;
    h.controller.stop_dj();
    h.until(|h| h.dj.is_none()).await;
    tokio::time::timeout(WAIT, pick.reply.closed()).await.expect("the pick carried on");
    assert_eq!(h.queue, vec![1, 11, 12, 13, 14, 15]);

    h.controller.start_dj(DjStart::Track(track(1)), vec![]);
    h.until(|h| h.dj.is_some()).await;
    h.controller.play_queue(tracks([5, 6]), 0);
    h.until(|h| h.dj.is_none() && h.queue == [5, 6]).await;
}

fn plan(exclude: impl IntoIterator<Item = u64>) -> Plan {
    Plan {
        ask: claude::Request {
            opening: Opening::Likes,
            direction: Direction::KeepGoing,
            played: vec![],
            lined_up: vec![],
            likes: vec![],
            requests: vec![],
            waiting: vec![],
            recent_requests: vec![],
            turned_down: vec![],
        },
        requests: vec![],
        likes: tracks(100..103),
        exclude: exclude.into_iter().collect(),
        last: track(99),
        fairplay: false,
    }
}

fn found(ids: [u64; 5]) -> Vec<Option<Track>> {
    ids.into_iter().map(|id| (id != 0).then(|| track(id))).collect()
}

#[test]
fn spares_take_the_places_of_songs_that_cannot_play() {
    // The third wasn't found, the fourth has played and the fifth is a repeat
    let set = arrange(&found([1, 2, 0, 4, 1]), &tracks([4, 2, 6, 7, 8]), &[], &plan([4]));
    assert_eq!(ids(&set), vec![1, 2, 6, 7, 8]);
    let short = arrange(&found([1, 0, 0, 0, 5]), &[], &[], &plan([]));
    assert_eq!(ids(&short), vec![1, 5]);
}

#[test]
fn every_request_is_in_the_set() {
    let song = |id| Candidates { item: DjRequestItem::Track(track(id)), tracks: vec![track(id)] };
    let artist = |ids: [u64; 2]| Candidates {
        item: DjRequestItem::Artist { id: 7, name: "Turnstile".into() },
        tracks: tracks(ids),
    };
    // Where Claude put it, even if it has played before
    assert_eq!(ids(&arrange(&found([1, 60, 3, 4, 5]), &[], &[song(60)], &plan([60]))), vec![1, 60, 3, 4, 5]);
    // In a gap, ahead of any spare
    assert_eq!(ids(&arrange(&found([1, 2, 0, 4, 5]), &tracks([9]), &[song(60)], &plan([]))), vec![1, 2, 60, 4, 5]);
    // Or in place of Claude's own songs
    assert_eq!(
        ids(&arrange(&found([1, 2, 3, 4, 70]), &[], &[song(60), artist([71, 70])], &plan([]))),
        vec![1, 2, 3, 60, 70]
    );
    assert_eq!(
        ids(&arrange(&found([0; 5]), &tracks(1..6), &[song(60), artist([71, 70])], &plan([]))),
        vec![60, 71, 1, 2, 3]
    );
}

#[test]
fn songs_by_one_artist_are_kept_apart() {
    let apart = |artists: &[u64], before| {
        let mut songs = artists.to_vec();
        keep_artists_apart(&mut songs, before, |artist| *artist);
        songs
    };
    assert_eq!(apart(&[1, 1, 2, 3], None), vec![1, 2, 1, 3]);
    assert_eq!(apart(&[1, 2, 3], Some(1)), vec![2, 1, 3]);
    assert_eq!(apart(&[1, 1], Some(1)), vec![1, 1]);
}

#[tokio::test]
async fn finds_listed_songs_without_searching() {
    let results = json!({
        "collection": [
            // A better match, but this player can't play it
            { "id": 8, "title": "Holy Roller", "user": { "username": "Spiritbox" }, "playback_count": 900 },
            { "id": 9, "title": "Holy Roller", "user": { "username": "Spiritbox" }, "playback_count": 10,
              "media": { "transcodings": [{ "url": "u", "format": { "protocol": "hls", "mime_type": "audio/mp4" } }] } },
        ],
        "next_href": null,
    });
    // One answer, so a second search would fail
    let (base_url, _) = crate::api::test_server::serve(vec![(200, results.to_string())]).await;
    let client = SoundCloudClient::new("test-token").with_api_base(base_url);
    let request = Candidates {
        item: DjRequestItem::Album { id: 3, title: "GLOW ON".into(), artist: "Turnstile".into() },
        tracks: tracks([71, 72]),
    };
    let pick = |artist: &str, title: &str, listed| Pick { artist: artist.into(), title: title.into(), listed };
    let picks = vec![
        pick("", "", Some(Listed::Like(1))),
        pick("Turnstile", "Song 72", Some(Listed::Request(0))),
        pick("Turnstile", "Not On It", Some(Listed::Request(0))),
        pick("Artist 102", "Song 102", None),
        pick("Spiritbox", "Holy Roller", None),
    ];
    let found = find_songs(&client, &plan([]), &[request], picks).await;
    assert_eq!(found.iter().map(|t| t.as_ref().map(|t| t.id)).collect::<Vec<_>>(), [101, 72, 71, 102, 9].map(Some));
}

#[tokio::test]
async fn similar_tracks_fill_the_set_when_claude_cannot_be_asked() {
    let mut collection = serde_json::to_value(tracks([4, 21, 22, 23, 24, 25])).unwrap();
    // Not one this player can play
    collection[1]["media"] = json!(null);
    let related = json!({ "collection": collection, "next_href": null });
    let (base_url, lines) = crate::api::test_server::serve_requests(vec![(200, related.to_string())]).await;
    let client = SoundCloudClient::new("test-token").with_api_base(base_url);
    let request = Candidates { item: DjRequestItem::Track(track(60)), tracks: vec![track(60)] };

    let picked = fill_set(&client, &plan([4]), &[request], Err(ClaudeError::TimedOut)).await.unwrap();
    assert!(lines.lock().unwrap()[0].starts_with("GET /tracks/99/related?"), "{lines:?}");
    // The request still plays
    assert_eq!(ids(&picked.tracks), vec![60, 22, 23, 24, 25]);
    assert_eq!(picked.requested, HashSet::from([60]));
    assert_eq!(
        picked.note.as_deref(),
        Some("These are similar tracks from SoundCloud. Claude took too long to answer.")
    );
}

#[tokio::test]
async fn a_request_nothing_was_found_for_is_reported() {
    let (base_url, _) = crate::api::test_server::serve(vec![]).await;
    let client = SoundCloudClient::new("test-token").with_api_base(base_url);
    let like = |index| Pick { artist: String::new(), title: String::new(), listed: Some(Listed::Like(index)) };
    let set = claude::Set { songs: vec![like(0), like(1)], ..claude::Set::default() };
    let nobody = Candidates { item: DjRequestItem::Artist { id: 7, name: "Nobody".into() }, tracks: vec![] };

    // SoundCloud can't be reached, so there's nothing to fill the gaps with either
    let picked = fill_set(&client, &plan([]), &[nobody], Ok(set)).await.unwrap();
    assert_eq!((ids(&picked.tracks), picked.unfilled), (vec![100, 101], vec!["Nobody".to_string()]));

    assert!(fill_set(&client, &plan([]), &[], Err(ClaudeError::NotInstalled)).await.is_err());
}
