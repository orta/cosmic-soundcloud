// SPDX-License-Identifier: MPL-2.0

//! Music recommendations from Claude, asked through the Claude Code CLI (`claude -p`).
//!
//! The CLI runs headless with the user's own Claude Code sign-in, no tools, and a JSON
//! schema for the answer. Recommendations are names, not SoundCloud IDs:
//! [`crate::matching`] finds each one on SoundCloud. [`about`] asks about one artist
//! instead, for their page, and [`dj`] asks for the next set of songs in DJ mode.

pub mod about;
pub mod dj;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// How many recommendations to ask for
pub const COUNT: usize = 8;

/// Generous: an answer usually takes 10 to 20 seconds
const TIMEOUT: Duration = Duration::from_secs(180);

/// At most this many liked tracks go into the prompt
const MAX_LIKES: usize = 50;

const SYSTEM_PROMPT: &str = "\
You recommend music to a listener inside a SoundCloud app. The app searches SoundCloud \
for each recommendation by artist and title, so:
- Recommend only real, released music. Never invent an artist, song or album.
- Give the artist's name as it is credited, and song or album titles exactly, without \
featured artists, edition names or other annotations.
- When asked for music like a song, album or artist, recommend other artists, unless \
the listener asks otherwise. Use each artist only once.
- When the listener adds a twist, such as \"someone modern\", every recommendation must \
fit it.
- Write each reason as one or two short sentences: what it shares with the request, and \
what sets it apart. Be specific about the sound. No generic praise.
- Give the release year of songs and albums when you know it. Leave out the title and \
year for artists.
- For each artist, give a fan-favourite album that's a good place to start, as \
starter_album.";

/// What kind of thing to recommend
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Track,
    Album,
    Artist,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Track => "track",
            Self::Album => "album",
            Self::Artist => "artist",
        }
    }
}

/// The question to ask Claude
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// Anything at all, e.g. "something for a long night drive"
    Freeform(String),
    /// Songs like this one, e.g. "I Made It by Beartooth"
    Track(String),
    /// Albums like this one, e.g. "Disease by Beartooth"
    Album(String),
    /// Artists like this one
    Artist(String),
}

impl Ask {
    /// The kind of recommendation the question calls for; `None` lets Claude mix them.
    #[must_use]
    pub fn kind(&self) -> Option<Kind> {
        match self {
            Self::Freeform(_) => None,
            Self::Track(_) => Some(Kind::Track),
            Self::Album(_) => Some(Kind::Album),
            Self::Artist(_) => Some(Kind::Artist),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub ask: Ask,
    /// A twist on the question, e.g. "someone modern" or "less well known"
    pub modifier: Option<String>,
    /// Tracks the listener likes, as "artist – title". Claude uses them to judge their
    /// taste, and avoids recommending them.
    pub likes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Recommendation {
    pub kind: Kind,
    pub artist: String,
    /// Song or album title; `None` for an artist
    #[serde(default)]
    pub title: Option<String>,
    /// Release year of a song or album
    #[serde(default)]
    pub year: Option<u32>,
    pub reason: String,
    /// For an artist: a fan-favourite album to start with
    #[serde(default)]
    pub starter_album: Option<String>,
}

#[derive(Debug)]
pub enum ClaudeError {
    /// No `claude` executable was found
    NotInstalled,
    /// The CLI couldn't be started, or reading its output failed
    Io(std::io::Error),
    TimedOut,
    /// The CLI ran but reported a failure (not signed in, usage limit reached, ...)
    Failed(String),
    /// The answer wasn't in the expected shape
    BadAnswer(String),
}

impl fmt::Display for ClaudeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled => write!(f, "Claude Code isn't installed: no `claude` command was found."),
            Self::Io(e) => write!(f, "Couldn't run Claude Code: {e}"),
            Self::TimedOut => write!(f, "Claude took too long to answer."),
            Self::Failed(message) => write!(f, "Claude Code failed: {message}"),
            Self::BadAnswer(message) => write!(f, "Claude's answer couldn't be read: {message}"),
        }
    }
}

impl std::error::Error for ClaudeError {}

impl From<std::io::Error> for ClaudeError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Find the `claude` executable.
///
/// Apps opened from Finder or a desktop launcher don't get the shell's `PATH`, so the
/// usual install locations are checked after `PATH`.
#[must_use]
pub fn find_cli() -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(home) = dirs::home_dir() {
        // The native installer, the old npm-based local install, then package managers
        for dir in [".local/bin", ".claude/local", ".npm-global/bin", ".bun/bin", ".volta/bin"] {
            dirs.push(home.join(dir));
        }
    }
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from));

    dirs.into_iter().map(|dir| dir.join("claude")).find(|path| is_executable(path))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Ask Claude for recommendations.
///
/// Dropping the future kills the `claude` process.
pub async fn recommend(request: &Request) -> Result<Vec<Recommendation>, ClaudeError> {
    #[derive(Deserialize)]
    struct Answer {
        recommendations: Vec<Recommendation>,
    }

    let kind = request.ask.kind();
    let answer: Answer = ask(SYSTEM_PROMPT, &schema(kind), &prompt(request)).await?;
    Ok(usable_recommendations(answer.recommendations, kind))
}

/// Run `claude -p` with no tools, and read its answer, which `schema` describes.
///
/// Dropping the future kills the `claude` process.
async fn ask<T: DeserializeOwned>(
    system_prompt: &str,
    schema: &serde_json::Value,
    prompt: &str,
) -> Result<T, ClaudeError> {
    let cli = find_cli().ok_or(ClaudeError::NotInstalled)?;

    // Let the CLI find whatever it was installed with, even from a Finder-launched app
    let mut path = cli.parent().map(Path::to_path_buf).into_iter().collect::<Vec<_>>();
    if let Some(existing) = std::env::var_os("PATH") {
        path.extend(std::env::split_paths(&existing));
    }
    let path = std::env::join_paths(path).unwrap_or_default();

    let mut child = Command::new(&cli)
        .args(["-p", "--output-format", "json", "--no-session-persistence", "--strict-mcp-config"])
        .args(["--tools", ""])
        // Recalling music needs knowledge more than reasoning: low effort answers in about
        // 10 seconds rather than 35, with picks as good
        .args(["--effort", "low"])
        .args(["--system-prompt", system_prompt])
        .args(["--json-schema", &schema.to_string()])
        // Somewhere without a CLAUDE.md, so a project's instructions don't leak in
        .current_dir(std::env::temp_dir())
        .env("PATH", path)
        // Set when this app was started from inside a Claude Code session
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_ENTRYPOINT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    // The prompt goes in on stdin: it can be long, and stays out of `ps`
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(prompt.as_bytes()).await?;
    }

    let output = tokio::time::timeout(TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| ClaudeError::TimedOut)??;

    let stdout = String::from_utf8_lossy(&output.stdout);
    match parse_output(&stdout) {
        Err(ClaudeError::BadAnswer(_)) if !output.status.success() => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let message = last_line(&stderr).or_else(|| last_line(&stdout));
            Err(ClaudeError::Failed(message.map_or_else(|| output.status.to_string(), str::to_string)))
        }
        result => result,
    }
}

fn last_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).rfind(|line| !line.is_empty())
}

fn non_blank(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|t| !t.is_empty())
}

/// The message sent to Claude
fn prompt(request: &Request) -> String {
    let mut prompt = match &request.ask {
        Ask::Freeform(text) => format!(
            "{}\n\nRecommend {COUNT} things to listen to for this. Recommend albums where you can, and \
             songs or artists only where they suit it better.",
            text.trim()
        ),
        Ask::Track(seed) => format!("Recommend {COUNT} songs like the song \"{}\".", seed.trim()),
        Ask::Album(seed) => format!("Recommend {COUNT} albums like the album \"{}\".", seed.trim()),
        Ask::Artist(seed) => format!("Recommend {COUNT} artists like \"{}\".", seed.trim()),
    };

    if let Some(modifier) = non_blank(request.modifier.as_deref()) {
        prompt.push_str("\n\nTwist: ");
        prompt.push_str(modifier);
    }

    let likes: Vec<&str> = request.likes.iter().filter_map(|l| non_blank(Some(l))).take(MAX_LIKES).collect();
    if !likes.is_empty() {
        prompt.push_str(
            "\n\nTracks I've liked recently, as \"artist – title\". Use them to judge my taste, \
             and don't recommend them:",
        );
        for like in likes {
            prompt.push_str("\n- ");
            prompt.push_str(like);
        }
    }
    prompt
}

/// JSON schema for the answer. A specific `kind` is the only kind allowed, and makes
/// `title` required for tracks and albums, or `starter_album` for artists.
fn schema(kind: Option<Kind>) -> serde_json::Value {
    let kinds: Vec<&str> = match kind {
        Some(kind) => vec![kind.as_str()],
        None => vec!["track", "album", "artist"],
    };
    let mut required = vec!["kind", "artist", "reason"];
    match kind {
        Some(Kind::Track | Kind::Album) => required.push("title"),
        Some(Kind::Artist) => required.push("starter_album"),
        None => {}
    }

    serde_json::json!({
        "type": "object",
        "properties": {
            "recommendations": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": kinds },
                        "artist": { "type": "string", "description": "The artist's name as credited" },
                        "title": { "type": "string", "description": "Song or album title, without annotations. Omit for artists." },
                        "year": { "type": "integer", "description": "Release year of a song or album" },
                        "reason": { "type": "string", "description": "One or two short sentences" },
                        "starter_album": {
                            "type": "string",
                            "description": "For artists: a fan-favourite album to start with, titled exactly. Omit for songs and albums."
                        }
                    },
                    "required": required,
                    "additionalProperties": false
                }
            }
        },
        "required": ["recommendations"],
        "additionalProperties": false
    })
}

/// Read the CLI's `--output-format json` result: the answer, in the shape the schema gave.
fn parse_output<T: DeserializeOwned>(stdout: &str) -> Result<T, ClaudeError> {
    #[derive(Deserialize)]
    struct CliResult {
        #[serde(default)]
        is_error: bool,
        subtype: Option<String>,
        result: Option<String>,
        structured_output: Option<serde_json::Value>,
    }

    let output: CliResult =
        serde_json::from_str(stdout.trim()).map_err(|e| ClaudeError::BadAnswer(e.to_string()))?;

    if output.is_error || output.subtype.as_deref().is_some_and(|s| s != "success") {
        let message = non_blank(output.result.as_deref())
            .or(output.subtype.as_deref())
            .unwrap_or("unknown error");
        return Err(ClaudeError::Failed(message.to_string()));
    }

    match (output.structured_output, output.result) {
        (Some(value), _) => serde_json::from_value(value),
        (None, Some(text)) => serde_json::from_str(&text),
        (None, None) => return Err(ClaudeError::BadAnswer("the answer was empty".to_string())),
    }
    .map_err(|e| ClaudeError::BadAnswer(e.to_string()))
}

/// Tidy the recommendations, and drop those that can't be looked for or weren't asked for.
fn usable_recommendations(recommendations: Vec<Recommendation>, kind: Option<Kind>) -> Vec<Recommendation> {
    recommendations
        .into_iter()
        .filter_map(|mut rec| {
            rec.artist = rec.artist.trim().to_string();
            rec.title = non_blank(rec.title.as_deref()).map(str::to_string);
            rec.reason = rec.reason.trim().to_string();
            rec.starter_album = non_blank(rec.starter_album.as_deref()).map(str::to_string);
            if rec.kind == Kind::Artist {
                rec.title = None;
                rec.year = None;
            } else {
                rec.starter_album = None;
            }
            let usable = !rec.artist.is_empty()
                && (rec.kind == Kind::Artist || rec.title.is_some())
                && kind.is_none_or(|kind| kind == rec.kind);
            usable.then_some(rec)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(ask: Ask) -> Request {
        Request { ask, modifier: None, likes: vec![] }
    }

    /// The recommendations in the CLI's output, as [`recommend`] reads them
    fn parse_recommendations(stdout: &str, kind: Option<Kind>) -> Result<Vec<Recommendation>, ClaudeError> {
        #[derive(Deserialize)]
        struct Answer {
            recommendations: Vec<Recommendation>,
        }
        let answer: Answer = parse_output(stdout)?;
        Ok(usable_recommendations(answer.recommendations, kind))
    }

    #[test]
    fn prompt_includes_seed_twist_and_likes() {
        let mut req = request(Ask::Track("I Made It by Beartooth".into()));
        req.modifier = Some("  someone modern ".into());
        req.likes = vec!["Polaris – Inhumane".into(), "  ".into()];
        let prompt = prompt(&req);
        assert!(prompt.starts_with("Recommend 8 songs like the song \"I Made It by Beartooth\"."));
        assert!(prompt.contains("\n\nTwist: someone modern"));
        assert!(prompt.ends_with("don't recommend them:\n- Polaris – Inhumane"));
    }

    #[test]
    fn blank_twist_and_no_likes_are_left_out() {
        let mut req = request(Ask::Freeform("music for a rainy day".into()));
        req.modifier = Some("   ".into());
        let prompt = prompt(&req);
        assert!(prompt.starts_with("music for a rainy day\n\nRecommend 8 things"));
        // Free-form answers lean towards albums
        assert!(prompt.contains("Recommend albums where you can, and songs or artists only where"));
        assert!(!prompt.contains("Twist"));
        assert!(!prompt.contains("liked"));
    }

    #[test]
    fn likes_are_capped() {
        let mut req = request(Ask::Artist("Beartooth".into()));
        req.likes = (0..80).map(|i| format!("Artist {i} – Song")).collect();
        assert_eq!(prompt(&req).matches("\n- ").count(), MAX_LIKES);
    }

    /// The schema for one recommendation
    fn item_schema(kind: Option<Kind>) -> serde_json::Value {
        schema(kind)["properties"]["recommendations"]["items"].clone()
    }

    fn requires(kind: Option<Kind>, field: &str) -> bool {
        item_schema(kind)["required"].as_array().unwrap().contains(&field.into())
    }

    #[test]
    fn schema_limits_kind_for_structured_asks() {
        assert_eq!(item_schema(Some(Kind::Album))["properties"]["kind"]["enum"], serde_json::json!(["album"]));
        assert_eq!(item_schema(None)["properties"]["kind"]["enum"], serde_json::json!(["track", "album", "artist"]));
        assert!(requires(Some(Kind::Track), "title"));
        assert!(requires(Some(Kind::Album), "title"));
        assert!(!requires(Some(Kind::Artist), "title"));
        assert!(!requires(None, "title"));
        // Asking for artists means each one comes with an album to start with
        assert!(requires(Some(Kind::Artist), "starter_album"));
        assert!(!requires(Some(Kind::Track), "starter_album"));
        assert!(!requires(None, "starter_album"));
    }

    // Shape of a real `claude -p --output-format json --json-schema ...` result
    #[test]
    fn parses_structured_output() {
        let stdout = r#"{"type":"result","subtype":"success","is_error":false,"result":"{}",
            "structured_output":{"recommendations":[
                {"kind":"artist","artist":" Polaris ","title":"","reason":"Australian metalcore.","starter_album":" The Mortal Coil "},
                {"kind":"track","artist":"Wage War","title":"Manic","year":2021,"reason":"Big hooks.","starter_album":"Deadweight"},
                {"kind":"album","artist":"Nobody","reason":"No title, so unusable."},
                {"kind":"artist","artist":"  ","reason":"No name."}
            ]}}"#;
        let recs = parse_recommendations(stdout, None).unwrap();
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0], Recommendation {
            kind: Kind::Artist,
            artist: "Polaris".into(),
            title: None,
            year: None,
            reason: "Australian metalcore.".into(),
            starter_album: Some("The Mortal Coil".into()),
        });
        assert_eq!(recs[1].title.as_deref(), Some("Manic"));
        assert_eq!(recs[1].year, Some(2021));
        // Only artists have a starter album
        assert_eq!(recs[1].starter_album, None);
    }

    #[test]
    fn drops_the_wrong_kind_for_structured_asks() {
        let stdout = r#"{"subtype":"success","structured_output":{"recommendations":[
            {"kind":"artist","artist":"Polaris","reason":"r"},
            {"kind":"track","artist":"Wage War","title":"Manic","reason":"r"}]}}"#;
        let recs = parse_recommendations(stdout, Some(Kind::Track)).unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].artist, "Wage War");
    }

    #[test]
    fn falls_back_to_result_text() {
        let stdout = r#"{"subtype":"success","result":"{\"recommendations\":[{\"kind\":\"artist\",\"artist\":\"Polaris\",\"reason\":\"r\"}]}"}"#;
        assert_eq!(parse_recommendations(stdout, None).unwrap().len(), 1);
    }

    #[test]
    fn reports_cli_errors() {
        let stdout = r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login"}"#;
        let error = parse_recommendations(stdout, None).unwrap_err();
        assert!(matches!(&error, ClaudeError::Failed(m) if m == "Not logged in · Please run /login"), "{error}");

        let stdout = r#"{"subtype":"error_max_turns","is_error":false}"#;
        assert!(matches!(parse_recommendations(stdout, None), Err(ClaudeError::Failed(m)) if m == "error_max_turns"));
    }

    #[test]
    fn rejects_output_that_is_not_json() {
        assert!(matches!(parse_recommendations("Error: something broke", None), Err(ClaudeError::BadAnswer(_))));
    }

    /// Asks the real CLI, which needs Claude Code installed and signed in:
    /// `cargo test -p soundcloud-core -- --ignored claude`
    #[tokio::test]
    #[ignore = "runs the claude CLI, which takes a while and uses the account's quota"]
    async fn real_cli_recommends_albums() {
        let mut req = request(Ask::Album("Disease by Beartooth".into()));
        req.modifier = Some("someone modern".into());
        let recs = recommend(&req).await.unwrap();
        assert!(!recs.is_empty());
        assert!(recs.iter().all(|r| r.kind == Kind::Album && r.title.is_some()), "{recs:#?}");
        eprintln!("{recs:#?}");
    }
}
