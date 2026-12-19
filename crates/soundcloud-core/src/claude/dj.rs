// SPDX-License-Identifier: MPL-2.0

//! Claude as a DJ: the next five songs, and where the set could go after them.
//!
//! [`crate::playback`] runs the session and knows what's playing, skipped and requested.
//! This is the question it asks Claude for each set. Songs the listener likes, and songs
//! they've requested, go into the prompt with codes ("L3", "R1") that the answer refers
//! back to, so those are the exact tracks. The rest are names to find on SoundCloud.

use super::{ClaudeError, ask, non_blank};
use serde::Deserialize;
use std::fmt::Write as _;
use std::time::Duration;

/// How many songs are in a set
pub const SET_SIZE: usize = 5;
/// Songs to fall back on, for those that aren't on SoundCloud
const SPARES: usize = 3;
/// How many songs of a set the listener already likes. Requests take these places first.
const FAMILIAR: usize = 2;
/// Ways on from the set, for the listener to choose between
const DIRECTIONS: usize = 3;
/// At most this many songs that were played, or turned down, go into the prompt
const MAX_HISTORY: usize = 40;
/// Longer labels than this don't fit on a button
const MAX_LABEL_CHARS: usize = 28;

/// Less than for other questions: music is playing, and there's a fallback
const TIMEOUT: Duration = Duration::from_secs(75);

const SYSTEM_PROMPT: &str = "\
You are the DJ in a SoundCloud app. You pick the songs, five at a time, and the listener \
steers with buttons and requests. They never see anything you write except the songs and \
the button labels. The app searches SoundCloud for each song by artist and title, so:
- Pick only real, released songs. Never invent an artist or song.
- Give the artist's name as it is credited, and the song's title exactly, without \
featured artists or other annotations.
songs: the next five, in the order to play them.
- The first follows on from the last song lined up, and each leads into the next. Think \
about energy, tempo and mood, as a DJ would.
- Use each artist only once in a set, and not the artist of the last song lined up, unless \
a request needs it.
- Go the way the listener asks. Songs they skipped early are a sign to pick less like \
them, and songs they heard to the end are a good sign.
- Never pick a song that has played, is lined up or was turned down.
- Some songs are listed with a code, such as L3 or R1. To pick one, give its code in \
listed. Leave listed out for every other song.
- Include every request for this set, with its code, wherever in the set it fits best. \
Choose the songs around it to lead into it and out of it. When a request is for an artist \
or an album, pick the song of theirs that fits the set best, from those given.
- Don't play requests that are waiting for a later set, but you can start to drift their \
way.
spares: three more songs that fit this set, for when one isn't on SoundCloud. None of \
them from the lists.
directions: three places the set after this one could go, as button labels of one to \
three words, such as \"Heavier\", \"More melodic\" or \"Early 2000s\". Make them suit this \
set, and differ from each other. The app already has buttons for \"Keep going\" and \
\"Surprise me\".";

/// Where the listener wants the next set to go
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Direction {
    #[default]
    KeepGoing,
    SurpriseMe,
    /// One of the directions Claude offered, e.g. "More melodic"
    Toward(String),
}

/// What the listener started the DJ from. Songs are written "artist – title" throughout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opening {
    Song(String),
    Likes,
}

/// What the listener did with a song that played
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Heard to the end, or nearly
    Finished,
    Skipped { after_seconds: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Played {
    pub song: String,
    pub outcome: Outcome,
}

/// A request to play in this set
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Requested {
    Song(String),
    /// Any song by an artist, best picked from `titles`
    Artist { name: String, titles: Vec<String> },
    /// Any song on an album
    Album { name: String, titles: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub opening: Opening,
    pub direction: Direction,
    /// What has played, oldest first
    pub played: Vec<Played>,
    /// The song playing, then those after it: the new set follows the last
    pub lined_up: Vec<String>,
    /// Songs the listener likes that could be in the set, in the order of [`Listed::Like`]
    pub likes: Vec<String>,
    /// In the order of [`Listed::Request`]
    pub requests: Vec<Requested>,
    /// Requests for a later set
    pub waiting: Vec<String>,
    /// Requests that played in the latest set
    pub recent_requests: Vec<String>,
    /// Songs Claude picked that the listener turned down, oldest first
    pub turned_down: Vec<String>,
}

/// A song from one of the prompt's lists
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listed {
    /// Index into [`Request::likes`]
    Like(usize),
    /// Index into [`Request::requests`]
    Request(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub artist: String,
    pub title: String,
    pub listed: Option<Listed>,
}

/// The songs to play next
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Set {
    /// At most [`SET_SIZE`], in the order to play them
    pub songs: Vec<Pick>,
    /// For the songs that can't be found
    pub spares: Vec<Pick>,
    /// Labels for where to go after this set
    pub directions: Vec<String>,
}

/// Ask Claude for the next set.
///
/// Dropping the future kills the `claude` process.
pub async fn pick(request: &Request) -> Result<Set, ClaudeError> {
    let (schema, prompt) = (schema(request), prompt(request));
    let answer: Answer = tokio::time::timeout(TIMEOUT, ask(SYSTEM_PROMPT, &schema, &prompt))
        .await
        .map_err(|_| ClaudeError::TimedOut)??;
    Ok(resolve(answer, request))
}

/// How many of the set's songs should come from the listener's likes
fn familiar(request: &Request) -> usize {
    FAMILIAR.saturating_sub(request.requests.len()).min(request.likes.len())
}

/// The message sent to Claude
fn prompt(request: &Request) -> String {
    let mut prompt = match &request.opening {
        Opening::Song(song) => format!("I started the DJ from this song: {song}"),
        Opening::Likes => "I started the DJ from the songs I like.".to_string(),
    };

    let history = &request.played[request.played.len().saturating_sub(MAX_HISTORY)..];
    push_list(
        &mut prompt,
        "Played so far, oldest first:",
        history.iter().map(|played| match played.outcome {
            Outcome::Finished => format!("{} (heard to the end)", played.song),
            Outcome::Skipped { after_seconds } => {
                format!("{} (skipped after {}:{:02})", played.song, after_seconds / 60, after_seconds % 60)
            }
        }),
    );
    push_list(&mut prompt, "Playing now, then lined up after it:", request.lined_up.iter().cloned());
    let turned_down = &request.turned_down[request.turned_down.len().saturating_sub(MAX_HISTORY)..];
    push_list(&mut prompt, "Songs you picked that I turned down:", turned_down.iter().cloned());

    push_list(
        &mut prompt,
        "Requests for this set:",
        request.requests.iter().enumerate().map(|(i, requested)| {
            let number = i + 1;
            match requested {
                Requested::Song(song) => format!("R{number}: {song}"),
                Requested::Artist { name, titles } => {
                    format!("R{number}: something by {name}{}", choices("Their songs", titles))
                }
                Requested::Album { name, titles } => {
                    format!("R{number}: something from the album {name}{}", choices("Its songs", titles))
                }
            }
        }),
    );
    push_list(&mut prompt, "Requests waiting for a later set:", request.waiting.iter().cloned());
    push_list(
        &mut prompt,
        "Requests of mine in the latest set, so keep a little of their feel:",
        request.recent_requests.iter().cloned(),
    );
    push_list(
        &mut prompt,
        "Songs I like:",
        request.likes.iter().enumerate().map(|(i, like)| format!("L{}: {like}", i + 1)),
    );

    let way = match &request.direction {
        Direction::KeepGoing if request.lined_up.len() <= 1 && request.played.is_empty() => {
            "This is the first set, so stay close to where I started.".to_string()
        }
        Direction::KeepGoing => "Keep going: stay with the feel of what's playing.".to_string(),
        Direction::SurpriseMe => {
            "Surprise me: take a turn I wouldn't see coming, but would enjoy given what I like.".to_string()
        }
        Direction::Toward(label) => format!("Go this way: {}", label.trim()),
    };
    let _ = write!(prompt, "\n\nPick the next {SET_SIZE} songs. {way}");

    prompt.push_str(match familiar(request) {
        0 => "\n\nApart from any requests, pick songs that aren't on my list, so they're new to me.",
        1 => "\n\nMake exactly one of them a song I like, from the list. Apart from any requests, the others aren't on it, so they're new to me.",
        _ => "\n\nMake exactly two of them songs I like, from the list. Apart from any requests, the others aren't on it, so they're new to me.",
    });
    prompt
}

/// e.g. ". Their songs: “Mystery”; “Holiday”"
fn choices(heading: &str, titles: &[String]) -> String {
    if titles.is_empty() {
        return String::new();
    }
    let titles: Vec<String> = titles.iter().map(|title| format!("“{}”", title.trim())).collect();
    format!(". {heading}: {}", titles.join("; "))
}

fn push_list(prompt: &mut String, heading: &str, items: impl Iterator<Item = String>) {
    let mut items = items.peekable();
    if items.peek().is_none() {
        return;
    }
    prompt.push_str("\n\n");
    prompt.push_str(heading);
    for item in items {
        prompt.push_str("\n- ");
        prompt.push_str(item.trim());
    }
}

/// JSON schema for the answer. Only the codes in the prompt can be given as `listed`.
fn schema(request: &Request) -> serde_json::Value {
    let codes: Vec<String> = (1..=request.requests.len())
        .map(|i| format!("R{i}"))
        .chain((1..=request.likes.len()).map(|i| format!("L{i}")))
        .collect();

    let spare = serde_json::json!({
        "type": "object",
        "properties": {
            "artist": { "type": "string", "description": "The artist's name as credited" },
            "title": { "type": "string", "description": "The song's title, without annotations" },
        },
        "required": ["artist", "title"],
        "additionalProperties": false,
    });
    let mut song = spare.clone();
    if !codes.is_empty() {
        song["properties"]["listed"] = serde_json::json!({
            "type": "string",
            "enum": codes,
            "description": "The song's code, only if it's from one of the lists",
        });
    }

    serde_json::json!({
        "type": "object",
        "properties": {
            "songs": {
                "type": "array",
                "items": song,
                "description": format!("The next {SET_SIZE} songs, in the order to play them"),
            },
            "spares": {
                "type": "array",
                "items": spare,
                "description": format!("{SPARES} more songs, in case some can't be found"),
            },
            "directions": {
                "type": "array",
                "items": { "type": "string", "description": "One to three words" },
                "description": format!("{DIRECTIONS} button labels for where to go next"),
            },
        },
        "required": ["songs", "spares", "directions"],
        "additionalProperties": false,
    })
}

/// Claude's answer, as the schema describes it
#[derive(Debug, Deserialize)]
struct Answer {
    songs: Vec<AnswerSong>,
    #[serde(default)]
    spares: Vec<AnswerSong>,
    #[serde(default)]
    directions: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct AnswerSong {
    #[serde(default)]
    artist: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    listed: Option<String>,
}

/// Tidy the answer: songs beyond the set become spares, and codes that aren't in the
/// request are ignored.
fn resolve(answer: Answer, request: &Request) -> Set {
    let mut songs: Vec<Pick> = answer.songs.into_iter().filter_map(|song| usable(&song, request)).collect();
    let mut spares = songs.split_off(songs.len().min(SET_SIZE));
    spares.extend(answer.spares.into_iter().filter_map(|song| usable(&song, request)));
    Set { songs, spares, directions: usable_labels(&answer.directions) }
}

fn usable(song: &AnswerSong, request: &Request) -> Option<Pick> {
    let listed = song.listed.as_deref().and_then(|code| listed(code, request));
    let (artist, title) = (song.artist.trim().to_string(), song.title.trim().to_string());
    // A code is enough to know the song, and otherwise it takes both names to find it
    (listed.is_some() || (!artist.is_empty() && !title.is_empty())).then_some(Pick { artist, title, listed })
}

/// Read a code such as "L3"
fn listed(code: &str, request: &Request) -> Option<Listed> {
    let code = code.trim();
    let index = |digits: &str, len: usize| {
        digits.parse::<usize>().ok().and_then(|number| number.checked_sub(1)).filter(|index| *index < len)
    };
    if let Some(digits) = code.strip_prefix('L') {
        index(digits, request.likes.len()).map(Listed::Like)
    } else if let Some(digits) = code.strip_prefix('R') {
        index(digits, request.requests.len()).map(Listed::Request)
    } else {
        None
    }
}

/// The labels that fit on a button, without repeats or the buttons the app always has
fn usable_labels(labels: &[String]) -> Vec<String> {
    let mut usable: Vec<String> = Vec::new();
    for label in labels {
        let Some(label) = non_blank(Some(label)) else { continue };
        let known = ["keep going", "surprise me"].iter().any(|known| label.eq_ignore_ascii_case(known))
            || usable.iter().any(|other| other.eq_ignore_ascii_case(label));
        if !known && label.chars().count() <= MAX_LABEL_CHARS {
            usable.push(label.to_string());
        }
    }
    usable.truncate(DIRECTIONS);
    usable
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Request {
        Request {
            opening: Opening::Song("Architects – Animals".into()),
            direction: Direction::KeepGoing,
            played: vec![],
            lined_up: vec!["Architects – Animals".into()],
            likes: vec!["Beartooth – Disease".into(), "Polaris – Masochist".into(), "Loathe – Two-Way Mirror".into()],
            requests: vec![],
            waiting: vec![],
            recent_requests: vec![],
            turned_down: vec![],
        }
    }

    fn song(artist: &str, title: &str, listed: Option<&str>) -> AnswerSong {
        AnswerSong { artist: artist.into(), title: title.into(), listed: listed.map(Into::into) }
    }

    #[test]
    fn the_first_set_stays_close_to_the_opening_song() {
        let prompt = prompt(&request());
        assert!(prompt.starts_with("I started the DJ from this song: Architects – Animals"));
        assert!(prompt.contains("\n- L2: Polaris – Masochist"));
        assert!(prompt.contains("Pick the next 5 songs. This is the first set"));
        assert!(prompt.contains("exactly two of them songs I like"));
        // Nothing to say about these yet
        for heading in ["Played so far", "Requests", "turned down"] {
            assert!(!prompt.contains(heading), "{heading} in {prompt}");
        }
    }

    #[test]
    fn the_prompt_says_how_songs_went_down_and_where_to_go() {
        let mut req = request();
        req.direction = Direction::Toward("More melodic".into());
        req.played = vec![
            Played { song: "A – One".into(), outcome: Outcome::Finished },
            Played { song: "B – Two".into(), outcome: Outcome::Skipped { after_seconds: 65 } },
        ];
        req.turned_down = vec!["C – Three".into()];
        let prompt = prompt(&req);
        assert!(prompt.contains("- A – One (heard to the end)\n- B – Two (skipped after 1:05)"));
        assert!(prompt.contains("Songs you picked that I turned down:\n- C – Three"));
        assert!(prompt.contains("Go this way: More melodic"));
    }

    #[test]
    fn requests_take_the_places_of_liked_songs() {
        let mut req = request();
        req.requests = vec![Requested::Song("Deftones – Sextape".into())];
        assert!(prompt(&req).contains("- R1: Deftones – Sextape"));
        assert!(prompt(&req).contains("exactly one of them a song I like"));

        req.requests.push(Requested::Artist { name: "Turnstile".into(), titles: vec!["MYSTERY".into(), "HOLIDAY".into()] });
        req.waiting = vec!["Alice in Chains – Nutshell".into()];
        let prompt = prompt(&req);
        assert!(prompt.contains("- R2: something by Turnstile. Their songs: “MYSTERY”; “HOLIDAY”"));
        assert!(prompt.contains("Requests waiting for a later set:\n- Alice in Chains – Nutshell"));
        assert!(prompt.contains("pick songs that aren't on my list"));
    }

    #[test]
    fn only_the_codes_in_the_prompt_can_be_given() {
        let mut req = request();
        req.requests = vec![Requested::Song("Deftones – Sextape".into())];
        let codes = &schema(&req)["properties"]["songs"]["items"]["properties"]["listed"]["enum"];
        assert_eq!(codes, &serde_json::json!(["R1", "L1", "L2", "L3"]));

        // An empty enum isn't a valid schema
        req.requests.clear();
        req.likes.clear();
        assert!(schema(&req)["properties"]["songs"]["items"]["properties"].get("listed").is_none());
    }

    #[test]
    fn reads_codes_and_drops_songs_that_cannot_be_found() {
        let mut req = request();
        req.requests = vec![Requested::Song("Deftones – Sextape".into())];
        let answer = Answer {
            songs: vec![
                song("Spiritbox", " Holy Roller ", None),
                song("", "", Some("L3")),
                song("Deftones", "Sextape", Some("R1")),
                song("", "No Artist", None),
                // Not a code in the prompt, but the names still find it
                song("Knocked Loose", "Mistakes Like Fractures", Some("L9")),
            ],
            spares: vec![song("Thornhill", "The Hellfire Club", None)],
            directions: vec![],
        };
        let set = resolve(answer, &req);
        let listed: Vec<_> = set.songs.iter().map(|s| (s.title.as_str(), s.listed)).collect();
        assert_eq!(
            listed,
            vec![
                ("Holy Roller", None),
                ("", Some(Listed::Like(2))),
                ("Sextape", Some(Listed::Request(0))),
                ("Mistakes Like Fractures", None),
            ]
        );
        assert_eq!(set.spares.len(), 1);
    }

    #[test]
    fn extra_songs_become_spares() {
        let songs = (0..7).map(|i| song("Artist", &format!("Song {i}"), None)).collect();
        let set = resolve(Answer { songs, spares: vec![song("B", "Spare", None)], directions: vec![] }, &request());
        assert_eq!(set.songs.len(), SET_SIZE);
        let spares: Vec<_> = set.spares.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(spares, vec!["Song 5", "Song 6", "Spare"]);
    }

    #[test]
    fn keeps_labels_that_make_good_buttons() {
        let labels = ["Heavier", " ", "heavier", "Keep Going", "Something with a much longer explanation", "90s", "Slower", "Faster"];
        assert_eq!(usable_labels(&labels.map(String::from)), vec!["Heavier", "90s", "Slower"]);
    }

    /// Runs the real CLI, so it's slow and uses the account's quota:
    /// `cargo test -p soundcloud-core -- --ignored claude`
    #[tokio::test]
    #[ignore = "runs the claude CLI, which takes a while and uses the account's quota"]
    async fn real_cli_picks_a_set() {
        let mut req = request();
        req.direction = Direction::Toward("More melodic".into());
        req.played = vec![Played { song: "Knocked Loose – Deadringer".into(), outcome: Outcome::Skipped { after_seconds: 20 } }];
        req.requests = vec![Requested::Artist {
            name: "Turnstile".into(),
            titles: vec!["MYSTERY".into(), "HOLIDAY".into(), "BLACKOUT".into()],
        }];
        req.waiting = vec!["Alice in Chains – Nutshell".into()];
        let started = std::time::Instant::now();
        let set = pick(&req).await.unwrap();
        eprintln!("{:.1}s {set:#?}", started.elapsed().as_secs_f32());
        assert_eq!(set.songs.len(), SET_SIZE);
        assert_eq!(set.songs.iter().filter(|s| s.listed == Some(Listed::Request(0))).count(), 1);
        assert_eq!(set.songs.iter().filter(|s| matches!(s.listed, Some(Listed::Like(_)))).count(), 1);
        assert_eq!(set.directions.len(), DIRECTIONS);
    }
}
