// SPDX-License-Identifier: MPL-2.0

//! Media controls over MPRIS, so the desktop's media keys, panel and lock screen can show
//! and drive the player.
//!
//! The D-Bus objects aren't `Send`, so the server runs on its own thread. The app sends it
//! [`Update`]s through a [`Handle`] and receives the desktop's [`Command`]s.

use mpris_server::{LoopStatus, Metadata, PlaybackStatus as MprisStatus, Player, Time, TrackId};
use soundcloud_core::api::Track;
use soundcloud_core::playback::{PlaybackStatus, RepeatMode};
use tokio::sync::mpsc;

/// The name the desktop shows for the player
const IDENTITY: &str = "SoundCloud";
/// `org.mpris.MediaPlayer2.<this>`. A second copy of the app adds its process ID.
const BUS_NAME: &str = "cosmic_soundcloud";
const TRACK_PATH: &str = "/com/github/orta/cosmic_soundcloud/track";

/// Something the desktop asked the player to do
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    PlayPause,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    /// Move this many seconds from the current position
    SeekBy(f32),
    /// Move to this many seconds into the track with this ID
    SetPosition { track_id: u64, seconds: f32 },
    SetShuffle(bool),
    SetRepeat(RepeatMode),
}

/// What the desktop should show
#[derive(Debug, Clone)]
pub enum Update {
    Track(Option<Box<Track>>),
    Status(PlaybackStatus),
    /// `seeked` says the position jumped, rather than moved on with playback
    Position { seconds: f32, seeked: bool },
    Shuffle(bool),
    Repeat(RepeatMode),
    CanGo { next: bool, previous: bool },
}

/// Sends updates to the MPRIS server. The server stops when every handle is dropped.
#[derive(Debug, Clone)]
pub struct Handle(mpsc::UnboundedSender<Update>);

impl Handle {
    pub fn send(&self, update: Update) {
        // Fails only if the server couldn't start, which it has already reported
        let _ = self.0.send(update);
    }
}

/// Start the MPRIS server on its own thread. Returns `None` if it couldn't, for example
/// without a D-Bus session.
pub async fn start(desktop_entry: &str) -> Option<(Handle, mpsc::UnboundedReceiver<Command>)> {
    let (updates, mut received_updates) = mpsc::unbounded_channel();
    let (commands, received_commands) = mpsc::unbounded_channel();
    let (ready, started) = tokio::sync::oneshot::channel();
    let desktop_entry = desktop_entry.to_string();

    let spawned = std::thread::Builder::new().name("mpris".into()).spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(e) => {
                eprintln!("[mpris] Couldn't start: {e}");
                return;
            }
        };
        let local = tokio::task::LocalSet::new();
        local.block_on(&runtime, async move {
            let player = match build_player(&desktop_entry, commands).await {
                Ok(player) => player,
                Err(e) => {
                    eprintln!("[mpris] Couldn't connect to D-Bus, so the desktop's media controls won't see the app: {e}");
                    return;
                }
            };
            tokio::task::spawn_local(player.run());
            let _ = ready.send(());

            while let Some(update) = received_updates.recv().await {
                if let Err(e) = apply(&player, update).await {
                    eprintln!("[mpris] Couldn't update the media controls: {e}");
                }
            }
        });
    });
    if let Err(e) = spawned {
        eprintln!("[mpris] Couldn't start a thread: {e}");
        return None;
    }

    // The thread drops `ready` without sending if it gives up
    started.await.ok()?;
    Some((Handle(updates), received_commands))
}

async fn build_player(
    desktop_entry: &str,
    commands: mpsc::UnboundedSender<Command>,
) -> mpris_server::zbus::Result<Player> {
    let builder = |suffix: &str| {
        Player::builder(suffix)
            .identity(IDENTITY)
            .desktop_entry(desktop_entry)
            .can_control(true)
            .build()
    };
    let player = match builder(BUS_NAME).await {
        Ok(player) => player,
        // Another copy of the app has the name
        Err(_) => builder(&format!("{BUS_NAME}.instance{}", std::process::id())).await?,
    };

    // Each callback gets its own sender. The app answers a command with an update, which
    // is what changes the properties the desktop sees.
    let send = |make: fn() -> Command| {
        let commands = commands.clone();
        move |_: &Player| {
            let _ = commands.send(make());
        }
    };
    player.connect_play_pause(send(|| Command::PlayPause));
    player.connect_play(send(|| Command::Play));
    player.connect_pause(send(|| Command::Pause));
    player.connect_stop(send(|| Command::Stop));
    player.connect_next(send(|| Command::Next));
    player.connect_previous(send(|| Command::Previous));

    let sender = commands.clone();
    player.connect_seek(move |_, offset| {
        let _ = sender.send(Command::SeekBy(seconds(offset)));
    });
    let sender = commands.clone();
    player.connect_set_position(move |_, track_id, position| {
        if let Some(track_id) = parse_track_id(track_id) {
            let _ = sender.send(Command::SetPosition { track_id, seconds: seconds(position) });
        }
    });
    let sender = commands.clone();
    player.connect_set_shuffle(move |_, on| {
        let _ = sender.send(Command::SetShuffle(on));
    });
    player.connect_set_loop_status(move |_, status| {
        let _ = commands.send(Command::SetRepeat(match status {
            LoopStatus::None => RepeatMode::None,
            LoopStatus::Playlist => RepeatMode::All,
            LoopStatus::Track => RepeatMode::One,
        }));
    });

    Ok(player)
}

async fn apply(player: &Player, update: Update) -> mpris_server::zbus::Result<()> {
    match update {
        Update::Track(track) => {
            let has_track = track.is_some();
            player.set_metadata(track.as_deref().map(metadata).unwrap_or_default()).await?;
            player.set_can_play(has_track).await?;
            player.set_can_pause(has_track).await?;
            player.set_can_seek(has_track).await?;
            player.set_position(Time::ZERO);
        }
        Update::Status(status) => {
            player
                .set_playback_status(match status {
                    PlaybackStatus::Playing | PlaybackStatus::Buffering => MprisStatus::Playing,
                    PlaybackStatus::Paused => MprisStatus::Paused,
                    PlaybackStatus::Stopped => MprisStatus::Stopped,
                })
                .await?;
        }
        Update::Position { seconds, seeked } => {
            let position = time(seconds);
            player.set_position(position);
            if seeked {
                player.seeked(position).await?;
            }
        }
        Update::Shuffle(on) => player.set_shuffle(on).await?,
        Update::Repeat(mode) => {
            player
                .set_loop_status(match mode {
                    RepeatMode::None => LoopStatus::None,
                    RepeatMode::All => LoopStatus::Playlist,
                    RepeatMode::One => LoopStatus::Track,
                })
                .await?;
        }
        Update::CanGo { next, previous } => {
            player.set_can_go_next(next).await?;
            player.set_can_go_previous(previous).await?;
        }
    }
    Ok(())
}

fn metadata(track: &Track) -> Metadata {
    let mut metadata = Metadata::builder()
        .title(track.title.clone())
        .artist([track.user.username.clone()])
        .length(Time::from_millis(i64::try_from(track.duration).unwrap_or(i64::MAX)))
        .build();
    metadata.set_trackid(track_id(track.id));
    // SoundCloud's "large" artwork is 100px; the same image comes in 500px
    metadata.set_art_url(track.artwork_url.as_ref().map(|url| url.replace("-large.", "-t500x500.")));
    metadata.set_url(track.permalink_url.clone());
    metadata
}

fn track_id(id: u64) -> Option<TrackId> {
    TrackId::try_from(format!("{TRACK_PATH}/{id}").as_str()).ok()
}

/// The track number in an object path that [`track_id()`] made
fn parse_track_id(track_id: &TrackId) -> Option<u64> {
    track_id.as_str().strip_prefix(TRACK_PATH)?.strip_prefix('/')?.parse().ok()
}

#[allow(clippy::cast_possible_truncation)]
fn time(seconds: f32) -> Time {
    Time::from_micros((f64::from(seconds) * 1_000_000.0) as i64)
}

#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn seconds(time: Time) -> f32 {
    (time.as_micros() as f64 / 1_000_000.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_ids_round_trip() {
        let id = track_id(1_234_567).expect("a valid object path");
        assert_eq!(parse_track_id(&id), Some(1_234_567));
        assert_eq!(parse_track_id(&TrackId::NO_TRACK), None);
    }

    #[test]
    fn converts_times() {
        assert_eq!(time(1.5), Time::from_millis(1500));
        assert!((seconds(Time::from_millis(-2500)) + 2.5).abs() < f32::EPSILON);
    }
}
