// SPDX-License-Identifier: MPL-2.0

use serde::{Deserialize, Serialize};

/// SoundCloud user profile
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct User {
    pub id: u64,
    pub username: String,
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub followers_count: u32,
    #[serde(default)]
    pub followings_count: u32,
    #[serde(default)]
    pub track_count: u32,
    #[serde(default)]
    pub playlist_count: u32,
    pub permalink_url: Option<String>,
}

/// Simplified user info embedded in tracks
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct TrackUser {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub username: String,
    pub avatar_url: Option<String>,
}

/// A track in the feed of the people the user follows
#[derive(Debug, Clone)]
pub struct FeedItem {
    pub track: Track,
    /// Who reposted the track, when it's a repost rather than something they posted
    pub reposted_by: Option<TrackUser>,
}

/// Audio transcoding format
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TranscodingFormat {
    pub protocol: String,
    pub mime_type: String,
}

/// Audio transcoding option
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Transcoding {
    pub url: String,
    pub format: TranscodingFormat,
    /// `hq` (Go+ only), `sq` or `lq`
    #[serde(default)]
    pub quality: Option<String>,
    /// e.g. `aac_160k`, `aac_96k`, `abr_sq`
    #[serde(default)]
    pub preset: Option<String>,
    /// True when this transcoding is only a 30 second preview
    #[serde(default)]
    pub snipped: bool,
}

impl Transcoding {
    /// DRM-protected streams: `cbc-encrypted-hls` is FairPlay, `ctr-encrypted-hls` is
    /// Widevine/PlayReady. Both need a licensed CDM, so only a browser can play them.
    pub fn is_drm(&self) -> bool {
        let protocol = &self.format.protocol;
        protocol.starts_with("ctr-") || protocol.starts_with("cbc-")
    }

    /// Whether we can play this ourselves: unencrypted HLS or progressive, excluding the
    /// adaptive `abr_*` presets, whose stream endpoint 404s.
    fn is_playable(&self) -> bool {
        matches!(self.format.protocol.as_str(), "hls" | "progressive")
            && !self.preset.as_deref().is_some_and(|p| p.starts_with("abr"))
    }

    fn quality_rank(&self) -> u8 {
        match self.quality.as_deref() {
            Some("hq") => 2,
            Some("lq") => 0,
            _ => 1,
        }
    }
}

/// Media container with transcoding options
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Media {
    pub transcodings: Vec<Transcoding>,
}

/// SoundCloud track
/// Note: Playlists may return "stub" tracks with only id - use is_complete() to check
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Track {
    pub id: u64,
    /// Title may be missing for stub tracks in playlists
    #[serde(default)]
    pub title: String,
    /// User may be missing for stub tracks
    #[serde(default)]
    pub user: TrackUser,
    pub artwork_url: Option<String>,
    /// Duration in milliseconds
    #[serde(default)]
    pub duration: u64,
    pub media: Option<Media>,
    pub permalink_url: Option<String>,
    #[serde(default)]
    pub playback_count: u64,
    #[serde(default)]
    pub likes_count: u64,
    /// JWT token for authorizing stream access
    pub track_authorization: Option<String>,
}

impl Track {
    /// Format duration as MM:SS
    pub fn duration_formatted(&self) -> String {
        let total_secs = self.duration / 1000;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        format!("{mins}:{secs:02}")
    }

    /// Check if this is a complete track (not a stub from playlist response)
    /// Stub tracks only have id and need to be fetched separately
    pub fn is_complete(&self) -> bool {
        !self.title.is_empty() && !self.user.username.is_empty()
    }

    fn transcodings(&self) -> &[Transcoding] {
        self.media.as_ref().map_or(&[], |m| m.transcodings.as_slice())
    }

    /// Best transcoding we can play without DRM.
    /// Prefers full tracks over previews, then higher quality, then HLS over progressive.
    pub fn best_transcoding(&self) -> Option<&Transcoding> {
        self.transcodings()
            .iter()
            .filter(|t| t.is_playable())
            .max_by_key(|t| (!t.snipped, t.quality_rank(), t.format.protocol == "hls"))
    }

    /// A DRM-protected transcoding, used when nothing unencrypted is available so the
    /// player can detect the DRM and hand the track off to the browser.
    pub fn drm_transcoding(&self) -> Option<&Transcoding> {
        self.transcodings().iter().find(|t| t.is_drm())
    }

    /// Best FairPlay (`cbc-encrypted-hls`) transcoding, for players that can license it
    /// (AVPlayer on macOS). Same preferences as `best_transcoding`, skipping adaptive presets.
    pub fn fairplay_transcoding(&self) -> Option<&Transcoding> {
        self.transcodings()
            .iter()
            .filter(|t| t.format.protocol == "cbc-encrypted-hls")
            .filter(|t| !t.preset.as_deref().is_some_and(|p| p.starts_with("abr")))
            .max_by_key(|t| (!t.snipped, t.quality_rank()))
    }
}

/// A stream ready to hand to a player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stream {
    /// Unencrypted HLS or progressive audio
    Clear { url: String },
    /// FairPlay-protected HLS. The player requests its key from
    /// [`FAIRPLAY_LICENSE_URL`](super::FAIRPLAY_LICENSE_URL) with `license_token`.
    FairPlay { url: String, license_token: String },
    /// Only DRM this player can't use; the track has to be opened in a browser.
    UnsupportedDrm,
}

/// A liked track item from the API
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LikeItem {
    pub track: Track,
    pub created_at: String,
}

/// Paginated response for likes
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LikesResponse {
    pub collection: Vec<LikeItem>,
    pub next_href: Option<String>,
}

/// Paginated response for tracks (e.g., history)
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TracksResponse {
    pub collection: Vec<Track>,
    pub next_href: Option<String>,
}

/// Playlist/album response with embedded tracks
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PlaylistWithTracks {
    pub id: u64,
    pub title: String,
    pub artwork_url: Option<String>,
    #[serde(default)]
    pub track_count: u32,
    #[serde(default)]
    pub tracks: Vec<Track>,
}

/// SoundCloud album (a type of playlist)
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Album {
    pub id: u64,
    pub title: String,
    pub artwork_url: Option<String>,
    #[serde(default)]
    pub track_count: u32,
    pub release_date: Option<String>,
    pub user: TrackUser,
    pub permalink_url: Option<String>,
    /// Album type from SoundCloud: "album", "ep", "single", "compilation", etc.
    #[serde(default)]
    pub set_type: Option<String>,
    /// Stub tracks returned inline by the albums API (may be incomplete — use `Track::is_complete()`)
    #[serde(default, rename = "tracks")]
    pub track_stubs: Vec<Track>,
}

/// Paginated response for albums
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AlbumsResponse {
    pub collection: Vec<Album>,
    pub next_href: Option<String>,
}

/// Stream URL response
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct StreamUrlResponse {
    pub url: String,
    /// Present for DRM-protected transcodings: authorises a license request for this stream
    #[serde(default, rename = "licenseAuthToken")]
    pub license_auth_token: Option<String>,
}

/// Response from the official API's `GET /tracks/{track_urn}/streams`.
/// Since 31 Dec 2025 this only offers AAC HLS (plus a 30 second MP3 preview).
#[derive(Debug, Clone, Deserialize)]
pub struct OfficialStreams {
    pub hls_aac_160_url: Option<String>,
    pub hls_aac_96_url: Option<String>,
}

/// SoundCloud playlist (for recommendations, user playlists, etc.)
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Playlist {
    pub id: u64,
    pub title: String,
    pub artwork_url: Option<String>,
    #[serde(default)]
    pub track_count: u32,
    #[serde(default)]
    pub likes_count: u64,
    pub user: TrackUser,
    pub permalink_url: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track_with(transcodings: serde_json::Value) -> Track {
        serde_json::from_value(serde_json::json!({
            "id": 1,
            "title": "t",
            "media": { "transcodings": transcodings },
        }))
        .unwrap()
    }

    fn transcoding(protocol: &str, preset: &str, quality: &str) -> serde_json::Value {
        serde_json::json!({
            "url": format!("https://api-v2.soundcloud.com/media/x/{preset}/stream/{protocol}"),
            "preset": preset,
            "quality": quality,
            "snipped": false,
            "format": { "protocol": protocol, "mime_type": "audio/mp4; codecs=\"mp4a.40.2\"" },
        })
    }

    // Shape of a regular public track's transcodings since Dec 2025
    #[test]
    fn picks_best_aac_and_skips_adaptive() {
        let mut abr = transcoding("hls", "abr_sq", "sq");
        abr["format"]["mime_type"] = "audio/mpegurl".into();
        let track = track_with(serde_json::json!([
            abr,
            transcoding("hls", "aac_96k", "lq"),
            transcoding("hls", "aac_160k", "sq"),
        ]));
        let best = track.best_transcoding().unwrap();
        assert_eq!(best.preset.as_deref(), Some("aac_160k"));
    }

    #[test]
    fn prefers_full_track_over_higher_quality_preview() {
        let mut preview = transcoding("hls", "aac_256k", "hq");
        preview["snipped"] = true.into();
        let track = track_with(serde_json::json!([preview, transcoding("hls", "aac_96k", "lq")]));
        assert_eq!(track.best_transcoding().unwrap().preset.as_deref(), Some("aac_96k"));
    }

    // Shape of a label upload: only DRM-protected streams
    #[test]
    fn drm_only_track_has_no_playable_transcoding() {
        let track = track_with(serde_json::json!([
            transcoding("cbc-encrypted-hls", "aac_160k", "sq"),
            transcoding("ctr-encrypted-hls", "aac_160k", "sq"),
        ]));
        assert!(track.best_transcoding().is_none());
        assert!(track.drm_transcoding().is_some_and(Transcoding::is_drm));
    }

    // Shape of "I Made It" (BEARTOOTH), a DRM-only label upload
    #[test]
    fn fairplay_picks_best_cbc_stream_and_skips_adaptive() {
        let mut abr = transcoding("cbc-encrypted-hls", "abr_hq", "hq");
        abr["format"]["mime_type"] = "audio/mpegurl".into();
        let track = track_with(serde_json::json!([
            transcoding("ctr-encrypted-hls", "aac_256k", "hq"),
            abr,
            transcoding("cbc-encrypted-hls", "aac_96k", "lq"),
            transcoding("cbc-encrypted-hls", "aac_160k", "sq"),
        ]));
        let fairplay = track.fairplay_transcoding().unwrap();
        assert_eq!(fairplay.format.protocol, "cbc-encrypted-hls");
        assert_eq!(fairplay.preset.as_deref(), Some("aac_160k"));
    }

    #[test]
    fn widevine_only_track_has_no_fairplay_stream() {
        let track = track_with(serde_json::json!([transcoding("ctr-encrypted-hls", "aac_160k", "sq")]));
        assert!(track.fairplay_transcoding().is_none());
    }

    #[test]
    fn stream_response_keeps_the_license_token() {
        let response: StreamUrlResponse =
            serde_json::from_str(r#"{"url":"https://example.com/a.m3u8","licenseAuthToken":"abc"}"#).unwrap();
        assert_eq!(response.license_auth_token.as_deref(), Some("abc"));
        let clear: StreamUrlResponse = serde_json::from_str(r#"{"url":"https://example.com/a.m3u8"}"#).unwrap();
        assert_eq!(clear.license_auth_token, None);
    }
}
