// SPDX-License-Identifier: MPL-2.0

//! UniFFI bindings exposing `soundcloud-core` to Swift.
//!
//! The records here mirror the core types field-for-field so that `soundcloud-core` itself
//! needs no FFI dependency. Swift sees them as plain value types (`Track`, `User`, ...),
//! [`SoundCloudClient`] as a class with `async throws` methods, [`PlaybackController`]
//! as a class that reports back through the [`PlayerObserver`] protocol, and
//! [`ClaudeQuestion`] and [`ArtistAboutQuestion`] as cancellable requests to `claude -p`.
//!
//! Everything asynchronous runs on one shared Tokio runtime (reqwest needs a Tokio reactor);
//! Swift awaits the results from its own executor.

// The consumers are Swift: errors are documented once on `CoreError`, and `#[must_use]`
// doesn't cross the FFI boundary.
#![allow(clippy::missing_errors_doc, clippy::must_use_candidate)]

use soundcloud_core as sc;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, LazyLock};
use tokio::runtime::Runtime;
use tokio::sync::{mpsc, watch};

uniffi::setup_scaffolding!();

static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("soundcloud-core")
        .enable_all()
        .build()
        .expect("failed to start the Tokio runtime")
});

/// Run `future` on the shared runtime. The returned future can be awaited from any executor.
async fn on_runtime<T: Send + 'static>(
    future: impl Future<Output = Result<T, CoreError>> + Send + 'static,
) -> Result<T, CoreError> {
    RUNTIME
        .spawn(future)
        .await
        .map_err(|e| CoreError::Internal { message: e.to_string() })?
}

// === Errors ===

/// Exporting `Display` gives the Swift enum a `description`; together with the conformance
/// in macos/Sources/SoundCloudCore/CoreError+Description.swift, `localizedDescription`
/// shows these messages.
#[derive(Debug, uniffi::Error)]
#[uniffi::export(Display)]
pub enum CoreError {
    /// The sign-in was rejected or has expired
    Unauthorized,
    NotFound,
    /// The request didn't complete (offline, timeout, server error)
    Network { message: String },
    /// SoundCloud answered with something we couldn't parse
    Decode { message: String },
    /// The track has no playable stream
    NoStream,
    /// Asking Claude failed (not installed, not signed in, a bad answer, ...)
    Claude { message: String },
    /// Signing in to Rocksky failed
    Rocksky { message: String },
    /// The request was cancelled
    Cancelled,
    Internal { message: String },
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthorized => write!(f, "SoundCloud rejected the sign-in. It may have expired."),
            Self::NotFound => write!(f, "Not found on SoundCloud."),
            Self::Network { message } => write!(f, "Couldn't reach SoundCloud: {message}"),
            Self::Decode { message } => write!(f, "Unexpected response from SoundCloud: {message}"),
            Self::NoStream => write!(f, "This track has no playable stream."),
            Self::Claude { message } | Self::Rocksky { message } => write!(f, "{message}"),
            Self::Cancelled => write!(f, "Cancelled."),
            Self::Internal { message } => write!(f, "Internal error: {message}"),
        }
    }
}

impl std::error::Error for CoreError {}

impl From<sc::api::ApiError> for CoreError {
    fn from(error: sc::api::ApiError) -> Self {
        use sc::api::ApiError;
        match error {
            ApiError::Http(e) if e.is_decode() => Self::Decode { message: e.to_string() },
            ApiError::Http(e) => Self::Network { message: e.to_string() },
            ApiError::Json(message) => Self::Decode { message },
            ApiError::NoStreamUrl => Self::NoStream,
            ApiError::Unauthorized => Self::Unauthorized,
            ApiError::NotFound => Self::NotFound,
        }
    }
}

impl From<sc::claude::ClaudeError> for CoreError {
    fn from(error: sc::claude::ClaudeError) -> Self {
        Self::Claude { message: error.to_string() }
    }
}

impl From<sc::rocksky::LoginError> for CoreError {
    fn from(error: sc::rocksky::LoginError) -> Self {
        Self::Rocksky { message: error.to_string() }
    }
}

// === Records ===

#[derive(Debug, Clone, uniffi::Record)]
pub struct TrackUser {
    pub id: u64,
    pub username: String,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct TranscodingFormat {
    pub protocol: String,
    pub mime_type: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Transcoding {
    pub url: String,
    pub format: TranscodingFormat,
    /// "hq" (Go+ only), "sq" or "lq"
    pub quality: Option<String>,
    /// e.g. "aac_160k"
    pub preset: Option<String>,
    /// Only a 30 second preview
    pub snipped: bool,
}

/// A SoundCloud track.
///
/// `transcodings` and `track_authorization` are only needed to stream it: pass tracks back
/// to [`PlaybackController::play_queue`] as you received them.
#[derive(Debug, Clone, uniffi::Record)]
pub struct Track {
    pub id: u64,
    pub title: String,
    pub user: TrackUser,
    pub artwork_url: Option<String>,
    pub duration_ms: u64,
    pub permalink_url: Option<String>,
    pub playback_count: u64,
    pub likes_count: u64,
    pub transcodings: Vec<Transcoding>,
    pub track_authorization: Option<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct User {
    pub id: u64,
    pub username: String,
    pub avatar_url: Option<String>,
    pub followers_count: u32,
    pub followings_count: u32,
    pub track_count: u32,
    pub playlist_count: u32,
    pub permalink_url: Option<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Album {
    pub id: u64,
    pub title: String,
    pub artwork_url: Option<String>,
    pub track_count: u32,
    /// e.g. "2024-01-15"
    pub release_date: Option<String>,
    pub release_year: Option<u32>,
    pub user: TrackUser,
    pub permalink_url: Option<String>,
    /// "album", "ep", "single", "compilation", ...
    pub set_type: Option<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Playlist {
    pub id: u64,
    pub title: String,
    pub artwork_url: Option<String>,
    pub track_count: u32,
    pub likes_count: u64,
    pub user: TrackUser,
    pub permalink_url: Option<String>,
}

/// One page of tracks. Pass `next_href` back to fetch the next page; `None` means no more.
#[derive(Debug, Clone, uniffi::Record)]
pub struct TrackPage {
    pub tracks: Vec<Track>,
    pub next_href: Option<String>,
}

/// One page of users. Pass `next_href` back to fetch the next page; `None` means no more.
#[derive(Debug, Clone, uniffi::Record)]
pub struct UserPage {
    pub users: Vec<User>,
    pub next_href: Option<String>,
}

/// A track in the feed of the people the user follows
#[derive(Debug, Clone, uniffi::Record)]
pub struct FeedItem {
    pub track: Track,
    /// Who reposted the track, when it's a repost rather than something they posted
    pub reposted_by: Option<TrackUser>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FeedPage {
    pub items: Vec<FeedItem>,
    pub next_href: Option<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct AlbumPage {
    pub albums: Vec<Album>,
    pub next_href: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum RecommendationKind {
    Track,
    Album,
    Artist,
}

/// Something Claude recommends. Find it on SoundCloud with [`SoundCloudClient::find_track`],
/// [`SoundCloudClient::find_album`] or [`SoundCloudClient::find_artist`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Recommendation {
    pub kind: RecommendationKind,
    pub artist: String,
    /// Song or album title; `None` for an artist
    pub title: Option<String>,
    /// Release year of a song or album
    pub year: Option<u32>,
    /// One or two sentences on why
    pub reason: String,
    /// For an artist: a fan-favourite album to start with
    pub starter_album: Option<String>,
}

/// What to ask Claude for
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum ClaudeAsk {
    /// Anything at all; Claude mixes songs, albums and artists
    Freeform { prompt: String },
    /// Songs like this one, e.g. "I Made It by Beartooth"
    Track { track: String },
    /// Albums like this one, e.g. "Disease by Beartooth"
    Album { album: String },
    /// Artists like this one
    Artist { artist: String },
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ClaudeRequest {
    pub ask: ClaudeAsk,
    /// A twist on the question, e.g. "someone modern"
    pub modifier: Option<String>,
    /// Tracks the listener likes, as "artist – title", to steer towards their taste
    pub likes: Vec<String>,
}

/// An album, EP, single or compilation on an artist's page, for [`ArtistAboutRequest`]
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AboutRelease {
    pub id: u64,
    pub title: String,
    /// SoundCloud's `set_type`: "album", "ep", "single", "compilation", ...
    pub kind: Option<String>,
    pub year: Option<u32>,
    pub track_count: u32,
}

/// One of an artist's tracks, for [`ArtistAboutRequest`]
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AboutTrack {
    pub id: u64,
    pub title: String,
    pub plays: u64,
}

/// What an artist's page knows, for Claude to tell the listener about them
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ArtistAboutRequest {
    /// The SoundCloud account's name
    pub name: String,
    pub profile_url: Option<String>,
    pub followers: u32,
    pub track_count: u32,
    pub releases: Vec<AboutRelease>,
    /// The artist's tracks the page knows, such as their most played and latest uploads
    pub tracks: Vec<AboutTrack>,
    /// Titles of the artist's tracks the listener likes
    pub liked_tracks: Vec<String>,
    /// Other tracks the listener likes, as "artist – title"
    pub other_likes: Vec<String>,
}

/// How well Claude knows an artist
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ArtistFamiliarity {
    WellKnown,
    SomewhatKnown,
    /// Claude doesn't know them: the bio only describes the page, and the rest is empty
    Unknown,
}

/// What Claude says about an artist. Releases are the IDs of [`AboutRelease`]s, and tracks
/// the IDs of [`AboutTrack`]s, from the request.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ArtistAbout {
    pub familiarity: ArtistFamiliarity,
    /// Why the account might not be the artist Claude knows
    pub identity_note: Option<String>,
    /// Who they are, in two or three sentences
    pub bio: String,
    pub start_with: Option<AboutStartWith>,
    /// How their sound changed, oldest first
    pub eras: Vec<AboutEra>,
    /// How the artist fits the listener's likes
    pub for_you: Option<String>,
    /// Songs fans love that aren't the most played
    pub deep_cuts: Vec<AboutDeepCut>,
    /// The scene they came from, their peers and influences
    pub scene: Option<String>,
    pub stories: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AboutStartWith {
    pub release_id: u64,
    pub reason: String,
}

/// A stretch of an artist's career, e.g. "2014–2016"
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AboutEra {
    pub years: String,
    pub release_ids: Vec<u64>,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AboutDeepCut {
    pub title: String,
    /// The matching track from the request; `None` means search for it
    pub track_id: Option<u64>,
    /// The release on the page it's on
    pub release_id: Option<u64>,
    pub reason: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct RockskyCredentials {
    pub api_key: String,
    pub shared_secret: String,
    pub session_key: String,
}

// === Conversions ===

impl From<sc::api::TrackUser> for TrackUser {
    fn from(u: sc::api::TrackUser) -> Self {
        Self { id: u.id, username: u.username, avatar_url: u.avatar_url }
    }
}

impl From<sc::api::FeedItem> for FeedItem {
    fn from(item: sc::api::FeedItem) -> Self {
        Self { track: item.track.into(), reposted_by: item.reposted_by.map(Into::into) }
    }
}

impl From<TrackUser> for sc::api::TrackUser {
    fn from(u: TrackUser) -> Self {
        Self { id: u.id, username: u.username, avatar_url: u.avatar_url }
    }
}

impl From<sc::api::Transcoding> for Transcoding {
    fn from(t: sc::api::Transcoding) -> Self {
        Self {
            url: t.url,
            format: TranscodingFormat { protocol: t.format.protocol, mime_type: t.format.mime_type },
            quality: t.quality,
            preset: t.preset,
            snipped: t.snipped,
        }
    }
}

impl From<Transcoding> for sc::api::Transcoding {
    fn from(t: Transcoding) -> Self {
        Self {
            url: t.url,
            format: sc::api::TranscodingFormat { protocol: t.format.protocol, mime_type: t.format.mime_type },
            quality: t.quality,
            preset: t.preset,
            snipped: t.snipped,
        }
    }
}

impl From<sc::api::Track> for Track {
    fn from(t: sc::api::Track) -> Self {
        Self {
            id: t.id,
            title: t.title,
            user: t.user.into(),
            artwork_url: t.artwork_url,
            duration_ms: t.duration,
            permalink_url: t.permalink_url,
            playback_count: t.playback_count,
            likes_count: t.likes_count,
            transcodings: t
                .media
                .map(|m| m.transcodings.into_iter().map(Into::into).collect())
                .unwrap_or_default(),
            track_authorization: t.track_authorization,
        }
    }
}

impl From<Track> for sc::api::Track {
    fn from(t: Track) -> Self {
        Self {
            id: t.id,
            title: t.title,
            user: t.user.into(),
            artwork_url: t.artwork_url,
            duration: t.duration_ms,
            media: (!t.transcodings.is_empty()).then(|| sc::api::Media {
                transcodings: t.transcodings.into_iter().map(Into::into).collect(),
            }),
            permalink_url: t.permalink_url,
            playback_count: t.playback_count,
            likes_count: t.likes_count,
            track_authorization: t.track_authorization,
        }
    }
}

impl From<sc::api::User> for User {
    fn from(u: sc::api::User) -> Self {
        Self {
            id: u.id,
            username: u.username,
            avatar_url: u.avatar_url,
            followers_count: u.followers_count,
            followings_count: u.followings_count,
            track_count: u.track_count,
            playlist_count: u.playlist_count,
            permalink_url: u.permalink_url,
        }
    }
}

impl From<sc::api::Album> for Album {
    fn from(a: sc::api::Album) -> Self {
        Self {
            release_year: sc::albums::extract_year(a.release_date.as_deref()),
            id: a.id,
            title: a.title,
            artwork_url: a.artwork_url,
            track_count: a.track_count,
            release_date: a.release_date,
            user: a.user.into(),
            permalink_url: a.permalink_url,
            set_type: a.set_type,
        }
    }
}

impl From<sc::api::Playlist> for Playlist {
    fn from(p: sc::api::Playlist) -> Self {
        Self {
            id: p.id,
            title: p.title,
            artwork_url: p.artwork_url,
            track_count: p.track_count,
            likes_count: p.likes_count,
            user: p.user.into(),
            permalink_url: p.permalink_url,
        }
    }
}

impl From<sc::claude::Kind> for RecommendationKind {
    fn from(kind: sc::claude::Kind) -> Self {
        use sc::claude::Kind;
        match kind {
            Kind::Track => Self::Track,
            Kind::Album => Self::Album,
            Kind::Artist => Self::Artist,
        }
    }
}

impl From<sc::claude::Recommendation> for Recommendation {
    fn from(r: sc::claude::Recommendation) -> Self {
        Self {
            kind: r.kind.into(),
            artist: r.artist,
            title: r.title,
            year: r.year,
            reason: r.reason,
            starter_album: r.starter_album,
        }
    }
}

impl From<ClaudeAsk> for sc::claude::Ask {
    fn from(ask: ClaudeAsk) -> Self {
        match ask {
            ClaudeAsk::Freeform { prompt } => Self::Freeform(prompt),
            ClaudeAsk::Track { track } => Self::Track(track),
            ClaudeAsk::Album { album } => Self::Album(album),
            ClaudeAsk::Artist { artist } => Self::Artist(artist),
        }
    }
}

impl From<ClaudeRequest> for sc::claude::Request {
    fn from(r: ClaudeRequest) -> Self {
        Self { ask: r.ask.into(), modifier: r.modifier, likes: r.likes }
    }
}

impl From<ArtistAboutRequest> for sc::claude::about::Request {
    fn from(r: ArtistAboutRequest) -> Self {
        use sc::claude::about::{ArtistTrack, Release};
        Self {
            name: r.name,
            profile_url: r.profile_url,
            followers: r.followers,
            track_count: r.track_count,
            releases: r
                .releases
                .into_iter()
                .map(|r| Release { id: r.id, title: r.title, kind: r.kind, year: r.year, track_count: r.track_count })
                .collect(),
            tracks: r.tracks.into_iter().map(|t| ArtistTrack { id: t.id, title: t.title, plays: t.plays }).collect(),
            liked_tracks: r.liked_tracks,
            other_likes: r.other_likes,
        }
    }
}

impl From<sc::claude::about::Familiarity> for ArtistFamiliarity {
    fn from(familiarity: sc::claude::about::Familiarity) -> Self {
        use sc::claude::about::Familiarity;
        match familiarity {
            Familiarity::WellKnown => Self::WellKnown,
            Familiarity::SomewhatKnown => Self::SomewhatKnown,
            Familiarity::Unknown => Self::Unknown,
        }
    }
}

impl From<sc::claude::about::About> for ArtistAbout {
    fn from(a: sc::claude::about::About) -> Self {
        Self {
            familiarity: a.familiarity.into(),
            identity_note: a.identity_note,
            bio: a.bio,
            start_with: a.start_with.map(|s| AboutStartWith { release_id: s.release_id, reason: s.reason }),
            eras: a
                .eras
                .into_iter()
                .map(|e| AboutEra { years: e.years, release_ids: e.release_ids, summary: e.summary })
                .collect(),
            for_you: a.for_you,
            deep_cuts: a
                .deep_cuts
                .into_iter()
                .map(|c| AboutDeepCut { title: c.title, track_id: c.track_id, release_id: c.release_id, reason: c.reason })
                .collect(),
            scene: a.scene,
            stories: a.stories,
        }
    }
}

impl From<RockskyCredentials> for sc::playback::RockskyCredentials {
    fn from(c: RockskyCredentials) -> Self {
        Self { api_key: c.api_key, shared_secret: c.shared_secret, session_key: c.session_key }
    }
}

fn into_vec<T, U: From<T>>(items: Vec<T>) -> Vec<U> {
    items.into_iter().map(Into::into).collect()
}

fn track_page((tracks, next_href): (Vec<sc::api::Track>, Option<String>)) -> TrackPage {
    TrackPage { tracks: into_vec(tracks), next_href }
}

// === SoundCloud API ===

/// The tokens of a soundcloud.com sign-in
#[derive(Clone, uniffi::Record)]
pub struct SessionTokens {
    /// The `oauth_token` cookie
    pub access_token: String,
    /// The `oauth_refresh_token` cookie, which renews the access token
    pub refresh_token: Option<String>,
}

impl From<sc::api::SessionTokens> for SessionTokens {
    fn from(tokens: sc::api::SessionTokens) -> Self {
        Self { access_token: tokens.access_token, refresh_token: tokens.refresh_token }
    }
}

/// Hears what happens to a [`SoundCloudClient`]'s sign-in. Called on a background thread,
/// during the request that caused it: return quickly.
#[uniffi::export(callback_interface)]
pub trait SessionObserver: Send + Sync {
    /// The tokens were renewed. Save them: the refresh token from before no longer works.
    fn tokens_renewed(&self, tokens: SessionTokens);
    /// The sign-in is no longer accepted, so only signing in again will help.
    /// Called once.
    fn session_rejected(&self);
}

struct ObserverListener(Box<dyn SessionObserver>);

impl sc::api::SessionListener for ObserverListener {
    fn renewed(&self, tokens: &sc::api::SessionTokens) {
        self.0.tokens_renewed(tokens.clone().into());
    }

    fn rejected(&self) {
        self.0.session_rejected();
    }
}

/// SoundCloud api-v2 client, authenticated with the tokens of a signed-in browser session.
#[derive(uniffi::Object)]
pub struct SoundCloudClient {
    inner: sc::api::SoundCloudClient,
}

#[uniffi::export]
impl SoundCloudClient {
    /// `oauth_token` may include the leading "OAuth " from the Authorization header. A
    /// token from soundcloud.com stops working a day after it was issued: use
    /// [`Self::with_refresh_token`] to stay signed in.
    #[uniffi::constructor]
    pub fn new(oauth_token: String) -> Arc<Self> {
        Arc::new(Self { inner: sc::api::SoundCloudClient::new(oauth_token) })
    }

    /// A client that renews its access token before it expires, using `refresh_token`
    /// (soundcloud.com's `oauth_refresh_token` cookie). `observer` hears about each renewal
    /// and about the sign-in no longer being accepted.
    #[uniffi::constructor]
    #[allow(clippy::needless_pass_by_value, reason = "UniFFI passes arguments as owned values")]
    pub fn with_refresh_token(
        oauth_token: String,
        refresh_token: Option<String>,
        observer: Box<dyn SessionObserver>,
    ) -> Arc<Self> {
        let listener = ObserverListener(observer);
        Arc::new(Self {
            inner: sc::api::SoundCloudClient::with_refresh_token(&oauth_token, refresh_token.as_deref(), listener),
        })
    }

    /// The tokens in use now. Renewing replaces the ones the client was created with, so
    /// save these.
    pub fn tokens(&self) -> SessionTokens {
        self.inner.session_tokens().into()
    }

    /// The signed-in user. Use this to check that a token works.
    pub async fn me(&self) -> Result<User, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move { Ok(client.get_me().await?.into()) }).await
    }

    pub async fn likes(&self, user_id: u64, next_href: Option<String>) -> Result<TrackPage, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move { Ok(track_page(client.get_user_likes(user_id, next_href.as_deref()).await?)) })
            .await
    }

    /// Like a track for `user_id`, the signed-in user.
    pub async fn like_track(&self, user_id: u64, track_id: u64) -> Result<(), CoreError> {
        let client = self.inner.clone();
        on_runtime(async move { Ok(client.like_track(user_id, track_id).await?) }).await
    }

    /// Unlike a track for `user_id`, the signed-in user.
    pub async fn unlike_track(&self, user_id: u64, track_id: u64) -> Result<(), CoreError> {
        let client = self.inner.clone();
        on_runtime(async move { Ok(client.unlike_track(user_id, track_id).await?) }).await
    }

    /// The signed-in user's listening history.
    pub async fn history(&self, next_href: Option<String>) -> Result<TrackPage, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move { Ok(track_page(client.get_history(next_href.as_deref()).await?)) }).await
    }

    /// Tracks that the people the user follows posted or reposted, newest first
    pub async fn feed(&self, next_href: Option<String>) -> Result<FeedPage, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move {
            let (items, next_href) = client.get_feed(next_href.as_deref()).await?;
            Ok(FeedPage { items: into_vec(items), next_href })
        })
        .await
    }

    /// The people a user follows, most recently followed first
    pub async fn followings(&self, user_id: u64, next_href: Option<String>) -> Result<UserPage, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move {
            let (users, next_href) = client.get_followings(user_id, next_href.as_deref()).await?;
            Ok(UserPage { users: into_vec(users), next_href })
        })
        .await
    }

    pub async fn user(&self, user_id: u64) -> Result<User, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move { Ok(client.get_user(user_id).await?.into()) }).await
    }

    /// A user's albums, EPs and singles, with duplicate releases removed.
    pub async fn user_albums(&self, user_id: u64) -> Result<Vec<Album>, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move {
            let albums = client.get_user_albums(user_id).await?;
            Ok(into_vec(sc::albums::dedup_albums(albums)))
        })
        .await
    }

    pub async fn user_tracks(&self, user_id: u64, next_href: Option<String>) -> Result<TrackPage, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move { Ok(track_page(client.get_user_tracks(user_id, next_href.as_deref()).await?)) })
            .await
    }

    /// A user's most played tracks, as on the "Popular tracks" list of their profile.
    pub async fn user_top_tracks(&self, user_id: u64) -> Result<Vec<Track>, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move { Ok(into_vec(client.get_user_top_tracks(user_id).await?)) }).await
    }

    /// Full details for these track IDs (order not guaranteed).
    pub async fn tracks(&self, ids: Vec<u64>) -> Result<Vec<Track>, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move { Ok(into_vec(client.get_tracks_by_ids(&ids).await?)) }).await
    }

    /// Every track in a playlist or album, in order.
    pub async fn playlist_tracks(&self, playlist_id: u64) -> Result<Vec<Track>, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move { Ok(into_vec(client.get_playlist_tracks(playlist_id).await?)) }).await
    }

    pub async fn search_users(&self, query: String, next_href: Option<String>) -> Result<UserPage, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move {
            let (users, next_href) = client.search_users(&query, next_href.as_deref()).await?;
            Ok(UserPage { users: into_vec(users), next_href })
        })
        .await
    }

    pub async fn search_tracks(&self, query: String, next_href: Option<String>) -> Result<TrackPage, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move { Ok(track_page(client.search_tracks(&query, next_href.as_deref()).await?)) }).await
    }

    /// Albums, EPs and singles
    pub async fn search_albums(&self, query: String, next_href: Option<String>) -> Result<AlbumPage, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move {
            let (albums, next_href) = client.search_albums(&query, next_href.as_deref()).await?;
            Ok(AlbumPage { albums: into_vec(albums), next_href })
        })
        .await
    }

    /// Curated playlists from SoundCloud's discovery page.
    pub async fn recommendations(&self) -> Result<Vec<Playlist>, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move { Ok(into_vec(client.get_recommendations().await?)) }).await
    }

    /// The SoundCloud upload of `title` by `artist`, skipping covers and remixes.
    /// `None` when nothing matches well.
    pub async fn find_track(&self, artist: String, title: String) -> Result<Option<Track>, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move { Ok(sc::matching::find_track(&client, &artist, &title).await?.map(Into::into)) }).await
    }

    /// The track called `title` in an album or playlist, skipping remixes and the like.
    /// `None` when none matches well.
    pub async fn find_track_in_collection(&self, playlist_id: u64, title: String) -> Result<Option<Track>, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move {
            Ok(sc::matching::find_track_in_collection(&client, playlist_id, &title).await?.map(Into::into))
        })
        .await
    }

    /// The album, EP or single `title` by `artist`. `None` when nothing matches well.
    pub async fn find_album(&self, artist: String, title: String) -> Result<Option<Album>, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move { Ok(sc::matching::find_album(&client, &artist, &title).await?.map(Into::into)) }).await
    }

    /// The SoundCloud account for an artist. `None` when nothing matches well.
    pub async fn find_artist(&self, name: String) -> Result<Option<User>, CoreError> {
        let client = self.inner.clone();
        on_runtime(async move { Ok(sc::matching::find_artist(&client, &name).await?.map(Into::into)) }).await
    }
}

// === Claude ===

/// Where the `claude` CLI is, or `None` when Claude Code isn't installed.
#[uniffi::export]
pub fn claude_cli_path() -> Option<String> {
    sc::claude::find_cli().map(|path| path.display().to_string())
}

/// One request for recommendations, answered by running `claude -p`.
///
/// Swift task cancellation doesn't reach Rust, so call [`ClaudeQuestion::cancel`] to stop
/// a question: it ends the `claude` process.
#[derive(uniffi::Object)]
pub struct ClaudeQuestion {
    request: sc::claude::Request,
    cancelled: watch::Sender<bool>,
}

#[uniffi::export]
impl ClaudeQuestion {
    #[uniffi::constructor]
    pub fn new(request: ClaudeRequest) -> Arc<Self> {
        Arc::new(Self { request: request.into(), cancelled: watch::Sender::new(false) })
    }

    /// Ask Claude, which usually takes 10 to 20 seconds. Throws `Cancelled` once
    /// [`cancel`](Self::cancel) is called.
    pub async fn answer(&self) -> Result<Vec<Recommendation>, CoreError> {
        let request = self.request.clone();
        until_cancelled(&self.cancelled, async move { Ok(into_vec(sc::claude::recommend(&request).await?)) }).await
    }

    /// Stop the question, now or as soon as it's asked.
    pub fn cancel(&self) {
        self.cancelled.send_replace(true);
    }
}

/// One request for what Claude can tell the listener about an artist, answered by running
/// `claude -p`.
///
/// Swift task cancellation doesn't reach Rust, so call [`ArtistAboutQuestion::cancel`] to
/// stop a question: it ends the `claude` process.
#[derive(uniffi::Object)]
pub struct ArtistAboutQuestion {
    request: sc::claude::about::Request,
    cancelled: watch::Sender<bool>,
}

#[uniffi::export]
impl ArtistAboutQuestion {
    #[uniffi::constructor]
    pub fn new(request: ArtistAboutRequest) -> Arc<Self> {
        Arc::new(Self { request: request.into(), cancelled: watch::Sender::new(false) })
    }

    /// Ask Claude, which usually takes 20 to 30 seconds. Throws `Cancelled` once
    /// [`cancel`](Self::cancel) is called.
    pub async fn answer(&self) -> Result<ArtistAbout, CoreError> {
        let request = self.request.clone();
        until_cancelled(&self.cancelled, async move { Ok(sc::claude::about::describe(&request).await?.into()) }).await
    }

    /// Stop the question, now or as soon as it's asked.
    pub fn cancel(&self) {
        self.cancelled.send_replace(true);
    }
}

/// Run `future` on the shared runtime until it finishes or `cancelled` is set. Cancelling
/// drops it, which kills any `claude` process it started.
async fn until_cancelled<T: Send + 'static>(
    cancelled: &watch::Sender<bool>,
    future: impl Future<Output = Result<T, CoreError>> + Send + 'static,
) -> Result<T, CoreError> {
    let mut cancelled = cancelled.subscribe();
    on_runtime(async move {
        tokio::select! {
            // Check for cancellation first, so a cancelled question never starts `claude`
            biased;
            _ = cancelled.wait_for(|cancelled| *cancelled) => Err(CoreError::Cancelled),
            result = future => result,
        }
    })
    .await
}

// === Rocksky ===

/// Signing in to Rocksky to get a session key for scrobbling.
///
/// Call [`start`](Self::start) and open the URL it returns in the browser, then await
/// [`session_key`](Self::session_key), which arrives once the user approves there. Swift
/// task cancellation doesn't reach Rust, so call [`cancel`](Self::cancel) to stop waiting
/// and free the port.
#[derive(uniffi::Object)]
pub struct RockskySignIn {
    login: tokio::sync::Mutex<Option<sc::rocksky::Login>>,
    cancelled: watch::Sender<bool>,
}

#[uniffi::export]
impl RockskySignIn {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self { login: tokio::sync::Mutex::new(None), cancelled: watch::Sender::new(false) })
    }

    /// Start listening for the session key, and return the page where the user approves
    /// Rocksky. `handle` is their Bluesky handle, such as `name.bsky.social`.
    pub async fn start(self: Arc<Self>, handle: String) -> Result<String, CoreError> {
        let mut cancelled = self.cancelled.subscribe();
        on_runtime(async move {
            let login = tokio::select! {
                biased;
                _ = cancelled.wait_for(|cancelled| *cancelled) => return Err(CoreError::Cancelled),
                login = sc::rocksky::Login::start(&handle) => login?,
            };
            let url = login.authorize_url.clone();
            *self.login.lock().await = Some(login);
            Ok(url)
        })
        .await
    }

    /// The session key, once the user has approved in the browser. Throws `Cancelled` once
    /// [`cancel`](Self::cancel) is called.
    pub async fn session_key(self: Arc<Self>) -> Result<String, CoreError> {
        let mut cancelled = self.cancelled.subscribe();
        on_runtime(async move {
            let login = self.login.lock().await.take().ok_or_else(|| CoreError::Internal {
                message: "Call start before session_key".into(),
            })?;
            tokio::select! {
                biased;
                _ = cancelled.wait_for(|cancelled| *cancelled) => Err(CoreError::Cancelled),
                // Dropping this future stops listening
                key = login.session_key() => Ok(key?),
            }
        })
        .await
    }

    /// Stop signing in, now or as soon as it starts.
    pub fn cancel(&self) {
        self.cancelled.send_replace(true);
    }
}

/// The DID a Rocksky session key belongs to, or `None` when it isn't a Rocksky session key.
#[uniffi::export]
pub fn rocksky_session_key_did(session_key: String) -> Option<String> {
    sc::rocksky::session_key_did(&session_key)
}

// === Playback ===

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum RepeatMode {
    Off,
    /// Replay the current track when it ends
    One,
    /// Go back to the start of the queue after the last track
    All,
}

impl From<RepeatMode> for sc::playback::RepeatMode {
    fn from(mode: RepeatMode) -> Self {
        match mode {
            RepeatMode::Off => Self::None,
            RepeatMode::One => Self::One,
            RepeatMode::All => Self::All,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum PlaybackStatus {
    Stopped,
    Playing,
    Paused,
    Buffering,
}

impl From<sc::playback::PlaybackStatus> for PlaybackStatus {
    fn from(status: sc::playback::PlaybackStatus) -> Self {
        use sc::playback::PlaybackStatus as S;
        match status {
            S::Stopped => Self::Stopped,
            S::Playing => Self::Playing,
            S::Paused => Self::Paused,
            S::Buffering => Self::Buffering,
        }
    }
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum PlayerEvent {
    /// The queue was replaced. `index` is the current track (`None` once the queue is cleared).
    QueueChanged { tracks: Vec<Track>, index: Option<u32> },
    /// The queue was edited, shuffled or extended by autoplay. The current track hasn't
    /// changed, though its `index` may have.
    QueueUpdated { tracks: Vec<Track>, index: Option<u32> },
    /// A different track in the current queue became current.
    IndexChanged { index: u32 },
    Status { status: PlaybackStatus },
    /// Elapsed seconds in the current track.
    Position { seconds: f32 },
    /// No unencrypted stream exists; `track_url` is the SoundCloud page to open instead.
    DrmProtected { track_url: String },
    /// The current track couldn't be played; playback has stopped.
    Error { message: String },
    /// DJ mode started, or something about the session changed; `None` once it's over.
    /// Its positions are in the queue of the latest queue event.
    DjChanged { dj: Option<DjState> },
}

/// Where the DJ's next five songs should go
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum DjDirection {
    KeepGoing,
    SurpriseMe,
    /// One of [`DjState::directions`]
    Toward { label: String },
}

impl From<DjDirection> for sc::playback::Direction {
    fn from(direction: DjDirection) -> Self {
        match direction {
            DjDirection::KeepGoing => Self::KeepGoing,
            DjDirection::SurpriseMe => Self::SurpriseMe,
            DjDirection::Toward { label } => Self::Toward(label),
        }
    }
}

impl From<sc::playback::Direction> for DjDirection {
    fn from(direction: sc::playback::Direction) -> Self {
        use sc::playback::Direction as D;
        match direction {
            D::KeepGoing => Self::KeepGoing,
            D::SurpriseMe => Self::SurpriseMe,
            D::Toward(label) => Self::Toward { label },
        }
    }
}

/// What to start DJ mode from
#[derive(Debug, Clone, uniffi::Enum)]
#[allow(clippy::large_enum_variant, reason = "it's only passed along once")]
pub enum DjStart {
    /// Play this track, and follow on from it. If it's already playing, it carries on.
    Track { track: Track },
    /// Open with one of the listener's likes
    Likes,
}

impl From<DjStart> for sc::playback::DjStart {
    fn from(start: DjStart) -> Self {
        match start {
            DjStart::Track { track } => Self::Track(track.into()),
            DjStart::Likes => Self::Likes,
        }
    }
}

/// Something to ask the DJ to play
#[derive(Debug, Clone, uniffi::Enum)]
#[allow(clippy::large_enum_variant, reason = "there are only ever a few, so boxing tracks isn't worth it")]
pub enum DjRequestItem {
    Track { track: Track },
    /// Any song by the artist
    Artist { id: u64, name: String },
    /// Any song on the album
    Album { id: u64, title: String, artist: String },
}

impl From<DjRequestItem> for sc::playback::DjRequestItem {
    fn from(item: DjRequestItem) -> Self {
        match item {
            DjRequestItem::Track { track } => Self::Track(track.into()),
            DjRequestItem::Artist { id, name } => Self::Artist { id, name },
            DjRequestItem::Album { id, title, artist } => Self::Album { id, title, artist },
        }
    }
}

impl From<sc::playback::DjRequestItem> for DjRequestItem {
    fn from(item: sc::playback::DjRequestItem) -> Self {
        use sc::playback::DjRequestItem as I;
        match item {
            I::Track(track) => Self::Track { track: track.into() },
            I::Artist { id, name } => Self::Artist { id, name },
            I::Album { id, title, artist } => Self::Album { id, title, artist },
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct DjRequest {
    pub id: u64,
    pub item: DjRequestItem,
    /// Due in the next set, rather than a later one
    pub in_next_set: bool,
}

/// DJ mode, as shown to the user. Positions are in the queue.
#[derive(Debug, Clone, uniffi::Record)]
pub struct DjState {
    /// Counts up from 1. It's 0 while the opening track plays and the first set is picked.
    pub set_number: u32,
    /// Where the set playing starts
    pub set_start: u32,
    /// Where the next set starts, once it's been picked
    pub next_start: Option<u32>,
    /// Labels Claude gave for where the next set could go
    pub directions: Vec<String>,
    /// Where the next set is going, once it's being picked or has been
    pub next_direction: Option<DjDirection>,
    /// Claude is picking the next set
    pub picking: bool,
    pub requests: Vec<DjRequest>,
    /// Something the listener should know, such as why a request won't play
    pub note: Option<String>,
}

impl From<sc::playback::DjState> for DjState {
    fn from(s: sc::playback::DjState) -> Self {
        let requests = s.requests.into_iter();
        Self {
            set_number: s.set_number,
            set_start: to_u32(s.set_start),
            next_start: s.next_start.map(to_u32),
            directions: s.directions,
            next_direction: s.next_direction.map(Into::into),
            picking: s.picking,
            requests: requests
                .map(|r| DjRequest { id: r.id, item: r.item.into(), in_next_set: r.in_next_set })
                .collect(),
            note: s.note,
        }
    }
}

#[allow(clippy::cast_possible_truncation)]
fn to_u32(index: usize) -> u32 {
    index as u32
}

impl From<sc::playback::PlayerEvent> for PlayerEvent {
    fn from(event: sc::playback::PlayerEvent) -> Self {
        use sc::playback::PlayerEvent as E;
        match event {
            E::QueueChanged { tracks, index } => {
                Self::QueueChanged { tracks: into_vec(tracks), index: index.map(to_u32) }
            }
            E::QueueUpdated { tracks, index } => {
                Self::QueueUpdated { tracks: into_vec(tracks), index: index.map(to_u32) }
            }
            E::IndexChanged(index) => Self::IndexChanged { index: to_u32(index) },
            E::Status(status) => Self::Status { status: status.into() },
            E::Position(seconds) => Self::Position { seconds },
            E::DrmProtected { track_url } => Self::DrmProtected { track_url },
            E::Error(message) => Self::Error { message },
            E::DjChanged(dj) => Self::DjChanged { dj: dj.map(Into::into) },
        }
    }
}

/// Receives playback updates. Called on a background thread: hop to the main thread before
/// touching UI state.
#[uniffi::export(callback_interface)]
pub trait PlayerObserver: Send + Sync {
    fn on_event(&self, event: PlayerEvent);
}

/// The platform audio player the controller drives (AVPlayer on macOS).
///
/// Methods are called on a background thread and must return quickly; hop to the main
/// thread for AVFoundation work. Report what happens with [`PlaybackController::report`].
#[uniffi::export(callback_interface)]
pub trait AudioOutput: Send + Sync {
    /// Start playing `url`, replacing whatever was playing. `license_token` is set for a
    /// FairPlay stream: license it at [`fairplay_license_url`] with that token.
    fn play(&self, url: String, license_token: Option<String>);
    fn pause(&self);
    fn resume(&self);
    fn stop(&self);
    /// 0.0 to 1.0
    fn set_volume(&self, volume: f32);
    /// Jump to `seconds` into the current track
    fn seek(&self, seconds: f32);
}

/// What an [`AudioOutput`] is doing.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum AudioOutputEvent {
    Playing,
    Paused,
    Stopped,
    /// Waiting for data before it can play
    Buffering,
    /// Reached the end of the track
    Finished,
    /// Elapsed seconds, every half second or so while playing
    Position { seconds: f32 },
    /// The track can't be played
    Failed { message: String },
}

impl From<AudioOutputEvent> for sc::audio::AudioEvent {
    fn from(event: AudioOutputEvent) -> Self {
        match event {
            AudioOutputEvent::Playing => Self::Playing,
            AudioOutputEvent::Paused => Self::Paused,
            AudioOutputEvent::Stopped => Self::Stopped,
            AudioOutputEvent::Buffering => Self::Buffering(true),
            AudioOutputEvent::Finished => Self::Finished,
            AudioOutputEvent::Position { seconds } => Self::Position(seconds),
            AudioOutputEvent::Failed { message } => Self::Error(message),
        }
    }
}

/// SoundCloud's FairPlay license server: `GET` for the application certificate, and
/// `POST ?license_token=<token>` with `spc=<base64 SPC>&assetId=<skd:// host>` for the key,
/// which comes back base64-encoded.
#[uniffi::export]
pub fn fairplay_license_url() -> String {
    sc::api::FAIRPLAY_LICENSE_URL.to_string()
}

/// Plays a queue of tracks. Every method returns immediately; results arrive as
/// [`PlayerEvent`]s. Playback stops when this object is released.
#[derive(uniffi::Object)]
pub struct PlaybackController {
    inner: sc::playback::PlaybackController,
    output_events: mpsc::Sender<sc::audio::AudioEvent>,
}

#[uniffi::export]
impl PlaybackController {
    /// Play through `output`, which can license FairPlay streams.
    #[uniffi::constructor]
    pub fn new(observer: Box<dyn PlayerObserver>, output: Box<dyn AudioOutput>) -> Arc<Self> {
        let (commands, mut command_rx) = mpsc::channel::<sc::audio::AudioCommand>(32);
        let (output_events, events) = mpsc::channel(256);

        // Hand the controller's audio commands to the platform player
        RUNTIME.spawn(async move {
            use sc::audio::AudioCommand;
            while let Some(command) = command_rx.recv().await {
                match command {
                    AudioCommand::Play { stream_url, license_token, .. } => output.play(stream_url, license_token),
                    AudioCommand::Pause => output.pause(),
                    AudioCommand::Resume => output.resume(),
                    AudioCommand::Stop => output.stop(),
                    AudioCommand::SetVolume(volume) => output.set_volume(volume),
                    AudioCommand::Seek(seconds) => output.seek(seconds),
                    // Not sent: the backend says it can't preload
                    AudioCommand::Preload { .. } => {}
                }
            }
        });

        let backend = sc::playback::AudioBackend { commands, events, fairplay: true, preload: false };
        let inner = sc::playback::PlaybackController::spawn(RUNTIME.handle(), backend, move |event| {
            observer.on_event(event.into());
        });
        Arc::new(Self { inner, output_events })
    }

    /// Tell the controller what the [`AudioOutput`] is doing. Safe from any thread.
    pub fn report(&self, event: AudioOutputEvent) {
        use mpsc::error::TrySendError;
        match self.output_events.try_send(event.into()) {
            Ok(()) | Err(TrySendError::Closed(_)) => {}
            // Position ticks are disposable; anything else must arrive, in order. (Callers
            // are Swift threads, outside the runtime, so blocking briefly is allowed.)
            Err(TrySendError::Full(sc::audio::AudioEvent::Position(_))) => {}
            Err(TrySendError::Full(event)) => {
                let _ = self.output_events.blocking_send(event);
            }
        }
    }

    /// The client used to resolve streams; pass `None` when signing out.
    pub fn set_client(&self, client: Option<Arc<SoundCloudClient>>) {
        self.inner.set_client(client.map(|c| c.inner.clone()));
    }

    /// Scrobble each track that starts playing; `None` turns scrobbling off.
    pub fn set_scrobbler(&self, credentials: Option<RockskyCredentials>) {
        self.inner.set_scrobbler(credentials.map(Into::into));
    }

    /// Replace the queue with `tracks` and play `tracks[index]`. This ends DJ mode.
    pub fn play_queue(&self, tracks: Vec<Track>, index: u32) {
        self.inner.play_queue(into_vec(tracks), index as usize);
    }

    /// Jump to `seconds` into the current track.
    pub fn seek(&self, seconds: f32) {
        self.inner.seek(seconds);
    }

    /// Play another track in the current queue.
    pub fn play_index(&self, index: u32) {
        self.inner.play_index(index as usize);
    }

    pub fn toggle_play_pause(&self) {
        self.inner.toggle_play_pause();
    }

    pub fn play(&self) {
        self.inner.play();
    }

    pub fn pause(&self) {
        self.inner.pause();
    }

    pub fn next(&self) {
        self.inner.next();
    }

    pub fn previous(&self) {
        self.inner.previous();
    }

    /// Stop, clear the queue and drop preloaded audio (on sign-out).
    pub fn reset(&self) {
        self.inner.reset();
    }

    /// 0.0 to 1.0
    pub fn set_volume(&self, volume: f32) {
        self.inner.set_volume(volume);
    }

    pub fn set_repeat_mode(&self, mode: RepeatMode) {
        self.inner.set_repeat_mode(mode.into());
    }

    /// Shuffle the queue (and queues played from now on), or put it back in order.
    pub fn set_shuffle(&self, on: bool) {
        self.inner.set_shuffle(on);
    }

    /// When the queue runs out, keep playing tracks SoundCloud suggests.
    pub fn set_autoplay(&self, on: bool) {
        self.inner.set_autoplay(on);
    }

    /// Queue `tracks` straight after the current one. With nothing queued, play them.
    pub fn play_next(&self, tracks: Vec<Track>) {
        self.inner.play_next(into_vec(tracks));
    }

    /// Queue `tracks` at the end. With nothing queued, play them.
    pub fn add_to_queue(&self, tracks: Vec<Track>) {
        self.inner.add_to_queue(into_vec(tracks));
    }

    /// Take a track out of the queue. The current track can't be removed.
    pub fn remove_from_queue(&self, index: u32) {
        self.inner.remove_from_queue(index as usize);
    }

    /// Move the track at `from` in the queue so it ends up at `to`.
    pub fn move_in_queue(&self, from: u32, to: u32) {
        self.inner.move_in_queue(from as usize, to as usize);
    }

    /// Start DJ mode: Claude picks the songs, five at a time, some of them from `likes`.
    /// Until it's stopped, or something else is played, shuffle, repeating the queue and
    /// autoplay don't apply.
    pub fn start_dj(&self, start: DjStart, likes: Vec<Track>) {
        self.inner.start_dj(start.into(), into_vec(likes));
    }

    /// End DJ mode. What's lined up stays in the queue.
    pub fn stop_dj(&self) {
        self.inner.stop_dj();
    }

    /// Pick the next five songs now, going this way. Until they start playing, another
    /// direction replaces them.
    pub fn direct_dj(&self, direction: DjDirection) {
        self.inner.direct_dj(direction.into());
    }

    /// Shuffle the songs still to play in DJ mode, within each set.
    pub fn shuffle_dj_sets(&self) {
        self.inner.shuffle_dj_sets();
    }

    /// Ask the DJ for something. It's worked into an upcoming set, and influences the
    /// songs around it.
    pub fn request_dj(&self, item: DjRequestItem) {
        self.inner.request_dj(item.into());
    }

    pub fn cancel_dj_request(&self, id: u64) {
        self.inner.cancel_dj_request(id);
    }

    /// Move a request so it ends up at `to` in the line.
    pub fn move_dj_request(&self, id: u64, to: u32) {
        self.inner.move_dj_request(id, to as usize);
    }
}
