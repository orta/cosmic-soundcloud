// SPDX-License-Identifier: MPL-2.0

use reqwest::{Client, Method, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::fmt;
use std::sync::Arc;

use super::session::{Session, SessionListener, SessionTokens};

use super::types::{
    Album, AlbumsResponse, FeedItem, LikesResponse, OfficialStreams, Playlist, Stream, StreamUrlResponse, Track,
    TrackUser, Transcoding, TracksResponse, User,
};

const SOUNDCLOUD_API_V2: &str = "https://api-v2.soundcloud.com";
/// The official public API, which serves unencrypted AAC HLS to third-party players
const SOUNDCLOUD_API: &str = "https://api.soundcloud.com";
const DEFAULT_CLIENT_ID: &str = "FPh1fGfGpygQyivIKoNCi4d6d490BOvt";

/// SoundCloud's FairPlay license server, as used by soundcloud.com's own player.
///
/// `GET` returns the application certificate. The license is a `POST` to
/// `?license_token=<Stream::FairPlay license_token>` with the body
/// `spc=<base64 SPC>&assetId=<host of the playlist's skd:// key URI>`, and comes back
/// as base64 text.
pub const FAIRPLAY_LICENSE_URL: &str = "https://license.media-streaming.soundcloud.cloud/playback/fairplay";

/// Debug: print all available transcodings
fn log_transcodings(track: &Track) {
    if let Some(media) = &track.media {
        eprintln!("Available transcodings for '{}':", track.title);
        for t in &media.transcodings {
            eprintln!(
                "  - protocol: {}, preset: {:?}, quality: {:?}, snipped: {}",
                t.format.protocol, t.preset, t.quality, t.snipped
            );
        }
    }
}

/// The track in a play-history entry. Entries are `{"played_at": …, "track": {…}}`, and
/// `track` is null once a track is deleted or made private. Bare tracks are accepted too.
/// An entry that can't be read is skipped (and logged) rather than failing the whole page.
fn history_track(entry: serde_json::Value) -> Option<Track> {
    let track = match entry {
        serde_json::Value::Object(mut fields) if fields.contains_key("track") => fields.remove("track")?,
        other => other,
    };
    if track.is_null() {
        return None;
    }
    match serde_json::from_value(track) {
        Ok(track) => Some(track),
        Err(e) => {
            eprintln!("[api] Skipping a play-history entry that couldn't be read: {e}");
            None
        }
    }
}

/// Read an entry of the feed. Playlists and albums are left out, as are tracks that
/// can't be read.
fn feed_item(entry: serde_json::Value) -> Option<FeedItem> {
    #[derive(Deserialize)]
    struct Entry {
        #[serde(rename = "type")]
        kind: String,
        track: Option<serde_json::Value>,
        /// Who posted or reposted it
        user: Option<TrackUser>,
    }

    let entry: Entry = serde_json::from_value(entry).ok()?;
    let reposted_by = match entry.kind.as_str() {
        "track" => None,
        "track-repost" => entry.user,
        _ => return None,
    };
    match serde_json::from_value(entry.track?) {
        Ok(track) => Some(FeedItem { track, reposted_by }),
        Err(e) => {
            eprintln!("[api] Skipping a feed entry that couldn't be read: {e}");
            None
        }
    }
}

/// SoundCloud API error
#[derive(Debug)]
pub enum ApiError {
    Http(reqwest::Error),
    Json(String),
    NoStreamUrl,
    Unauthorized,
    NotFound,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(e) => write!(f, "HTTP error: {e}"),
            Self::Json(e) => write!(f, "JSON parse error: {e}"),
            Self::NoStreamUrl => write!(f, "No stream URL available"),
            Self::Unauthorized => write!(f, "Unauthorized - invalid or expired token"),
            Self::NotFound => write!(f, "Resource not found"),
        }
    }
}

impl std::error::Error for ApiError {}

impl From<reqwest::Error> for ApiError {
    fn from(err: reqwest::Error) -> Self {
        Self::Http(err)
    }
}

/// SoundCloud API client. Clones share one sign-in.
#[derive(Clone)]
pub struct SoundCloudClient {
    http: Client,
    session: Arc<Session>,
    client_id: String,
    api_base: String,
}

impl SoundCloudClient {
    /// Create a client from an access token alone. soundcloud.com's tokens stop working a
    /// day after they're issued: use [`Self::with_refresh_token`] to keep them going.
    pub fn new(oauth_token: impl Into<String>) -> Self {
        Self::with_session(SessionTokens::new(&oauth_token.into(), None), None)
    }

    /// Create a client that renews its access token before it expires, using
    /// `refresh_token` (soundcloud.com's `oauth_refresh_token` cookie). `listener` hears about
    /// each renewal, so it can save the new tokens, and about the sign-in no longer being
    /// accepted.
    pub fn with_refresh_token(
        oauth_token: &str,
        refresh_token: Option<&str>,
        listener: impl SessionListener + 'static,
    ) -> Self {
        Self::with_session(SessionTokens::new(oauth_token, refresh_token), Some(Box::new(listener)))
    }

    fn with_session(tokens: SessionTokens, listener: Option<Box<dyn SessionListener>>) -> Self {
        Self {
            http: Client::new(),
            session: Arc::new(Session::new(tokens, listener)),
            client_id: DEFAULT_CLIENT_ID.to_string(),
            api_base: SOUNDCLOUD_API_V2.to_string(),
        }
    }

    /// The tokens in use now. Renewing replaces the ones the client was created with.
    #[must_use]
    pub fn session_tokens(&self) -> SessionTokens {
        self.session.tokens()
    }

    /// Send requests to a test server instead of SoundCloud
    #[cfg(test)]
    pub(crate) fn with_api_base(mut self, api_base: String) -> Self {
        self.api_base = api_base;
        self
    }

    /// The Authorization header, renewing the access token first if it's about to expire
    async fn auth_header(&self) -> Result<String, ApiError> {
        self.session.authorization(&self.http, &self.client_id).await
    }

    /// api-v2 turned the token down (a 401), so the sign-in is over
    fn rejected(&self) -> ApiError {
        self.session.reject();
        ApiError::Unauthorized
    }

    /// GET an api-v2 URL with the sign-in, and parse the JSON it returns
    async fn get_json<T: DeserializeOwned>(&self, url: &str) -> Result<T, ApiError> {
        let response = self
            .http
            .get(url)
            .header("Authorization", self.auth_header().await?)
            .send()
            .await?;
        match response.status() {
            StatusCode::UNAUTHORIZED => Err(self.rejected()),
            StatusCode::NOT_FOUND => Err(ApiError::NotFound),
            _ => Ok(response.error_for_status()?.json().await?),
        }
    }

    /// Send an api-v2 request that changes something, without a body, and check it worked
    async fn send(&self, method: Method, endpoint: &str) -> Result<(), ApiError> {
        let response = self
            .http
            .request(method, self.url_with_client_id(endpoint))
            .header("Authorization", self.auth_header().await?)
            // As a browser does: some servers turn down a PUT that says nothing of its length
            .header(reqwest::header::CONTENT_LENGTH, 0)
            .send()
            .await?;
        match response.status() {
            StatusCode::UNAUTHORIZED => Err(self.rejected()),
            StatusCode::NOT_FOUND => Err(ApiError::NotFound),
            _ => {
                response.error_for_status()?;
                Ok(())
            }
        }
    }

    /// One page of a list: the first from `endpoint`, later ones from the `next_href` the
    /// previous page gave. `endpoint` should ask for `linked_partitioning=1`.
    async fn get_page<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        next_href: Option<&str>,
    ) -> Result<(Vec<T>, Option<String>), ApiError> {
        #[derive(Deserialize)]
        struct Page<T> {
            collection: Vec<T>,
            next_href: Option<String>,
        }
        let url = next_href.map_or_else(|| self.url_with_client_id(endpoint), str::to_string);
        let page: Page<T> = self.get_json(&url).await?;
        Ok((page.collection, page.next_href))
    }

    /// Build URL with client_id parameter
    fn url_with_client_id(&self, endpoint: &str) -> String {
        let separator = if endpoint.contains('?') { '&' } else { '?' };
        format!(
            "{}{endpoint}{separator}client_id={}",
            self.api_base, self.client_id
        )
    }

    /// Get authenticated user profile
    pub async fn get_me(&self) -> Result<User, ApiError> {
        let url = self.url_with_client_id("/me");
        let response = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header().await?)
            .send()
            .await?;

        if response.status() == 401 {
            return Err(self.rejected());
        }

        Ok(response.json().await?)
    }

    /// Get user's liked tracks
    pub async fn get_user_likes(
        &self,
        user_id: u64,
        next_href: Option<&str>,
    ) -> Result<(Vec<Track>, Option<String>), ApiError> {
        let url = match next_href {
            Some(href) => href.to_string(),
            None => self.url_with_client_id(&format!(
                "/users/{user_id}/track_likes?limit=24&linked_partitioning=1"
            )),
        };

        let response = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header().await?)
            .send()
            .await?;

        if response.status() == 401 {
            return Err(self.rejected());
        }

        let likes: LikesResponse = response.json().await?;
        let tracks = likes.collection.into_iter().map(|item| item.track).collect();
        Ok((tracks, likes.next_href))
    }

    /// Like a track: add it to the likes of `user_id`, the signed-in user. api-v2 has no
    /// `/me/` path for this, which is how soundcloud.com does it.
    pub async fn like_track(&self, user_id: u64, track_id: u64) -> Result<(), ApiError> {
        self.send(Method::PUT, &format!("/users/{user_id}/track_likes/{track_id}")).await
    }

    /// Unlike a track: take it out of the likes of `user_id`, the signed-in user.
    pub async fn unlike_track(&self, user_id: u64, track_id: u64) -> Result<(), ApiError> {
        self.send(Method::DELETE, &format!("/users/{user_id}/track_likes/{track_id}")).await
    }

    /// Get user's listening history
    pub async fn get_history(
        &self,
        next_href: Option<&str>,
    ) -> Result<(Vec<Track>, Option<String>), ApiError> {
        let (entries, next_href) = self
            .get_page::<serde_json::Value>("/me/play-history/tracks?limit=25&linked_partitioning=1", next_href)
            .await?;
        Ok((entries.into_iter().filter_map(history_track).collect(), next_href))
    }

    /// The feed (api-v2 calls it the stream): tracks that the people the user follows posted
    /// or reposted, newest first
    pub async fn get_feed(&self, next_href: Option<&str>) -> Result<(Vec<FeedItem>, Option<String>), ApiError> {
        let (entries, next_href) = self
            .get_page::<serde_json::Value>("/stream?limit=25&linked_partitioning=1", next_href)
            .await?;
        Ok((entries.into_iter().filter_map(feed_item).collect(), next_href))
    }

    /// The people a user follows, most recently followed first
    pub async fn get_followings(
        &self,
        user_id: u64,
        next_href: Option<&str>,
    ) -> Result<(Vec<User>, Option<String>), ApiError> {
        self.get_page(&format!("/users/{user_id}/followings?limit=50&linked_partitioning=1"), next_href)
            .await
    }

    /// Get any user's profile by ID
    pub async fn get_user(&self, user_id: u64) -> Result<User, ApiError> {
        let url = self.url_with_client_id(&format!("/users/{user_id}"));
        let response = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header().await?)
            .send()
            .await?;

        if response.status() == 401 {
            return Err(self.rejected());
        }
        if response.status() == 404 {
            return Err(ApiError::NotFound);
        }

        Ok(response.json().await?)
    }

    /// Get a user's albums
    pub async fn get_user_albums(&self, user_id: u64) -> Result<Vec<Album>, ApiError> {
        let url = self.url_with_client_id(&format!(
            "/users/{user_id}/albums?limit=50&linked_partitioning=1"
        ));

        let response = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header().await?)
            .send()
            .await?;

        if response.status() == 401 {
            return Err(self.rejected());
        }

        let albums: AlbumsResponse = response.json().await?;
        Ok(albums.collection)
    }

    /// Get a user's uploaded tracks
    pub async fn get_user_tracks(
        &self,
        user_id: u64,
        next_href: Option<&str>,
    ) -> Result<(Vec<Track>, Option<String>), ApiError> {
        let url = match next_href {
            Some(href) => href.to_string(),
            None => self.url_with_client_id(&format!(
                "/users/{user_id}/tracks?limit=24&linked_partitioning=1"
            )),
        };

        let response = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header().await?)
            .send()
            .await?;

        if response.status() == 401 {
            return Err(self.rejected());
        }

        let tracks: TracksResponse = response.json().await?;
        Ok((tracks.collection, tracks.next_href))
    }

    /// A user's most played tracks, as on the "Popular tracks" list of their profile
    pub async fn get_user_top_tracks(&self, user_id: u64) -> Result<Vec<Track>, ApiError> {
        let (tracks, _) = self
            .get_page(&format!("/users/{user_id}/toptracks?limit=10&linked_partitioning=1"), None)
            .await?;
        Ok(tracks)
    }

    /// Fetch full track details for multiple track IDs in batches
    pub async fn get_tracks_by_ids(&self, ids: &[u64]) -> Result<Vec<Track>, ApiError> {
        let mut all_tracks = Vec::with_capacity(ids.len());

        for chunk in ids.chunks(50) {
            let ids_param: String = chunk
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let url = self.url_with_client_id(&format!("/tracks?ids={ids_param}"));

            let response = self
                .http
                .get(&url)
                .header("Authorization", self.auth_header().await?)
                .send()
                .await?;

            if response.status() == 401 {
                return Err(self.rejected());
            }

            let tracks: Vec<Track> = response.json().await?;
            all_tracks.extend(tracks);
        }

        Ok(all_tracks)
    }

    /// Get tracks from a playlist/album
    pub async fn get_playlist_tracks(&self, playlist_id: u64) -> Result<Vec<Track>, ApiError> {
        let url = self.url_with_client_id(&format!("/playlists/{playlist_id}"));
        eprintln!("[api] Fetching playlist tracks from: {url}");

        let response = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header().await?)
            .send()
            .await?;

        if response.status() == 401 {
            return Err(self.rejected());
        }
        if response.status() == 404 {
            return Err(ApiError::NotFound);
        }

        let text = response.text().await?;
        let playlist: super::types::PlaylistWithTracks = serde_json::from_str(&text)
            .map_err(|e| {
                eprintln!("[api] JSON parse error: {e}");
                ApiError::Json(e.to_string())
            })?;

        // Separate complete and stub tracks, preserving original order
        let mut complete_by_id: std::collections::HashMap<u64, Track> = std::collections::HashMap::new();
        let mut stub_ids: Vec<u64> = Vec::new();
        let track_order: Vec<u64> = playlist.tracks.iter().map(|t| t.id).collect();

        for track in playlist.tracks {
            if track.is_complete() {
                complete_by_id.insert(track.id, track);
            } else {
                stub_ids.push(track.id);
            }
        }

        eprintln!(
            "[api] Playlist has {} complete, {} stub tracks (out of {} total)",
            complete_by_id.len(),
            stub_ids.len(),
            playlist.track_count
        );

        // Fetch full data for stub tracks
        if !stub_ids.is_empty() {
            match self.get_tracks_by_ids(&stub_ids).await {
                Ok(resolved) => {
                    for track in resolved {
                        complete_by_id.insert(track.id, track);
                    }
                }
                Err(e) => {
                    eprintln!("[api] Failed to resolve stub tracks: {e}");
                }
            }
        }

        // Reassemble in original order
        let tracks: Vec<Track> = track_order
            .into_iter()
            .filter_map(|id| complete_by_id.remove(&id))
            .collect();

        eprintln!("[api] Returning {} tracks", tracks.len());
        Ok(tracks)
    }

    /// Search for users/artists
    pub async fn search_users(
        &self,
        query: &str,
        next_href: Option<&str>,
    ) -> Result<(Vec<User>, Option<String>), ApiError> {
        let query = urlencoding::encode(query);
        self.get_page(&format!("/search/users?q={query}&limit=24&linked_partitioning=1"), next_href)
            .await
    }

    /// Search for tracks
    pub async fn search_tracks(
        &self,
        query: &str,
        next_href: Option<&str>,
    ) -> Result<(Vec<Track>, Option<String>), ApiError> {
        let query = urlencoding::encode(query);
        self.get_page(&format!("/search/tracks?q={query}&limit=24&linked_partitioning=1"), next_href)
            .await
    }

    /// Search for albums, EPs and singles
    pub async fn search_albums(
        &self,
        query: &str,
        next_href: Option<&str>,
    ) -> Result<(Vec<Album>, Option<String>), ApiError> {
        let query = urlencoding::encode(query);
        self.get_page(&format!("/search/albums?q={query}&limit=24&linked_partitioning=1"), next_href)
            .await
    }

    /// The tracks SoundCloud suggests after this one, as on its "Related tracks" list
    pub async fn get_related_tracks(&self, track_id: u64) -> Result<Vec<Track>, ApiError> {
        let (tracks, _) = self
            .get_page(&format!("/tracks/{track_id}/related?limit=20&linked_partitioning=1"), None)
            .await?;
        Ok(tracks)
    }

    /// Get recommended/featured playlists (uses the mixed selections endpoint)
    pub async fn get_recommendations(&self) -> Result<Vec<Playlist>, ApiError> {
        // Use the discover/sets endpoint which returns curated playlists
        let url = self.url_with_client_id("/mixed-selections?limit=10");

        let response = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header().await?)
            .send()
            .await?;

        if response.status() == 401 {
            return Err(self.rejected());
        }

        // The mixed-selections endpoint returns a different structure
        // with "collection" containing selection items that have playlists
        let text = response.text().await?;

        // Parse the mixed selections response
        #[derive(serde::Deserialize)]
        struct MixedSelectionsResponse {
            collection: Vec<MixedSelection>,
        }

        #[derive(serde::Deserialize)]
        struct MixedSelection {
            items: Option<MixedItems>,
        }

        #[derive(serde::Deserialize)]
        struct MixedItems {
            collection: Vec<MixedItem>,
        }

        #[derive(serde::Deserialize)]
        #[serde(tag = "kind")]
        enum MixedItem {
            #[serde(rename = "playlist")]
            Playlist(Playlist),
            #[serde(other)]
            Other,
        }

        let selections: MixedSelectionsResponse = serde_json::from_str(&text)
            .map_err(|e| ApiError::Json(e.to_string()))?;

        // Extract playlists from selections
        let playlists: Vec<Playlist> = selections
            .collection
            .into_iter()
            .filter_map(|s| s.items)
            .flat_map(|items| items.collection)
            .filter_map(|item| match item {
                MixedItem::Playlist(p) => Some(p),
                MixedItem::Other => None,
            })
            .take(20)
            .collect();

        Ok(playlists)
    }

    /// Get the actual stream URL for a track
    pub async fn get_stream_url(&self, track: &Track) -> Result<String, ApiError> {
        log_transcodings(track);

        if let Some(transcoding) = track.best_transcoding() {
            eprintln!("Selected transcoding: {} {:?}", transcoding.format.protocol, transcoding.preset);
            return Ok(self.resolve_transcoding(track, transcoding).await?.url);
        }

        let drm = track.drm_transcoding().ok_or(ApiError::NoStreamUrl)?;

        // api-v2 only offers DRM streams for this track (common for label uploads).
        // The official API serves AAC HLS to third-party players, so try that first.
        match self.get_official_stream_url(track.id).await {
            Ok(url) => {
                eprintln!("Using official API stream for '{}'", track.title);
                return Ok(url);
            }
            Err(e) => eprintln!("Official API stream lookup failed for '{}': {e}", track.title),
        }

        // Hand back the DRM stream: the player detects the encryption and opens the browser
        Ok(self.resolve_transcoding(track, drm).await?.url)
    }

    /// Resolve the best stream this player can use.
    ///
    /// Prefers unencrypted audio. Players that can license FairPlay (`fairplay: true`, i.e.
    /// AVPlayer on macOS) get the FairPlay stream of a DRM-only track, as soundcloud.com does
    /// in Safari. Otherwise the official API is tried for an unencrypted copy, and failing
    /// that the track is reported as [`Stream::UnsupportedDrm`].
    pub async fn get_stream(&self, track: &Track, fairplay: bool) -> Result<Stream, ApiError> {
        log_transcodings(track);

        if let Some(transcoding) = track.best_transcoding() {
            eprintln!("Selected transcoding: {} {:?}", transcoding.format.protocol, transcoding.preset);
            let url = self.resolve_transcoding(track, transcoding).await?.url;
            return Ok(Stream::Clear { url });
        }

        if fairplay && let Some(transcoding) = track.fairplay_transcoding() {
            eprintln!("Selected FairPlay transcoding: {:?}", transcoding.preset);
            let resolved = self.resolve_transcoding(track, transcoding).await?;
            let license_token = resolved
                .license_auth_token
                .filter(|token| !token.is_empty())
                .ok_or(ApiError::NoStreamUrl)?;
            return Ok(Stream::FairPlay { url: resolved.url, license_token });
        }

        if track.drm_transcoding().is_none() {
            return Err(ApiError::NoStreamUrl);
        }
        match self.get_official_stream_url(track.id).await {
            Ok(url) => {
                eprintln!("Using official API stream for '{}'", track.title);
                Ok(Stream::Clear { url })
            }
            Err(e) => {
                eprintln!("Official API stream lookup failed for '{}': {e}", track.title);
                Ok(Stream::UnsupportedDrm)
            }
        }
    }

    /// Exchange an api-v2 transcoding for its playable (signed) stream URL, plus the
    /// license token when the stream is DRM-protected
    async fn resolve_transcoding(&self, track: &Track, transcoding: &Transcoding) -> Result<StreamUrlResponse, ApiError> {
        let track_auth = track
            .track_authorization
            .as_ref()
            .ok_or(ApiError::NoStreamUrl)?;

        let url = format!(
            "{}?client_id={}&track_authorization={}",
            transcoding.url, self.client_id, track_auth
        );

        let response = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header().await?)
            .send()
            .await?
            .error_for_status()?;

        let text = response.text().await?;
        serde_json::from_str(&text).map_err(|e| ApiError::Json(e.to_string()))
    }

    /// Look up a track's streams through the official public API.
    ///
    /// This sends the same token as everything else. A token copied from soundcloud.com
    /// may not be accepted here (that is unverified), so callers treat failure as normal.
    async fn get_official_stream_url(&self, track_id: u64) -> Result<String, ApiError> {
        let url = format!("{SOUNDCLOUD_API}/tracks/soundcloud:tracks:{track_id}/streams");

        let response = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header().await?)
            .header("Accept", "application/json; charset=utf-8")
            .send()
            .await?;

        match response.status() {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(ApiError::Unauthorized),
            StatusCode::NOT_FOUND => return Err(ApiError::NotFound),
            _ => {}
        }

        let streams: OfficialStreams = response.error_for_status()?.json().await?;
        streams
            .hls_aac_160_url
            .or(streams.hls_aac_96_url)
            .ok_or(ApiError::NoStreamUrl)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::session::tests::{Recorder, jwt};
    use crate::api::test_server::{serve, serve_requests};

    async fn client(responses: Vec<(u16, String)>) -> (SoundCloudClient, Arc<Recorder>) {
        let (base_url, _) = serve(responses).await;
        let recorder = Arc::new(Recorder::default());
        let mut client = SoundCloudClient::with_refresh_token(&jwt(3600), Some("r1"), recorder.clone());
        client.api_base = base_url;
        (client, recorder)
    }

    #[tokio::test]
    async fn a_401_ends_the_sign_in_once() {
        let unauthorized = (401, r#"{"error":"unauthorized"}"#.to_string());
        let (client, recorder) = client(vec![unauthorized.clone(), unauthorized]).await;

        assert!(matches!(client.get_me().await, Err(ApiError::Unauthorized)));
        assert!(matches!(client.get_user_likes(1, None).await, Err(ApiError::Unauthorized)));
        assert_eq!(recorder.rejections(), 1);
    }

    #[tokio::test]
    async fn likes_and_unlikes_through_the_users_track_likes() {
        let (base_url, requests) = serve_requests(vec![(200, "{}".into()), (200, "{}".into())]).await;
        let mut client = SoundCloudClient::new(jwt(3600));
        client.api_base = base_url;

        client.like_track(7, 42).await.unwrap();
        client.unlike_track(7, 42).await.unwrap();
        let requests = requests.lock().unwrap();
        assert!(requests[0].starts_with("PUT /users/7/track_likes/42?client_id="), "{}", requests[0]);
        assert!(requests[1].starts_with("DELETE /users/7/track_likes/42?client_id="), "{}", requests[1]);
    }

    #[tokio::test]
    async fn a_like_that_fails_says_so() {
        let (client, recorder) = client(vec![
            (404, r#"{"error":"not found"}"#.to_string()),
            (403, r#"{"error":"forbidden"}"#.to_string()),
            (401, r#"{"error":"unauthorized"}"#.to_string()),
        ])
        .await;

        assert!(matches!(client.like_track(7, 42).await, Err(ApiError::NotFound)));
        assert!(matches!(client.like_track(7, 42).await, Err(ApiError::Http(_))));
        assert!(matches!(client.unlike_track(7, 42).await, Err(ApiError::Unauthorized)));
        assert_eq!(recorder.rejections(), 1);
    }

    #[tokio::test]
    async fn pages_through_search_results() {
        let (base_url, _) = serve(vec![
            (200, r#"{"collection":[{"id":1,"title":"One"}],"next_href":"NEXT"}"#.to_string()),
            (200, r#"{"collection":[{"id":2,"title":"Two"}],"next_href":null}"#.to_string()),
        ])
        .await;
        let mut client = SoundCloudClient::new(jwt(3600));
        client.api_base = base_url.clone();

        let (first, next) = client.search_tracks("a b", None).await.unwrap();
        assert_eq!((first[0].id, next.as_deref()), (1, Some("NEXT")));
        // The next page comes from the href SoundCloud gave, as is
        let next = format!("{base_url}/search/tracks?offset=1");
        let (second, next) = client.search_tracks("a b", Some(&next)).await.unwrap();
        assert_eq!((second[0].id, next), (2, None));
    }

    #[tokio::test]
    async fn reads_play_history_entries_and_skips_missing_tracks() {
        let history = serde_json::json!({
            "collection": [
                { "played_at": 1_733_000_000_000_u64, "track_id": 1, "track": { "id": 1, "title": "One" } },
                // Deleted since it was played
                { "played_at": 1_733_000_000_000_u64, "track_id": 2, "track": null },
                // Not a track at all
                { "played_at": 1_733_000_000_000_u64, "track": { "title": "No ID" } },
                { "id": 3, "title": "Bare" },
            ],
            "next_href": "NEXT",
        });
        let (base_url, _) = serve(vec![(200, history.to_string())]).await;
        let client = SoundCloudClient::new(jwt(3600)).with_api_base(base_url);

        let (tracks, next) = client.get_history(None).await.unwrap();
        assert_eq!(tracks.iter().map(|t| t.id).collect::<Vec<_>>(), vec![1, 3]);
        assert_eq!(next.as_deref(), Some("NEXT"));
    }

    #[tokio::test]
    async fn reads_tracks_and_reposts_from_the_feed() {
        let feed = serde_json::json!({
            "collection": [
                { "type": "track", "user": { "id": 10, "username": "Artist" }, "track": { "id": 1, "title": "Posted" } },
                { "type": "track-repost", "user": { "id": 20, "username": "Friend" }, "track": { "id": 2, "title": "Reposted" } },
                { "type": "playlist", "user": { "id": 10, "username": "Artist" }, "playlist": { "id": 3, "title": "An Album" } },
                { "type": "track", "user": { "id": 10, "username": "Artist" }, "track": null },
            ],
            "next_href": "NEXT",
        });
        let (base_url, _) = serve(vec![(200, feed.to_string())]).await;
        let client = SoundCloudClient::new(jwt(3600)).with_api_base(base_url);

        let (items, next) = client.get_feed(None).await.unwrap();
        let read: Vec<_> = items
            .iter()
            .map(|item| (item.track.id, item.reposted_by.as_ref().map(|user| user.username.as_str())))
            .collect();
        assert_eq!(read, vec![(1, None), (2, Some("Friend"))]);
        assert_eq!(next.as_deref(), Some("NEXT"));
    }

    #[tokio::test]
    async fn reads_a_users_top_tracks() {
        let top = serde_json::json!({
            "collection": [
                { "id": 1, "title": "Hit", "playback_count": 900 },
                { "id": 2, "title": "Also Big", "playback_count": 500 },
            ],
            "next_href": "NEXT",
        });
        let (base_url, _) = serve(vec![(200, top.to_string())]).await;
        let client = SoundCloudClient::new(jwt(3600)).with_api_base(base_url);

        let tracks = client.get_user_top_tracks(7).await.unwrap();
        let read: Vec<_> = tracks.iter().map(|t| (t.id, t.playback_count)).collect();
        assert_eq!(read, vec![(1, 900), (2, 500)]);
    }

    #[tokio::test]
    async fn other_failures_leave_the_sign_in_alone() {
        let (client, recorder) = client(vec![(404, "{}".to_string())]).await;

        assert!(matches!(client.get_user(1).await, Err(ApiError::NotFound)));
        assert_eq!(recorder.rejections(), 0);
    }
}
