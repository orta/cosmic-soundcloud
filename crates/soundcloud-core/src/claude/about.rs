// SPDX-License-Identifier: MPL-2.0

//! What Claude can tell a listener about an artist, for the artist's page.
//!
//! Claude answers from what it already knows (it runs with no tools), so the prompt
//! carries what the page knows from SoundCloud: the releases, the most played tracks and
//! the listener's likes. They let Claude check that the account is the artist it knows,
//! and say so when it doesn't know them rather than make something up. The schema limits
//! the releases Claude names to the titles on the page, and the answer gives their IDs.
//! The songs it names come back with the ID of the matching track, when it's one of those
//! the page knows.

use super::{ClaudeError, MAX_LIKES, ask, non_blank};
use crate::matching::title_score;
use serde::Deserialize;
use std::collections::HashMap;
use std::fmt::Write as _;

const SYSTEM_PROMPT: &str = "\
You tell a listener about a music artist, on the artist's page in a SoundCloud app. You \
can't look anything up: answer from what you know, and the SoundCloud details given.
- Say only what you're sure is true. Never invent releases, songs, members, places, dates \
or stories. Leave a field out, or a list empty, rather than guess.
- Check that the account is the artist you know, from its releases and tracks. It may be \
a different act with the same name, or a fan or label account. If you're unsure, say why \
in identity_note, in one sentence.
- familiarity: well_known if you know them well, somewhat_known if you know a little, \
unknown if you don't know them. When unknown, the bio describes only what the page \
shows, such as how much they've released and since when, and everything else is left \
out or empty. The app says that you don't know them.
- Write about the artist in the third person, and never about yourself.
- bio: two or three sentences on who they are, where they're from, when they started \
and what they sound like.
- Name releases exactly as listed. start_with: the listed release that's the best place \
to start, and why.
- eras: how their sound changed, oldest first, as two to five eras, each with the listed \
releases from it. Leave it empty when their sound hasn't changed much, or you don't know \
enough of their music.
- for_you: one or two sentences to the listener, as \"you\", on how the artist fits \
their likes: which era the tracks of theirs they like come from, or how the artist \
compares to others they like. Leave it out when there's nothing specific to say.
- deep_cuts: up to five songs fans love that aren't among the most played tracks listed, \
titled exactly, without annotations, with the listed release each is on.
- scene: one to three sentences on the scene, movement or label they came from, their \
peers, their influences and who they've influenced.
- stories: up to three stories, one or two sentences each, such as how a well-known song \
or album came about, lineup changes or notable collaborations.
- Write plainly, and be specific about the sound. No generic praise, such as \"iconic\" \
or \"must-listen\".";

/// At most this many releases go into the prompt, and the schema
const MAX_RELEASES: usize = 60;
/// At most this many of the artist's tracks go into the prompt, most played first
const MAX_PROMPT_TRACKS: usize = 20;
const MAX_ERAS: usize = 6;
const MAX_DEEP_CUTS: usize = 5;
const MAX_STORIES: usize = 3;

/// An album, EP, single or compilation on the artist's page
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub id: u64,
    pub title: String,
    /// SoundCloud's `set_type`: "album", "ep", "single", "compilation", ...
    pub kind: Option<String>,
    pub year: Option<u32>,
    pub track_count: u32,
}

/// One of the artist's tracks on SoundCloud
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistTrack {
    pub id: u64,
    pub title: String,
    pub plays: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Request {
    /// The SoundCloud account's name
    pub name: String,
    /// e.g. `https://soundcloud.com/beartooth`
    pub profile_url: Option<String>,
    pub followers: u32,
    pub track_count: u32,
    pub releases: Vec<Release>,
    /// The artist's tracks the page knows, such as their most played and latest uploads.
    /// The most played go into the prompt, and the songs Claude names are looked for
    /// among them all.
    pub tracks: Vec<ArtistTrack>,
    /// Titles of the artist's tracks the listener likes
    pub liked_tracks: Vec<String>,
    /// Other tracks the listener likes, as "artist – title"
    pub other_likes: Vec<String>,
}

impl Request {
    fn has_likes(&self) -> bool {
        self.liked_tracks.iter().chain(&self.other_likes).any(|like| non_blank(Some(like)).is_some())
    }
}

/// How well Claude knows the artist
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Familiarity {
    WellKnown,
    SomewhatKnown,
    /// Claude doesn't know them: the bio only describes the page, and the rest is empty
    #[default]
    Unknown,
}

/// What Claude says about the artist
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct About {
    pub familiarity: Familiarity,
    /// Why the account might not be the artist Claude knows
    pub identity_note: Option<String>,
    /// Who they are, in two or three sentences
    pub bio: String,
    pub start_with: Option<StartWith>,
    /// How their sound changed, oldest first
    pub eras: Vec<Era>,
    /// How the artist fits the listener's likes
    pub for_you: Option<String>,
    /// Songs fans love that aren't the most played
    pub deep_cuts: Vec<DeepCut>,
    /// The scene they came from, their peers and influences
    pub scene: Option<String>,
    pub stories: Vec<String>,
}

/// The release to start with
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartWith {
    pub release_id: u64,
    pub reason: String,
}

/// A stretch of the artist's career, e.g. "2014–2016"
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Era {
    pub years: String,
    /// Releases on the page from this era
    pub release_ids: Vec<u64>,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeepCut {
    pub title: String,
    /// The matching track among those the request gave; search for the rest
    pub track_id: Option<u64>,
    /// The release on the page it's on
    pub release_id: Option<u64>,
    pub reason: String,
}

/// Ask Claude about the artist.
///
/// Dropping the future kills the `claude` process.
pub async fn describe(request: &Request) -> Result<About, ClaudeError> {
    let answer: Answer = ask(SYSTEM_PROMPT, &schema(request), &prompt(request)).await?;
    resolve(answer, request)
}

/// The message sent to Claude
fn prompt(request: &Request) -> String {
    let mut prompt = format!("Tell me about this artist on SoundCloud.\n\nName: {}", request.name.trim());
    if let Some(url) = non_blank(request.profile_url.as_deref()) {
        let _ = write!(prompt, "\nProfile: {url}");
    }
    let _ = write!(prompt, "\nFollowers: {}\nTracks uploaded: {}", request.followers, request.track_count);

    let releases = listed_releases(request);
    if releases.is_empty() {
        prompt.push_str("\n\nThere are no albums, EPs or singles on the page.");
    } else {
        prompt.push_str("\n\nReleases on the page, oldest first:");
        for release in releases {
            let _ = write!(prompt, "\n- {} ({})", release.title.trim(), release_details(release));
        }
    }

    let tracks = most_played(request);
    if !tracks.is_empty() {
        prompt.push_str("\n\nTheir most played tracks on SoundCloud:");
        for track in tracks {
            let _ = write!(prompt, "\n- {} ({} plays)", track.title.trim(), track.plays);
        }
    }

    let mut push_likes = |heading: &str, likes: &[String]| {
        let likes: Vec<&str> = likes.iter().filter_map(|l| non_blank(Some(l))).take(MAX_LIKES).collect();
        if !likes.is_empty() {
            prompt.push_str("\n\n");
            prompt.push_str(heading);
            for like in likes {
                prompt.push_str("\n- ");
                prompt.push_str(like);
            }
        }
    };
    push_likes("Tracks of theirs I've liked:", &request.liked_tracks);
    push_likes("Other tracks I've liked, as \"artist – title\":", &request.other_likes);
    prompt
}

/// The releases Claude is told about and can name, oldest first, undated ones last
fn listed_releases(request: &Request) -> Vec<&Release> {
    let mut releases: Vec<&Release> =
        request.releases.iter().filter(|r| !r.title.trim().is_empty()).take(MAX_RELEASES).collect();
    releases.sort_by_key(|r| r.year.unwrap_or(u32::MAX));
    releases
}

/// e.g. "album, 2018, 12 tracks"
fn release_details(release: &Release) -> String {
    let kind = match non_blank(release.kind.as_deref()) {
        Some(kind) if kind.eq_ignore_ascii_case("ep") => "EP",
        Some(kind) => kind,
        None => "release",
    };
    let tracks = if release.track_count == 1 { "1 track".to_string() } else { format!("{} tracks", release.track_count) };
    match release.year {
        Some(year) => format!("{kind}, {year}, {tracks}"),
        None => format!("{kind}, {tracks}"),
    }
}

/// The artist's tracks for the prompt, most played first
fn most_played(request: &Request) -> Vec<&ArtistTrack> {
    let mut tracks: Vec<&ArtistTrack> = request.tracks.iter().filter(|t| !t.title.trim().is_empty()).collect();
    tracks.sort_by_key(|t| std::cmp::Reverse(t.plays));
    let mut seen = std::collections::HashSet::new();
    tracks.retain(|t| seen.insert(t.id));
    tracks.truncate(MAX_PROMPT_TRACKS);
    tracks
}

/// JSON schema for the answer. Releases can only be named by their titles on the page,
/// so with no releases there's nothing to start with, and eras and deep cuts don't name
/// any. Without likes, there's no `for_you`.
fn schema(request: &Request) -> serde_json::Value {
    let mut titles: Vec<&str> = listed_releases(request).iter().map(|r| r.title.trim()).collect();
    titles.sort_unstable();
    titles.dedup();
    let release = |description: &str| serde_json::json!({ "type": "string", "enum": titles, "description": description });
    let text = |description: &str| serde_json::json!({ "type": "string", "description": description });

    let mut era = serde_json::json!({
        "years": text("e.g. \"2014–2016\""),
        "summary": text("One or two sentences on their sound then"),
    });
    let mut deep_cut = serde_json::json!({
        "title": text("The song's title, without annotations"),
        "reason": text("One sentence on why fans love it"),
    });
    let mut properties = serde_json::json!({
        "familiarity": { "type": "string", "enum": ["well_known", "somewhat_known", "unknown"] },
        "identity_note": text("Only when the account might not be the artist you know: why, in one sentence"),
        "bio": text("Two or three sentences"),
        "eras": {
            "type": "array",
            "items": { "type": "object", "properties": era.clone(), "required": ["years", "summary"], "additionalProperties": false },
        },
        "deep_cuts": {
            "type": "array",
            "items": { "type": "object", "properties": deep_cut.clone(), "required": ["title", "reason"], "additionalProperties": false },
        },
        "scene": text("One to three sentences"),
        "stories": { "type": "array", "items": text("One or two sentences") },
    });

    if !titles.is_empty() {
        properties["start_with"] = serde_json::json!({
            "type": "object",
            "properties": {
                "release": release("The listed release to start with"),
                "reason": text("One or two sentences on why"),
            },
            "required": ["release", "reason"],
            "additionalProperties": false,
        });
        era["releases"] = serde_json::json!({ "type": "array", "items": release("A listed release from this era") });
        deep_cut["release"] = release("The listed release it's on");
        properties["eras"]["items"]["properties"] = era;
        properties["deep_cuts"]["items"]["properties"] = deep_cut;
    }
    if request.has_likes() {
        properties["for_you"] = text("One or two sentences to the listener");
    }

    serde_json::json!({
        "type": "object",
        "properties": properties,
        "required": ["familiarity", "bio", "eras", "deep_cuts", "stories"],
        "additionalProperties": false,
    })
}

/// Claude's answer, as the schema describes it
#[derive(Debug, Deserialize)]
struct Answer {
    familiarity: Familiarity,
    #[serde(default)]
    identity_note: Option<String>,
    bio: String,
    #[serde(default)]
    start_with: Option<AnswerStartWith>,
    #[serde(default)]
    eras: Vec<AnswerEra>,
    #[serde(default)]
    for_you: Option<String>,
    #[serde(default)]
    deep_cuts: Vec<AnswerDeepCut>,
    #[serde(default)]
    scene: Option<String>,
    #[serde(default)]
    stories: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct AnswerStartWith {
    release: String,
    #[serde(default)]
    reason: String,
}

#[derive(Debug, Deserialize)]
struct AnswerEra {
    #[serde(default)]
    years: String,
    #[serde(default)]
    releases: Vec<String>,
    summary: String,
}

#[derive(Debug, Deserialize)]
struct AnswerDeepCut {
    title: String,
    #[serde(default)]
    release: Option<String>,
    #[serde(default)]
    reason: String,
}

/// Tidy the answer, and swap the releases and songs it names for their IDs.
fn resolve(answer: Answer, request: &Request) -> Result<About, ClaudeError> {
    let bio = answer.bio.trim().to_string();
    if bio.is_empty() {
        return Err(ClaudeError::BadAnswer("the answer had no bio".to_string()));
    }
    let familiarity = answer.familiarity;
    let identity_note = owned(answer.identity_note.as_deref());
    // Anything more about an artist Claude doesn't know would be made up
    if familiarity == Familiarity::Unknown {
        return Ok(About { familiarity, identity_note, bio, ..About::default() });
    }

    let releases = ReleaseIds::new(request);
    let start_with = answer.start_with.and_then(|start| {
        Some(StartWith { release_id: releases.get(&start.release)?, reason: start.reason.trim().to_string() })
    });

    let eras = answer
        .eras
        .into_iter()
        .filter_map(|era| {
            let summary = owned(Some(&era.summary))?;
            let mut release_ids = Vec::new();
            for id in era.releases.iter().filter_map(|title| releases.get(title)) {
                if !release_ids.contains(&id) {
                    release_ids.push(id);
                }
            }
            Some(Era { years: era.years.trim().to_string(), release_ids, summary })
        })
        .take(MAX_ERAS)
        .collect();

    let deep_cuts = answer
        .deep_cuts
        .into_iter()
        .filter_map(|cut| {
            let title = owned(Some(&cut.title))?;
            Some(DeepCut {
                track_id: matching_track(request, &title),
                release_id: cut.release.as_deref().and_then(|title| releases.get(title)),
                reason: cut.reason.trim().to_string(),
                title,
            })
        })
        .take(MAX_DEEP_CUTS)
        .collect();

    Ok(About {
        familiarity,
        identity_note,
        bio,
        start_with,
        eras,
        for_you: if request.has_likes() { owned(answer.for_you.as_deref()) } else { None },
        deep_cuts,
        scene: owned(answer.scene.as_deref()),
        stories: answer.stories.iter().filter_map(|story| owned(Some(story))).take(MAX_STORIES).collect(),
    })
}

fn owned(text: Option<&str>) -> Option<String> {
    non_blank(text).map(str::to_string)
}

/// The releases Claude can name, by title. Where titles repeat, as an album and its
/// single can, the one with the most tracks wins.
struct ReleaseIds(HashMap<String, (u32, u64)>);

impl ReleaseIds {
    fn new(request: &Request) -> Self {
        let mut ids: HashMap<String, (u32, u64)> = HashMap::new();
        for release in listed_releases(request) {
            let entry = ids.entry(release.title.trim().to_lowercase()).or_insert((release.track_count, release.id));
            if release.track_count > entry.0 {
                *entry = (release.track_count, release.id);
            }
        }
        Self(ids)
    }

    fn get(&self, title: &str) -> Option<u64> {
        self.0.get(&title.trim().to_lowercase()).map(|&(_, id)| id)
    }
}

/// The artist's track called `title`, if the request has it; the most played wins a tie.
fn matching_track(request: &Request, title: &str) -> Option<u64> {
    request
        .tracks
        .iter()
        .filter_map(|t| Some(((title_score(&t.title, title)?, t.plays), t.id)))
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, id)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(id: u64, title: &str, kind: &str, year: Option<u32>, track_count: u32) -> Release {
        Release { id, title: title.into(), kind: Some(kind.into()), year, track_count }
    }

    fn track(id: u64, title: &str, plays: u64) -> ArtistTrack {
        ArtistTrack { id, title: title.into(), plays }
    }

    fn beartooth() -> Request {
        Request {
            name: "Beartooth".into(),
            profile_url: Some("https://soundcloud.com/beartooth".into()),
            followers: 120_000,
            track_count: 80,
            releases: vec![
                release(3, "Disease", "album", Some(2018), 12),
                release(4, "Disease", "single", Some(2018), 1),
                release(1, "Disgusting", "album", Some(2014), 12),
                release(5, "Sick and Tired", "ep", None, 5),
                release(2, "Aggressive", "album", Some(2016), 12),
            ],
            tracks: vec![
                track(11, "Hated", 5_000),
                track(10, "Beartooth - I Made It", 90_000),
                track(12, "Body Bag (Live)", 200),
                track(13, "Body Bag", 900),
            ],
            liked_tracks: vec!["Disease".into()],
            other_likes: vec!["Polaris – Inhumane".into(), "  ".into()],
        }
    }

    #[test]
    fn prompt_gives_the_page_oldest_releases_first_and_most_played_tracks_first() {
        let prompt = prompt(&beartooth());
        assert!(prompt.starts_with(
            "Tell me about this artist on SoundCloud.\n\nName: Beartooth\nProfile: https://soundcloud.com/beartooth\nFollowers: 120000\nTracks uploaded: 80"
        ));
        assert!(prompt.contains(
            "Releases on the page, oldest first:\n\
             - Disgusting (album, 2014, 12 tracks)\n\
             - Aggressive (album, 2016, 12 tracks)\n\
             - Disease (album, 2018, 12 tracks)\n\
             - Disease (single, 2018, 1 track)\n\
             - Sick and Tired (EP, 5 tracks)"
        ));
        assert!(prompt.contains(
            "Their most played tracks on SoundCloud:\n- Beartooth - I Made It (90000 plays)\n- Hated (5000 plays)\n- Body Bag (900 plays)"
        ));
        assert!(prompt.ends_with(
            "Tracks of theirs I've liked:\n- Disease\n\nOther tracks I've liked, as \"artist – title\":\n- Polaris – Inhumane"
        ));
    }

    #[test]
    fn prompt_says_when_there_are_no_releases_and_leaves_out_what_it_lacks() {
        let request = Request { name: "Someone".into(), ..Request::default() };
        let prompt = prompt(&request);
        assert!(prompt.ends_with("Tracks uploaded: 0\n\nThere are no albums, EPs or singles on the page."), "{prompt}");
        assert!(!prompt.contains("Profile"));
        assert!(!prompt.contains("most played"));
        assert!(!prompt.contains("liked"));
    }

    #[test]
    fn schema_only_allows_the_releases_on_the_page() {
        let schema = schema(&beartooth());
        let titles = serde_json::json!(["Aggressive", "Disease", "Disgusting", "Sick and Tired"]);
        assert_eq!(schema["properties"]["start_with"]["properties"]["release"]["enum"], titles);
        assert_eq!(schema["properties"]["eras"]["items"]["properties"]["releases"]["items"]["enum"], titles);
        assert_eq!(schema["properties"]["deep_cuts"]["items"]["properties"]["release"]["enum"], titles);
        assert!(schema["properties"]["for_you"].is_object());
    }

    #[test]
    fn schema_without_releases_or_likes_leaves_them_out() {
        let schema = schema(&Request { name: "Someone".into(), ..Request::default() });
        let properties = &schema["properties"];
        assert!(properties["start_with"].is_null());
        assert!(properties["eras"]["items"]["properties"]["releases"].is_null());
        assert!(properties["deep_cuts"]["items"]["properties"]["release"].is_null());
        assert!(properties["for_you"].is_null());
        // Every field the answer must have is described
        for field in schema["required"].as_array().unwrap() {
            assert!(properties[field.as_str().unwrap()].is_object(), "{field}");
        }
    }

    fn answer(json: serde_json::Value) -> Answer {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn resolves_releases_and_songs_to_ids() {
        let about = resolve(
            answer(serde_json::json!({
                "familiarity": "well_known",
                "identity_note": "  ",
                "bio": " Caleb Shomo's band. ",
                "start_with": { "release": "disease", "reason": " Big choruses. " },
                "eras": [
                    { "years": "2014–2016", "releases": ["Disgusting", "Aggressive", "Disgusting", "Not On The Page"], "summary": "Raw." },
                    { "years": "2018", "releases": [], "summary": "  " },
                ],
                "deep_cuts": [
                    { "title": "Body Bag", "release": "Disgusting", "reason": "Fast." },
                    { "title": "I Made It", "reason": "Anthem." },
                    { "title": "Not Uploaded", "release": "Missing", "reason": "Rare." },
                    { "title": " ", "reason": "No title." },
                ],
                "for_you": " You like Disease. ",
                "scene": "Columbus, Ohio.",
                "stories": ["One.", " ", "Two.", "Three.", "Four."],
            })),
            &beartooth(),
        )
        .unwrap();

        assert_eq!(about.familiarity, Familiarity::WellKnown);
        assert_eq!(about.identity_note, None);
        assert_eq!(about.bio, "Caleb Shomo's band.");
        // The album wins over its single of the same name, whatever the case
        assert_eq!(about.start_with, Some(StartWith { release_id: 3, reason: "Big choruses.".into() }));
        assert_eq!(about.eras, vec![Era { years: "2014–2016".into(), release_ids: vec![1, 2], summary: "Raw.".into() }]);
        // The studio track rather than the live one; "Artist - Title" matches the title
        let found: Vec<_> = about.deep_cuts.iter().map(|c| (c.title.as_str(), c.track_id, c.release_id)).collect();
        assert_eq!(found, vec![("Body Bag", Some(13), Some(1)), ("I Made It", Some(10), None), ("Not Uploaded", None, None)]);
        assert_eq!(about.for_you.as_deref(), Some("You like Disease."));
        assert_eq!(about.scene.as_deref(), Some("Columbus, Ohio."));
        assert_eq!(about.stories, vec!["One.", "Two.", "Three."]);
    }

    #[test]
    fn keeps_only_the_bio_for_an_artist_claude_does_not_know() {
        let about = resolve(
            answer(serde_json::json!({
                "familiarity": "unknown",
                "identity_note": "Several acts share this name.",
                "bio": "They've put out five releases since 2014.",
                "start_with": { "release": "Disease", "reason": "Guess." },
                "eras": [{ "years": "2014", "summary": "Guess." }],
                "deep_cuts": [{ "title": "Hated", "reason": "Guess." }],
                "scene": "Guess.",
                "stories": ["Guess."],
            })),
            &beartooth(),
        )
        .unwrap();
        assert_eq!(about, About {
            familiarity: Familiarity::Unknown,
            identity_note: Some("Several acts share this name.".into()),
            bio: "They've put out five releases since 2014.".into(),
            ..About::default()
        });
    }

    #[test]
    fn drops_for_you_without_likes_and_rejects_an_empty_bio() {
        let mut request = beartooth();
        request.liked_tracks.clear();
        request.other_likes = vec![" ".into()];
        let json = serde_json::json!({ "familiarity": "somewhat_known", "bio": "A band.", "eras": [], "deep_cuts": [], "stories": [], "for_you": "Made up." });
        assert_eq!(resolve(answer(json), &request).unwrap().for_you, None);

        let json = serde_json::json!({ "familiarity": "well_known", "bio": " ", "eras": [], "deep_cuts": [], "stories": [] });
        assert!(matches!(resolve(answer(json), &request), Err(ClaudeError::BadAnswer(_))));
    }

    /// Asks the real CLI, which needs Claude Code installed and signed in:
    /// `cargo test -p soundcloud-core -- --ignored claude`
    #[tokio::test]
    #[ignore = "runs the claude CLI, which takes a while and uses the account's quota"]
    async fn real_cli_describes_an_artist() {
        let started = std::time::Instant::now();
        let about = describe(&beartooth()).await.unwrap();
        eprintln!("{about:#?}\nin {:?}", started.elapsed());
        assert_eq!(about.familiarity, Familiarity::WellKnown);
        assert!(!about.bio.is_empty());
        assert!(about.start_with.is_some());
    }
}
