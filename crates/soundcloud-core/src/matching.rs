// SPDX-License-Identifier: MPL-2.0

//! Finding music on SoundCloud by name, for recommendations that only have an artist and
//! a title (see [`crate::claude`]).
//!
//! SoundCloud search is fuzzy and full of covers, remixes and fan uploads. So a track or
//! album only counts when its title matches and the artist is credited, either as the
//! uploader or in the title ("Beartooth - I Made It", uploaded by a label). Covers,
//! remixes and the like are skipped, and live or acoustic versions only win when there's
//! nothing else, unless they were asked for.

use crate::api::{Album, ApiError, SoundCloudClient, Track, User};

/// Words that mark a different recording, which never matches the original
const VARIANTS: &[&str] = &[
    "cover", "remix", "nightcore", "slowed", "sped", "reverb", "8d", "karaoke", "instrumental", "mashup", "bootleg",
];

/// Words that mark another take by the same artist, which only matches when there's
/// nothing better
const ALTERNATE_TAKES: &[&str] = &["live", "acoustic", "demo"];

/// The SoundCloud upload of `title` by `artist`, or `None` when nothing matches well.
pub async fn find_track(client: &SoundCloudClient, artist: &str, title: &str) -> Result<Option<Track>, ApiError> {
    let (tracks, _) = client.search_tracks(&format!("{artist} {title}"), None).await?;
    Ok(best_track(&tracks, artist, title).cloned())
}

/// The album, EP or single `title` by `artist`, or `None` when nothing matches well.
pub async fn find_album(client: &SoundCloudClient, artist: &str, title: &str) -> Result<Option<Album>, ApiError> {
    let (albums, _) = client.search_albums(&format!("{artist} {title}"), None).await?;
    Ok(best_album(&albums, artist, title).cloned())
}

/// The SoundCloud account for the artist `name`, or `None` when nothing matches well.
pub async fn find_artist(client: &SoundCloudClient, name: &str) -> Result<Option<User>, ApiError> {
    let (users, _) = client.search_users(name, None).await?;
    Ok(best_artist(&users, name).cloned())
}

/// The track called `title` in an album or playlist, or `None` when none matches well.
/// Album tracks often don't come up in search.
pub async fn find_track_in_collection(
    client: &SoundCloudClient,
    playlist_id: u64,
    title: &str,
) -> Result<Option<Track>, ApiError> {
    let tracks = client.get_playlist_tracks(playlist_id).await?;
    Ok(best_titled_track(&tracks, title).cloned())
}

/// The track called `title` among tracks already known to be by the right artist, such
/// as an album's; the most played wins a tie.
#[must_use]
pub fn best_titled_track<'a>(tracks: &'a [Track], title: &str) -> Option<&'a Track> {
    tracks
        .iter()
        .filter_map(|t| Some(((title_score(&t.title, title)?, t.playback_count), t)))
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, t)| t)
}

/// The best match among search results; the most played wins a tie.
#[must_use]
pub fn best_track<'a>(tracks: &'a [Track], artist: &str, title: &str) -> Option<&'a Track> {
    tracks
        .iter()
        .filter_map(|t| Some(((release_score(&t.title, &t.user.username, artist, title)?, t.playback_count), t)))
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, t)| t)
}

/// The best match among search results; the longest release wins a tie, so a full album
/// beats its single.
#[must_use]
pub fn best_album<'a>(albums: &'a [Album], artist: &str, title: &str) -> Option<&'a Album> {
    albums
        .iter()
        .filter_map(|a| Some(((release_score(&a.title, &a.user.username, artist, title)?, a.track_count), a)))
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, a)| a)
}

/// The best match among search results. An exact name beats one that only contains it
/// ("Beartooth Fans"), then accounts with tracks and more followers win.
#[must_use]
pub fn best_artist<'a>(users: &'a [User], name: &str) -> Option<&'a User> {
    let wanted = words(name);
    let wanted_compact = compact(without_the(&wanted));
    if wanted_compact.is_empty() {
        return None;
    }
    users
        .iter()
        .filter_map(|u| {
            let have = words(&u.username);
            let score = if compact(without_the(&have)) == wanted_compact {
                2
            } else if contains_words(&have, &wanted) {
                1
            } else {
                return None;
            };
            Some(((score, u.track_count > 0, u.followers_count), u))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, u)| u)
}

/// How well a track or album called `candidate`, uploaded by `uploader`, matches `title`
/// by `artist`: 4 for the same title, 2 when it contains the title, one less for a live
/// or acoustic take, and `None` for no match.
fn release_score(candidate: &str, uploader: &str, artist: &str, title: &str) -> Option<u8> {
    if !credits(artist, uploader, &words(candidate)) {
        return None;
    }
    title_score(candidate, title)
}

/// How well a track or album called `candidate` matches `title`, whoever it's by: scored
/// as in [`release_score`]. For titles already known to be the artist's, such as their
/// own uploads.
pub(crate) fn title_score(candidate: &str, title: &str) -> Option<u8> {
    let wanted = words(&strip_brackets(title));
    if wanted.is_empty() {
        return None;
    }

    let candidate_words = words(candidate);
    let wanted_words = words(title);
    let unasked = |word: &&str| contains_words(&candidate_words, word) && !contains_words(&wanted_words, word);
    if VARIANTS.iter().any(unasked) {
        return None;
    }

    // Compare without annotations, as a whole and each side of "Artist - Title"
    let stripped = strip_brackets(candidate);
    let separated = [" – ", " — ", " | "].iter().fold(stripped.clone(), |s, sep| s.replace(sep, " - "));
    let score = if std::iter::once(stripped.as_str()).chain(separated.split(" - ")).any(|part| words(part) == wanted) {
        4
    } else if contains_words(&words(&stripped), &wanted) {
        2
    } else {
        return None;
    };
    Some(if ALTERNATE_TAKES.iter().any(unasked) { score - 1 } else { score })
}

/// Whether `artist` is the uploader, or named in the title
fn credits(artist: &str, uploader: &str, candidate_words: &str) -> bool {
    let artist = words(artist);
    let artist = without_the(&artist);
    !artist.is_empty()
        && (compact(&words(uploader)).contains(&compact(artist)) || contains_words(candidate_words, artist))
}

/// Lowercase words with punctuation dropped and "&" read as "and":
/// "Don't Stop Me Now!" → "dont stop me now", "Simon & Garfunkel" → "simon and garfunkel"
fn words(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut gap = false;
    for c in text.chars() {
        if c.is_alphanumeric() {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.extend(c.to_lowercase());
        } else if c == '&' {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str("and");
            gap = true;
        } else if !matches!(c, '\'' | '’' | '.') {
            gap = true;
        }
    }
    out
}

fn without_the(words: &str) -> &str {
    words.strip_prefix("the ").unwrap_or(words)
}

fn compact(words: &str) -> String {
    words.replace(' ', "")
}

/// Whether `needle` appears in `haystack` as whole words (both from [`words`])
fn contains_words(haystack: &str, needle: &str) -> bool {
    !needle.is_empty() && format!(" {haystack} ").contains(&format!(" {needle} "))
}

/// Drop bracketed annotations: "I Made It [Official Audio] (feat. X)" → "I Made It  "
fn strip_brackets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0u32;
    for c in text.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn track(id: u64, title: &str, uploader: &str, plays: u64) -> Track {
        serde_json::from_value(json!({
            "id": id, "title": title, "user": { "username": uploader }, "playback_count": plays,
        }))
        .unwrap()
    }

    fn album(id: u64, title: &str, uploader: &str, tracks: u32) -> Album {
        serde_json::from_value(json!({
            "id": id, "title": title, "user": { "username": uploader }, "track_count": tracks,
        }))
        .unwrap()
    }

    fn user(id: u64, username: &str, followers: u32, tracks: u32) -> User {
        serde_json::from_value(json!({
            "id": id, "username": username, "followers_count": followers, "track_count": tracks,
        }))
        .unwrap()
    }

    #[test]
    fn normalises_words() {
        assert_eq!(words("Don't Stop Me Now!"), "dont stop me now");
        assert_eq!(words("Simon & Garfunkel"), "simon and garfunkel");
        assert_eq!(words("  P.O.D. — Youth of the Nation "), "pod youth of the nation");
        assert_eq!(words("Sigur Rós"), "sigur rós");
        assert_eq!(strip_brackets("I Made It [Official Audio] (feat. X)").trim(), "I Made It");
    }

    #[test]
    fn finds_a_label_upload_credited_in_the_title() {
        let tracks = [
            track(1, "I Made It", "Kevin Rudolf", 900),
            track(2, "Beartooth - I Made It [Official Audio]", "Red Bull Records", 50),
        ];
        assert_eq!(best_track(&tracks, "Beartooth", "I Made It").map(|t| t.id), Some(2));
    }

    #[test]
    fn finds_an_album_track_by_title_alone() {
        // An album's tracks are the artist's, whoever uploaded them
        let tracks = [
            track(1, "Phantom Pain", "Red Bull Records", 900),
            track(2, "Fed Up (Live)", "Red Bull Records", 5_000),
            track(3, "Fed Up", "Red Bull Records", 400),
            track(4, "Fed Up (Remix)", "Red Bull Records", 9_000),
        ];
        assert_eq!(best_titled_track(&tracks, "Fed Up").map(|t| t.id), Some(3));
        assert_eq!(best_titled_track(&tracks, "Not On It").map(|t| t.id), None);
    }

    #[test]
    fn skips_covers_remixes_and_other_artists() {
        let tracks = [
            track(1, "I Made It (Beartooth Cover)", "Some Guy", 5_000),
            track(2, "I Made It - Nightcore", "Beartooth Fan", 9_000),
            track(3, "I Made It", "Kevin Rudolf", 900),
        ];
        assert!(best_track(&tracks, "Beartooth", "I Made It").is_none());

        // ...unless a remix was what Claude recommended
        let remix = [track(4, "Midnight City (Eric Prydz Remix)", "M83", 10)];
        assert!(best_track(&remix, "M83", "Midnight City (Eric Prydz Remix)").is_some());
    }

    #[test]
    fn prefers_the_exact_studio_title_then_the_most_played() {
        let tracks = [
            track(1, "I Made It Out", "BEARTOOTH", 10_000),
            track(2, "I Made It (Live in London)", "BEARTOOTH", 5_000),
            track(3, "I Made It", "BEARTOOTH", 100),
            track(4, "I Made It", "BEARTOOTH", 300),
        ];
        assert_eq!(best_track(&tracks, "Beartooth", "I Made It").map(|t| t.id), Some(4));
        // Then a live take of it, then a title that only contains the one asked for
        assert_eq!(best_track(&tracks[..2], "Beartooth", "I Made It").map(|t| t.id), Some(2));
        assert_eq!(best_track(&tracks[..1], "Beartooth", "I Made It").map(|t| t.id), Some(1));
        // A live take that was asked for isn't marked down
        assert_eq!(release_score("I Made It (Live in London)", "BEARTOOTH", "Beartooth", "I Made It (Live in London)"), Some(4));
    }

    #[test]
    fn hyphenated_titles_and_artist_names() {
        let tracks = [track(1, "Anti-Hero - Taylor Swift", "Republic Records", 1), track(2, "Blink-182 - All the Small Things", "blink-182", 1)];
        assert_eq!(best_track(&tracks, "Taylor Swift", "Anti-Hero").map(|t| t.id), Some(1));
        assert_eq!(best_track(&tracks, "blink-182", "All the Small Things").map(|t| t.id), Some(2));
    }

    #[test]
    fn matches_artists_written_differently() {
        let tracks = [track(1, "The Sound of Silence", "Simon & Garfunkel", 1)];
        assert!(best_track(&tracks, "Simon and Garfunkel", "The Sound of Silence").is_some());
        let tracks = [track(1, "Let It Be (Remastered 2009)", "Beatles", 1)];
        assert!(best_track(&tracks, "The Beatles", "Let It Be").is_some());
    }

    #[test]
    fn prefers_the_full_album_over_its_single() {
        let albums = [
            album(1, "Disease", "BEARTOOTH", 1),
            album(2, "Disease (Deluxe Edition)", "BEARTOOTH", 16),
            album(3, "Disease", "Some Other Band", 30),
        ];
        assert_eq!(best_album(&albums, "Beartooth", "Disease").map(|a| a.id), Some(2));
    }

    #[test]
    fn prefers_the_exact_artist_with_the_most_followers() {
        let users = [
            user(1, "Beartooth Fans", 900_000, 40),
            user(2, "beartooth", 50, 0),
            user(3, "BEARTOOTH", 300_000, 60),
            user(4, "Polaris", 1_000_000, 10),
        ];
        assert_eq!(best_artist(&users, "Beartooth").map(|u| u.id), Some(3));
        assert_eq!(best_artist(&users, "The Beartooth").map(|u| u.id), Some(3));
        assert_eq!(best_artist(&users[..1], "Beartooth").map(|u| u.id), Some(1));
        assert!(best_artist(&users, "Wage War").is_none());
    }
}
