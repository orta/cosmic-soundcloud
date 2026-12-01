// SPDX-License-Identifier: MPL-2.0

//! Album helpers for artist pages.
//!
//! SoundCloud often lists the same release several times (re-uploads, deluxe editions,
//! regional versions), so artist pages de-duplicate before showing albums.

use crate::api::Album;
use std::collections::{HashMap, HashSet};

/// Extract a 4-digit year from a date string like "2024-01-15"
pub fn extract_year(date: Option<&str>) -> Option<u32> {
    date?.split('-').next()?.parse().ok()
}

/// De-duplicate albums based on their inline track stubs.
/// Albums sharing the same set of track stub titles are considered duplicates.
/// Prefers more tracks, or the latest release if years differ by more than 2.
pub fn dedup_albums(albums: Vec<Album>) -> Vec<Album> {
    // Build a fingerprint per album from sorted track stub titles
    let mut fingerprints: HashMap<u64, String> = HashMap::new();
    for album in &albums {
        let titles: Vec<String> = album
            .track_stubs
            .iter()
            .filter(|t| t.is_complete())
            .map(|t| t.title.to_lowercase())
            .collect();
        let fp = if titles.is_empty() {
            format!("__unique_{}", album.id)
        } else {
            let mut sorted = titles;
            sorted.sort();
            sorted.join("|")
        };
        fingerprints.insert(album.id, fp);
    }

    // Group albums by fingerprint and pick the best from each group
    let mut groups: HashMap<&str, Vec<&Album>> = HashMap::new();
    for album in &albums {
        let fp = fingerprints.get(&album.id).unwrap();
        groups.entry(fp.as_str()).or_default().push(album);
    }

    let mut winners: HashSet<u64> = HashSet::new();
    for group in groups.values() {
        let best = pick_best_album(group);
        winners.insert(best);
    }

    // Return albums in original order, keeping only winners
    albums.into_iter().filter(|a| winners.contains(&a.id)).collect()
}

/// Given a group of duplicate albums, return the id of the preferred one.
fn pick_best_album(albums: &[&Album]) -> u64 {
    let mut best = albums[0];
    for &album in &albums[1..] {
        let best_year = extract_year(best.release_date.as_deref());
        let album_year = extract_year(album.release_date.as_deref());

        // If years differ by more than 2, prefer the latest
        if let (Some(by), Some(ay)) = (best_year, album_year)
            && (i64::from(ay) - i64::from(by)).unsigned_abs() > 2
        {
            if ay > by {
                best = album;
            }
            continue;
        }

        // Otherwise prefer more tracks
        if album.track_count > best.track_count {
            best = album;
        }
    }
    best.id
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn album(id: u64, track_count: u32, release_date: &str, stub_titles: &[&str]) -> Album {
        let stubs: Vec<_> = stub_titles
            .iter()
            .enumerate()
            .map(|(i, title)| json!({ "id": i, "title": title, "user": { "id": 1, "username": "artist" } }))
            .collect();
        serde_json::from_value(json!({
            "id": id,
            "title": format!("Album {id}"),
            "artwork_url": null,
            "track_count": track_count,
            "release_date": release_date,
            "user": { "id": 1, "username": "artist" },
            "permalink_url": null,
            "set_type": "album",
            "tracks": stubs,
        }))
        .unwrap()
    }

    fn ids(albums: &[Album]) -> Vec<u64> {
        albums.iter().map(|a| a.id).collect()
    }

    #[test]
    fn extracts_year_from_release_date() {
        assert_eq!(extract_year(Some("2024-01-15")), Some(2024));
        assert_eq!(extract_year(Some("not a date")), None);
        assert_eq!(extract_year(None), None);
    }

    #[test]
    fn keeps_the_version_with_more_tracks() {
        let albums = vec![
            album(1, 10, "2020-01-01", &["One", "Two"]),
            album(2, 12, "2021-01-01", &["two", "ONE"]),
        ];
        assert_eq!(ids(&dedup_albums(albums)), vec![2]);
    }

    #[test]
    fn prefers_the_latest_release_when_years_are_far_apart() {
        let albums = vec![
            album(1, 12, "2015-01-01", &["One", "Two"]),
            album(2, 10, "2020-01-01", &["One", "Two"]),
        ];
        assert_eq!(ids(&dedup_albums(albums)), vec![2]);
    }

    #[test]
    fn never_merges_albums_without_complete_track_stubs() {
        let albums = vec![album(1, 5, "2020-01-01", &[]), album(2, 5, "2020-01-01", &[])];
        assert_eq!(ids(&dedup_albums(albums)), vec![1, 2]);
    }

    #[test]
    fn preserves_original_order() {
        let albums = vec![
            album(3, 4, "2019-01-01", &["C"]),
            album(1, 10, "2020-01-01", &["A"]),
            album(2, 8, "2018-01-01", &["B"]),
        ];
        assert_eq!(ids(&dedup_albums(albums)), vec![3, 1, 2]);
    }
}
