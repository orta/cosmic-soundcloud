// SPDX-License-Identifier: MPL-2.0

use crate::audio::{open_in_browser, system_volume};
use crate::config::{Config, RecentArtist};
use crate::fl;
use crate::keyring;
use crate::mpris;
use cosmic::app::context_drawer;
use cosmic::cosmic_config::{self, CosmicConfigEntry};
use cosmic::iced::alignment::{Horizontal, Vertical};
use cosmic::iced::futures::SinkExt;
use cosmic::iced::keyboard::{self, key::Named};
use cosmic::iced::{Alignment, Length, Subscription};
use cosmic::widget::{self, about::About, icon, image, menu, nav_bar, segmented_button};
use cosmic::{iced_futures, prelude::*, Element};
use soundcloud_core::albums::{dedup_albums, extract_year};
use soundcloud_core::api::{Album, FeedItem, Playlist, SoundCloudClient, Track, User};
use soundcloud_core::playback::{
    AudioBackend, PlaybackController, PlaybackStatus, PlayerEvent, RepeatMode, RockskyCredentials,
};
use soundcloud_core::rocksky;
use std::collections::{HashMap, HashSet};
use tokio::sync::mpsc;

const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
const APP_ICON: &[u8] = include_bytes!("../resources/icons/hicolor/scalable/apps/com.github.orta.cosmic-soundcloud.svg");

/// Format a number with comma separators (e.g., 1234567 -> "1,234,567")
fn format_number(n: u32) -> String {
    let s = n.to_string();
    let mut result = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            result.push(',');
        }
        result.push(c);
    }
    result
}

/// Format seconds as M:SS
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn format_time(seconds: f32) -> String {
    let total = seconds.max(0.0) as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

/// Authentication state
#[derive(Debug, Clone, Default)]
pub enum AuthState {
    #[default]
    NotAuthenticated,
    Authenticating,
    Authenticated,
    /// The saved sign-in is no longer accepted
    Expired,
    /// Signing in failed for another reason, such as being offline
    Failed(String),
}

/// Library tab selection
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LibraryTab {
    #[default]
    Overview,
    Feed,
    Likes,
    Playlists,
    Albums,
    Stations,
    Following,
    History,
}

impl LibraryTab {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Feed => "Feed",
            Self::Likes => "Likes",
            Self::Playlists => "Playlists",
            Self::Albums => "Albums",
            Self::Stations => "Stations",
            Self::Following => "Following",
            Self::History => "History",
        }
    }

    pub fn all() -> &'static [LibraryTab] {
        &[
            Self::Overview,
            Self::Feed,
            Self::Likes,
            Self::Playlists,
            Self::Albums,
            Self::Stations,
            Self::Following,
            Self::History,
        ]
    }
}

/// Artist page tab selection
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ArtistTab {
    #[default]
    Albums,
    Tracks,
}

impl ArtistTab {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Albums => "Albums",
            Self::Tracks => "Tracks",
        }
    }

    pub fn all() -> &'static [ArtistTab] {
        &[Self::Albums, Self::Tracks]
    }
}

/// Filter for album types on the artist page
/// What the search page searches for
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SearchScope {
    #[default]
    Tracks,
    Albums,
    Artists,
}

impl SearchScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tracks => "Tracks",
            Self::Albums => "Albums",
            Self::Artists => "Artists",
        }
    }

    pub fn all() -> &'static [SearchScope] {
        &[Self::Tracks, Self::Albums, Self::Artists]
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AlbumTypeFilter {
    #[default]
    Album,
    EP,
    Single,
    Compilation,
    All,
}

impl AlbumTypeFilter {
    pub fn set_type_value(&self) -> Option<&'static str> {
        match self {
            Self::Album => Some("album"),
            Self::EP => Some("ep"),
            Self::Single => Some("single"),
            Self::Compilation => Some("compilation"),
            Self::All => None,
        }
    }

    pub fn all() -> &'static [AlbumTypeFilter] {
        &[Self::Album, Self::EP, Self::Single, Self::Compilation, Self::All]
    }

    pub fn all_labels() -> &'static [&'static str] {
        &["Albums", "EPs", "Singles", "Compilations", "All"]
    }
}

/// Navigation page
#[derive(Debug, Clone, PartialEq)]
pub enum Page {
    Library,
    Artist(u64),
    Search,
    Recommendations,
}

/// Paginated data container
#[derive(Debug, Clone)]
pub struct PaginatedData<T> {
    pub items: Vec<T>,
    pub next_href: Option<String>,
    pub loading: bool,
}

impl<T> PaginatedData<T> {
    /// Empty, with the first page on its way
    fn loading() -> Self {
        Self { loading: true, ..Self::default() }
    }
}

impl<T> Default for PaginatedData<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            next_href: None,
            loading: false,
        }
    }
}

/// The application model stores app-specific state used to describe its interface and
/// drive its logic.
pub struct AppModel {
    /// Application state which is managed by the COSMIC runtime.
    core: cosmic::Core,
    /// Display a context drawer with the designated page if defined.
    context_page: ContextPage,
    /// The about page for this app.
    about: About,
    /// Contains items assigned to the nav bar panel.
    nav: nav_bar::Model,
    /// Configuration data that persists between application runs.
    config: Config,

    // === Authentication ===
    auth_state: AuthState,
    login_token_input: String,
    login_refresh_token_input: String,
    /// Saves the tokens whenever the client renews them
    session_store: keyring::SessionStore,
    /// Whether the sign-in in progress uses tokens typed into the login screen, rather than
    /// ones saved at an earlier launch
    manual_login: bool,
    /// Why the tokens typed into the login screen were turned down
    login_error: Option<String>,

    // === User Data ===
    current_user: Option<User>,
    api_client: Option<SoundCloudClient>,

    // === Library State ===
    current_tab: LibraryTab,
    tab_model: segmented_button::SingleSelectModel,
    likes: PaginatedData<Track>,
    liked_track_ids: HashSet<u64>,
    history: PaginatedData<Track>,
    /// Tracks the people the user follows posted or reposted
    feed: PaginatedData<FeedItem>,
    following: PaginatedData<User>,

    // === Playback ===
    /// Plays the queue. A subscription starts it, so it's `None` for a moment at launch.
    player: Option<PlaybackController>,
    /// The play queue and the current track's place in it, as the player reports them
    queue: Vec<Track>,
    queue_index: Option<usize>,
    playback_status: PlaybackStatus,
    /// Why the current track isn't playing, until another starts
    playback_error: Option<String>,
    volume: f32,
    /// Current playback position in seconds
    playback_position: f32,
    /// Where the progress slider is being dragged to, until it's let go
    seek_position: Option<f32>,
    /// The track whose "more" menu is open
    track_menu: Option<u64>,
    /// Tells the desktop's media controls what's playing, once they've started
    mpris: Option<mpris::Handle>,

    // === Artwork Cache ===
    artwork_cache: HashMap<String, image::Handle>,
    artwork_loading: HashSet<String>,

    // === Artist Page State ===
    current_page: Page,
    artist_user: Option<User>,
    artist_albums: Vec<Album>,
    artist_tracks: PaginatedData<Track>,
    artist_tab: ArtistTab,
    artist_tab_model: segmented_button::SingleSelectModel,
    artist_album_filter: AlbumTypeFilter,

    // === Search Page State ===
    search_query: String,
    /// The query the results are for
    search_submitted: String,
    search_scope_model: segmented_button::SingleSelectModel,
    search_tracks: PaginatedData<Track>,
    search_albums: PaginatedData<Album>,
    search_artists: PaginatedData<User>,

    // === Recommendations Page State ===
    recommendations: Vec<Playlist>,
    recommendations_loading: bool,

    // === Rocksky Scrobbling ===
    /// Saved credentials, kept in the keyring
    rocksky_credentials: Option<RockskyCredentials>,
    rocksky_api_key_input: String,
    rocksky_shared_secret_input: String,
    rocksky_session_key_input: String,
    rocksky_handle_input: String,
    /// Set while waiting for the user to approve the sign-in in their browser. Dropping it
    /// stops waiting.
    rocksky_sign_in: Option<cosmic::iced::task::Handle>,
    /// Feedback message shown after a save attempt
    rocksky_save_message: Option<String>,
}

/// Messages emitted by the application and its widgets.
#[derive(Debug, Clone)]
pub enum Message {
    // System
    LaunchUrl(String),
    ToggleContextPage(ContextPage),
    UpdateConfig(Config),

    // Authentication
    LoginTokenInput(String),
    LoginRefreshTokenInput(String),
    SubmitToken,
    RetryLogin,
    Logout,
    UserLoaded(Result<User, String>),

    // Library Navigation
    SwitchTab(segmented_button::Entity),

    // Likes
    LoadLikes,
    LoadMoreLikes,
    LikesLoaded(Result<(Vec<Track>, Option<String>), String>),
    LikesScrolled(cosmic::iced_widget::scrollable::Viewport),
    ToggleLike(u64),
    LikeResult(u64, bool, Result<(), String>),

    // History
    LoadHistory,
    HistoryLoaded(Result<(Vec<Track>, Option<String>), String>),

    // Feed and Following
    LoadFeed,
    LoadMoreFeed,
    FeedLoaded(Result<(Vec<FeedItem>, Option<String>), String>),
    LoadFollowing,
    LoadMoreFollowing,
    FollowingLoaded(Result<(Vec<User>, Option<String>), String>),

    // Track Actions
    PlayTrack(Track),
    PlayTrackInPlaylist(Track, Vec<Track>, usize),

    // Player
    PlayerReady(PlaybackController),
    Player(PlayerEvent),
    TogglePlayPause,
    NextTrack,
    PreviousTrack,
    SetVolume(f32),
    /// The progress slider is being dragged to this many seconds
    SeekTo(f32),
    /// The progress slider was let go
    SeekReleased,
    ToggleShuffle,
    CycleRepeat,
    ToggleAutoplay,

    // Queue
    PlayQueueItem(usize),
    PlayNext(Vec<Track>),
    AddToQueue(Vec<Track>),
    RemoveFromQueue(usize),
    /// Open or close a track's "more" menu
    ToggleTrackMenu(u64),
    CloseTrackMenu,

    // Desktop media controls
    MprisReady(mpris::Handle),
    Mpris(mpris::Command),

    // Artwork
    LoadArtwork(String),
    ArtworkLoaded(String, Vec<u8>),

    // Artist Navigation
    NavigateToArtist(u64, String, Option<String>), // id, username, avatar_url
    NavigateToLibrary,
    ArtistLoaded(Result<User, String>),
    ArtistAlbumsLoaded(Result<Vec<Album>, String>),
    ArtistTracksLoaded(Result<(Vec<Track>, Option<String>), String>),
    LoadMoreArtistTracks,
    SwitchArtistTab(segmented_button::Entity),
    SetAlbumTypeFilter(usize),

    // Album Playback
    PlayAlbum(u64),                              // album_id - load tracks and play
    AlbumTracksLoaded(Result<Vec<Track>, String>),

    // Search
    SearchQueryInput(String),
    SubmitSearch,
    SwitchSearchScope(segmented_button::Entity),
    /// Results for a query, which are dropped if another search has started since
    SearchTracksLoaded(String, Result<(Vec<Track>, Option<String>), String>),
    SearchAlbumsLoaded(String, Result<(Vec<Album>, Option<String>), String>),
    SearchArtistsLoaded(String, Result<(Vec<User>, Option<String>), String>),
    LoadMoreSearchResults,
    NavigateToSearch,

    // Recommendations
    NavigateToRecommendations,
    LoadRecommendations,
    RecommendationsLoaded(Result<Vec<Playlist>, String>),
    PlayPlaylist(u64),

    // Rocksky scrobbling settings
    RockskyApiKeyInput(String),
    RockskySharedSecretInput(String),
    RockskySessionKeyInput(String),
    RockskyHandleInput(String),
    /// Sign in with a Bluesky handle in the browser to get a session key
    RockskySignIn,
    CancelRockskySignIn,
    /// The handle (tidied) and session key, once the user approved in the browser
    RockskySignedIn(Result<(String, String), String>),
    SaveRockskyCredentials,
    ClearRockskyCredentials,
}

/// Create a COSMIC application from the app model
impl cosmic::Application for AppModel {
    type Executor = cosmic::executor::Default;
    type Flags = ();
    type Message = Message;
    const APP_ID: &'static str = "com.github.orta.cosmic-soundcloud";

    fn core(&self) -> &cosmic::Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut cosmic::Core {
        &mut self.core
    }

    fn init(
        core: cosmic::Core,
        _flags: Self::Flags,
    ) -> (Self, Task<cosmic::Action<Self::Message>>) {
        // Create a nav bar with Library page
        let mut nav = nav_bar::Model::default();
        nav.insert()
            .text(fl!("library"))
            .data::<Page>(Page::Library)
            .icon(icon::from_name("folder-music-symbolic"))
            .activate();

        // Create tab model for library tabs
        let mut tab_model = segmented_button::SingleSelectModel::default();
        for tab in LibraryTab::all() {
            tab_model.insert().text(tab.label()).data(*tab);
        }
        tab_model.activate_position(0);

        // Create the about widget
        let about = About::default()
            .name(fl!("app-title"))
            .icon(widget::icon::from_svg_bytes(APP_ICON))
            .version(env!("CARGO_PKG_VERSION"))
            .links([(fl!("repository"), REPOSITORY)])
            .license(env!("CARGO_PKG_LICENSE"));

        // Load configuration
        let mut config: Config = cosmic_config::Config::new(Self::APP_ID, Config::VERSION)
            .map(|context| match Config::get_entry(&context) {
                Ok(config) => config,
                Err((_errors, config)) => config,
            })
            .unwrap_or_default();

        // Get system volume, fallback to config volume if unavailable
        let volume = system_volume::get_volume().unwrap_or(config.volume);

        // Check if we have a saved token in keyring
        // Also migrate any token from old config storage to keyring
        let session_store = keyring::SessionStore::new();
        let (auth_state, api_client) = {
            // Try to get token from keyring first
            eprintln!("[init] Checking keyring for existing token...");
            let keyring_result = keyring::get_token();
            eprintln!("[init] Keyring result: {keyring_result:?}");
            let keyring_token = keyring_result.ok().flatten();

            // Check if there's a token in config that should be migrated
            let config_token = config.oauth_token.clone().filter(|t| !t.trim().is_empty());
            eprintln!("[init] Config token present: {}", config_token.is_some());

            // Use keyring token, or migrate config token to keyring
            let token = if let Some(token) = keyring_token {
                eprintln!("[init] Using token from keyring");
                Some(token)
            } else if let Some(token) = config_token {
                // Migrate token from config to keyring
                eprintln!("[init] Migrating token from config to keyring...");
                match keyring::store_token(&token) {
                    Ok(()) => eprintln!("[init] Migration successful"),
                    Err(e) => eprintln!("[init] Migration failed: {e}"),
                }
                Some(token)
            } else {
                eprintln!("[init] No token found");
                None
            };

            if let Some(token) = token {
                eprintln!("[init] Token found, will authenticate (token length: {})", token.len());
                let refresh_token = keyring::get_refresh_token().ok().flatten();
                (
                    AuthState::Authenticating,
                    Some(session_store.client(&token, refresh_token.as_deref())),
                )
            } else {
                eprintln!("[init] No token, showing login screen");
                (AuthState::NotAuthenticated, None)
            }
        };

        let rocksky_credentials = load_rocksky_credentials(&mut config);
        let (rocksky_api_key_input, rocksky_shared_secret_input, rocksky_session_key_input) = rocksky_credentials
            .clone()
            .map(|c| (c.api_key, c.shared_secret, c.session_key))
            .unwrap_or_default();
        let rocksky_handle_input = config.rocksky_handle.clone();

        let mut app = AppModel {
            core,
            context_page: ContextPage::default(),
            about,
            nav,
            config,
            auth_state,
            login_token_input: String::new(),
            login_refresh_token_input: String::new(),
            session_store,
            manual_login: false,
            login_error: None,
            current_user: None,
            api_client,
            current_tab: LibraryTab::default(),
            tab_model,
            likes: PaginatedData::default(),
            liked_track_ids: HashSet::new(),
            history: PaginatedData::default(),
            feed: PaginatedData::default(),
            following: PaginatedData::default(),
            player: None,
            queue: Vec::new(),
            queue_index: None,
            playback_status: PlaybackStatus::Stopped,
            playback_error: None,
            volume,
            playback_position: 0.0,
            seek_position: None,
            track_menu: None,
            mpris: None,
            artwork_cache: HashMap::new(),
            artwork_loading: HashSet::new(),
            // Artist page state
            current_page: Page::Library,
            artist_user: None,
            artist_albums: Vec::new(),
            artist_tracks: PaginatedData::default(),
            artist_tab: ArtistTab::default(),
            artist_tab_model: {
                let mut model = segmented_button::SingleSelectModel::default();
                for tab in ArtistTab::all() {
                    model.insert().text(tab.label()).data(*tab);
                }
                model.activate_position(0);
                model
            },
            artist_album_filter: AlbumTypeFilter::default(),
            // Search page state
            search_query: String::new(),
            search_submitted: String::new(),
            search_scope_model: {
                let mut model = segmented_button::SingleSelectModel::default();
                for scope in SearchScope::all() {
                    model.insert().text(scope.label()).data(*scope);
                }
                model.activate_position(0);
                model
            },
            search_tracks: PaginatedData::default(),
            search_albums: PaginatedData::default(),
            search_artists: PaginatedData::default(),
            // Recommendations page state
            recommendations: Vec::new(),
            recommendations_loading: false,
            // Rocksky scrobbling, loaded from the keyring
            rocksky_credentials,
            rocksky_api_key_input,
            rocksky_shared_secret_input,
            rocksky_session_key_input,
            rocksky_handle_input,
            rocksky_sign_in: None,
            rocksky_save_message: None,
        };

        // Rebuild nav to include recent artists from config
        app.rebuild_nav();

        // If we have a token, fetch user info
        let command = if let Some(client) = app.api_client.clone() {
            Self::load_user(client)
        } else {
            app.update_title()
        };

        (app, command)
    }

    fn header_start(&self) -> Vec<Element<'_, Self::Message>> {
        vec![]
    }

    fn header_end(&self) -> Vec<Element<'_, Self::Message>> {
        let mut elements = Vec::new();

        if let Some(user) = &self.current_user {
            // Show user's avatar if loaded, otherwise default icon
            let avatar: Element<_> = if let Some(avatar_url) = &user.avatar_url {
                if let Some(handle) = self.artwork_cache.get(avatar_url) {
                    widget::image(handle.clone())
                        .width(Length::Fixed(24.0))
                        .height(Length::Fixed(24.0))
                        .content_fit(cosmic::iced::ContentFit::Cover)
                        .into()
                } else {
                    widget::icon::from_name("avatar-default-symbolic")
                        .size(24)
                        .apply(Element::from)
                }
            } else {
                widget::icon::from_name("avatar-default-symbolic")
                    .size(24)
                    .apply(Element::from)
            };

            let user_info = widget::row::with_capacity(2)
                .push(avatar)
                .push(widget::text::body(&user.username))
                .spacing(cosmic::theme::spacing().space_xs)
                .align_y(Alignment::Center);

            elements.push(user_info.into());
        }

        elements
    }

    fn nav_model(&self) -> Option<&nav_bar::Model> {
        Some(&self.nav)
    }

    fn context_drawer(&self) -> Option<context_drawer::ContextDrawer<'_, Self::Message>> {
        if !self.core.window.show_context {
            return None;
        }

        Some(match self.context_page {
            ContextPage::About => context_drawer::about(
                &self.about,
                |url| Message::LaunchUrl(url.to_string()),
                Message::ToggleContextPage(ContextPage::About),
            ),
            ContextPage::Queue => context_drawer::context_drawer(
                self.view_queue(),
                Message::ToggleContextPage(ContextPage::Queue),
            )
            .title(fl!("queue")),
            ContextPage::RockskySettings => context_drawer::context_drawer(
                self.view_rocksky_settings(),
                Message::ToggleContextPage(ContextPage::RockskySettings),
            )
            .title(fl!("rocksky-settings")),
        })
    }

    fn view(&self) -> Element<'_, Self::Message> {
        // Use auth_state to decide what to show, not keyring
        // Keyring is only for persistence across restarts
        let main_content = match &self.auth_state {
            AuthState::Authenticated => self.view_main_layout(),
            AuthState::Authenticating => self.view_loading("Authenticating..."),
            AuthState::Expired => self.view_expired(),
            AuthState::Failed(err) => self.view_error(err),
            AuthState::NotAuthenticated => self.view_login(),
        };

        widget::container(main_content)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn subscription(&self) -> Subscription<Self::Message> {
        let mut subscriptions = vec![
            self.core()
                .watch_config::<Config>(Self::APP_ID)
                .map(|update| Message::UpdateConfig(update.config)),
        ];

        // The player - MUST be returned every time or iced will cancel it.
        // The subscription identity is tracked internally by iced, so it only spawns once.
        subscriptions.push(Subscription::run(|| {
            iced_futures::stream::channel(64, |mut emitter| async move {
                let (events, mut received) = mpsc::unbounded_channel();
                // libcosmic runs this on Tokio, which the player needs
                let player = PlaybackController::spawn(
                    &tokio::runtime::Handle::current(),
                    AudioBackend::builtin(),
                    move |event| {
                        let _ = events.send(event);
                    },
                );
                let _ = emitter.send(Message::PlayerReady(player)).await;

                // Forward the player's events for as long as the app runs
                while let Some(event) = received.recv().await {
                    let _ = emitter.send(Message::Player(event)).await;
                }
            })
        }));

        // The desktop's media controls. Like the player, it must be returned every time.
        subscriptions.push(Subscription::run(|| {
            iced_futures::stream::channel(16, |mut emitter| async move {
                // Without it, the app handles the media keys while it has focus
                let Some((handle, mut commands)) = mpris::start(<AppModel as cosmic::Application>::APP_ID).await
                else {
                    return;
                };
                let _ = emitter.send(Message::MprisReady(handle)).await;
                while let Some(command) = commands.recv().await {
                    let _ = emitter.send(Message::Mpris(command)).await;
                }
            })
        }));

        // Keyboard shortcuts. Once MPRIS is running the desktop sends it the media keys, so
        // handling them here too would act on each press twice.
        subscriptions.push(if self.mpris.is_some() {
            keyboard::on_key_press(|key, _modifiers| match key.as_ref() {
                // Space bar for play/pause (note: may conflict with text inputs)
                keyboard::Key::Named(Named::Space) => Some(Message::TogglePlayPause),
                _ => None,
            })
        } else {
            keyboard::on_key_press(|key, _modifiers| match key.as_ref() {
                keyboard::Key::Named(Named::MediaPlayPause | Named::MediaPlay | Named::MediaPause | Named::Space) => {
                    Some(Message::TogglePlayPause)
                }
                keyboard::Key::Named(Named::MediaTrackNext) => Some(Message::NextTrack),
                keyboard::Key::Named(Named::MediaTrackPrevious) => Some(Message::PreviousTrack),
                _ => None,
            })
        });

        Subscription::batch(subscriptions)
    }

    fn update(&mut self, message: Self::Message) -> Task<cosmic::Action<Self::Message>> {
        // Every request's result arrives here, so this notices as soon as one finds that
        // SoundCloud no longer accepts the sign-in
        if matches!(self.auth_state, AuthState::Authenticated) && self.session_store.is_rejected() {
            eprintln!("[login] The sign-in has expired");
            self.auth_state = AuthState::Expired;
        }

        match message {
            Message::ToggleContextPage(context_page) => {
                if self.context_page == context_page {
                    self.core.window.show_context = !self.core.window.show_context;
                } else {
                    self.context_page = context_page;
                    self.core.window.show_context = true;
                }
            }

            Message::UpdateConfig(config) => {
                self.config = config;
            }

            Message::LaunchUrl(url) => {
                if let Err(err) = open::that_detached(&url) {
                    eprintln!("failed to open {url:?}: {err}");
                }
            }

            // === Authentication ===
            Message::LoginTokenInput(input) => {
                self.login_token_input = input;
            }

            Message::LoginRefreshTokenInput(input) => {
                self.login_refresh_token_input = input;
            }

            Message::SubmitToken => {
                let token = self.login_token_input.trim().to_string();
                eprintln!("[login] SubmitToken called, token length: {}", token.len());
                if !token.is_empty() {
                    eprintln!("[login] Token is not empty, proceeding with auth...");
                    self.auth_state = AuthState::Authenticating;
                    self.manual_login = true;
                    self.login_error = None;
                    self.session_store.invalidate();
                    self.session_store = keyring::SessionStore::new();
                    let refresh_token = self.login_refresh_token_input.trim();
                    self.api_client = Some(self.session_store.client(&token, Some(refresh_token)));

                    // Also save to config as fallback
                    self.config.oauth_token = Some(token);
                    if let Ok(config_context) =
                        cosmic_config::Config::new(Self::APP_ID, Config::VERSION)
                    {
                        let _ = self.config.write_entry(&config_context);
                        eprintln!("[login] Token saved to config");
                    }

                    // Fetch user info
                    eprintln!("[login] Fetching user info from API...");
                    let client = self.api_client.clone().unwrap();
                    return Self::load_user(client);
                } else {
                    eprintln!("[login] Token is empty, ignoring submit");
                }
            }

            Message::RetryLogin => {
                if let Some(client) = self.api_client.clone() {
                    self.auth_state = AuthState::Authenticating;
                    return Self::load_user(client);
                }
            }

            Message::Logout => {
                self.auth_state = AuthState::NotAuthenticated;
                self.api_client = None;
                self.current_user = None;
                self.login_token_input.clear();
                self.login_refresh_token_input.clear();
                self.login_error = None;
                self.session_store.invalidate();
                self.likes = PaginatedData::default();
                self.history = PaginatedData::default();
                self.feed = PaginatedData::default();
                self.following = PaginatedData::default();

                // Stop playback, clear the queue and the preloaded audio
                if let Some(player) = &self.player {
                    player.reset();
                    player.set_client(None);
                }

                // Delete token from keyring (if available)
                let _ = keyring::delete_token();

                // Clear token from config
                self.config.oauth_token = None;
                if let Ok(config_context) =
                    cosmic_config::Config::new(Self::APP_ID, Config::VERSION)
                {
                    let _ = self.config.write_entry(&config_context);
                }
            }

            Message::UserLoaded(result) => {
                eprintln!("[login] UserLoaded message received");
                match result {
                    Ok(user) => {
                        eprintln!("[login] Authentication successful! User: {}", user.username);
                        // Load user's avatar if available
                        let mut tasks: Vec<Task<cosmic::Action<Message>>> =
                            vec![cosmic::task::message(cosmic::Action::App(Message::LoadLikes))];
                        if let Some(avatar_url) = &user.avatar_url
                            && !self.artwork_cache.contains_key(avatar_url)
                            && !self.artwork_loading.contains(avatar_url)
                        {
                            tasks.push(cosmic::task::message(cosmic::Action::App(
                                Message::LoadArtwork(avatar_url.clone()),
                            )));
                        }
                        self.current_user = Some(user);
                        self.auth_state = AuthState::Authenticated;
                        if let Some(player) = &self.player {
                            player.set_client(self.api_client.clone());
                        }
                        // Save the tokens once they've worked. A renewal while checking
                        // may have replaced the ones signed in with.
                        if let Some(client) = &self.api_client {
                            self.session_store.save(|| client.session_tokens());
                        }
                        return cosmic::task::batch(tasks);
                    }
                    Err(err) => {
                        eprintln!("[login] Authentication failed: {err}");
                        if !self.session_store.is_rejected() {
                            // Probably offline: keep the client so it can be retried
                            self.auth_state = AuthState::Failed(err);
                        } else if self.manual_login {
                            self.session_store.invalidate();
                            self.api_client = None;
                            self.login_error = Some(
                                "SoundCloud didn't accept those tokens. Log in again in a new private window and copy them from there."
                                    .to_string(),
                            );
                            self.auth_state = AuthState::NotAuthenticated;
                        } else {
                            self.auth_state = AuthState::Expired;
                        }
                    }
                }
            }

            // === Library Navigation ===
            Message::SwitchTab(entity) => {
                self.tab_model.activate(entity);
                if let Some(tab) = self.tab_model.active_data::<LibraryTab>() {
                    self.current_tab = *tab;

                    match self.current_tab {
                        LibraryTab::Likes if self.likes.items.is_empty() && !self.likes.loading => {
                            return cosmic::task::message(cosmic::Action::App(Message::LoadLikes));
                        }
                        LibraryTab::History
                            if self.history.items.is_empty() && !self.history.loading =>
                        {
                            return cosmic::task::message(cosmic::Action::App(Message::LoadHistory));
                        }
                        LibraryTab::Feed if self.feed.items.is_empty() && !self.feed.loading => {
                            return cosmic::task::message(cosmic::Action::App(Message::LoadFeed));
                        }
                        LibraryTab::Following if self.following.items.is_empty() && !self.following.loading => {
                            return cosmic::task::message(cosmic::Action::App(Message::LoadFollowing));
                        }
                        _ => {}
                    }
                }
            }

            // === Likes ===
            Message::LoadLikes => {
                if let (Some(client), Some(user)) = (&self.api_client, &self.current_user) {
                    self.likes.loading = true;
                    let client = client.clone();
                    let user_id = user.id;
                    return cosmic::task::future(async move {
                        match client.get_user_likes(user_id, None).await {
                            Ok((tracks, next)) => Message::LikesLoaded(Ok((tracks, next))),
                            Err(e) => Message::LikesLoaded(Err(e.to_string())),
                        }
                    })
                    .map(cosmic::Action::App);
                }
            }

            Message::LoadMoreLikes => {
                if let (Some(client), Some(user), Some(next_href)) =
                    (&self.api_client, &self.current_user, &self.likes.next_href)
                {
                    self.likes.loading = true;
                    let client = client.clone();
                    let next = next_href.clone();
                    let user_id = user.id;
                    return cosmic::task::future(async move {
                        match client.get_user_likes(user_id, Some(&next)).await {
                            Ok((tracks, next)) => Message::LikesLoaded(Ok((tracks, next))),
                            Err(e) => Message::LikesLoaded(Err(e.to_string())),
                        }
                    })
                    .map(cosmic::Action::App);
                }
            }

            Message::LikesLoaded(result) => {
                self.likes.loading = false;
                match result {
                    Ok((tracks, next_href)) => {
                        // Queue artwork loading for new tracks
                        let artwork_urls: Vec<_> = tracks
                            .iter()
                            .filter_map(|t| t.artwork_url.clone())
                            .filter(|url| !self.artwork_cache.contains_key(url) && !self.artwork_loading.contains(url))
                            .collect();

                        self.liked_track_ids.extend(tracks.iter().map(|t| t.id));
                        self.likes.items.extend(tracks);
                        self.likes.next_href = next_href;

                        // Load artwork
                        if !artwork_urls.is_empty() {
                            let tasks: Vec<Task<cosmic::Action<Message>>> = artwork_urls
                                .into_iter()
                                .map(|url| cosmic::task::message(cosmic::Action::App(Message::LoadArtwork(url))))
                                .collect();
                            return cosmic::task::batch(tasks);
                        }
                    }
                    Err(err) => {
                        eprintln!("Failed to load likes: {err}");
                    }
                }
            }

            Message::LikesScrolled(viewport) => {
                // Auto-load more when scrolled near bottom (80% threshold)
                let scroll_percentage = viewport.relative_offset().y;
                if scroll_percentage > 0.8
                    && self.likes.next_href.is_some()
                    && !self.likes.loading
                {
                    return cosmic::task::message(cosmic::Action::App(Message::LoadMoreLikes));
                }
            }

            Message::ToggleLike(track_id) => {
                if let (Some(client), Some(user)) = (&self.api_client, &self.current_user) {
                    let client = client.clone();
                    let user_id = user.id;
                    let was_liked = self.liked_track_ids.contains(&track_id);
                    // Optimistic toggle
                    if was_liked {
                        self.liked_track_ids.remove(&track_id);
                    } else {
                        self.liked_track_ids.insert(track_id);
                    }
                    return cosmic::task::future(async move {
                        let result = if was_liked {
                            client.unlike_track(user_id, track_id).await
                        } else {
                            client.like_track(user_id, track_id).await
                        };
                        Message::LikeResult(track_id, !was_liked, result.map_err(|e| e.to_string()))
                    })
                    .map(cosmic::Action::App);
                }
            }

            Message::LikeResult(track_id, was_like, result) => {
                if let Err(err) = result {
                    eprintln!("Failed to toggle like for track {track_id}: {err}");
                    // Revert optimistic toggle
                    if was_like {
                        self.liked_track_ids.remove(&track_id);
                    } else {
                        self.liked_track_ids.insert(track_id);
                    }
                }
            }

            // === History ===
            Message::LoadHistory => {
                if let Some(client) = &self.api_client {
                    self.history.loading = true;
                    let client = client.clone();
                    return cosmic::task::future(async move {
                        match client.get_history(None).await {
                            Ok((tracks, next)) => Message::HistoryLoaded(Ok((tracks, next))),
                            Err(e) => Message::HistoryLoaded(Err(e.to_string())),
                        }
                    })
                    .map(cosmic::Action::App);
                }
            }

            Message::HistoryLoaded(result) => {
                self.history.loading = false;
                match result {
                    Ok((tracks, next_href)) => {
                        // Queue artwork loading for new tracks
                        let artwork_urls: Vec<_> = tracks
                            .iter()
                            .filter_map(|t| t.artwork_url.clone())
                            .filter(|url| !self.artwork_cache.contains_key(url) && !self.artwork_loading.contains(url))
                            .collect();

                        self.history.items.extend(tracks);
                        self.history.next_href = next_href;

                        // Load artwork
                        if !artwork_urls.is_empty() {
                            let tasks: Vec<Task<cosmic::Action<Message>>> = artwork_urls
                                .into_iter()
                                .map(|url| cosmic::task::message(cosmic::Action::App(Message::LoadArtwork(url))))
                                .collect();
                            return cosmic::task::batch(tasks);
                        }
                    }
                    Err(err) => {
                        eprintln!("Failed to load history: {err}");
                    }
                }
            }

            // === Feed and Following ===
            Message::LoadFeed | Message::LoadMoreFeed => {
                let next = if matches!(message, Message::LoadMoreFeed) {
                    let Some(next) = self.feed.next_href.clone() else {
                        return Task::none();
                    };
                    Some(next)
                } else {
                    // Starting again, to see what's new
                    self.feed = PaginatedData::default();
                    None
                };
                if let Some(client) = self.api_client.clone() {
                    self.feed.loading = true;
                    return cosmic::task::future(async move {
                        Message::FeedLoaded(client.get_feed(next.as_deref()).await.map_err(|e| e.to_string()))
                    })
                    .map(cosmic::Action::App);
                }
            }

            Message::FeedLoaded(result) => {
                self.feed.loading = false;
                match result {
                    Ok((items, next_href)) => {
                        let artwork = items.iter().filter_map(|item| item.track.artwork_url.clone()).collect();
                        self.feed.items.extend(items);
                        self.feed.next_href = next_href;
                        return self.load_artwork(artwork);
                    }
                    Err(err) => eprintln!("Failed to load the feed: {err}"),
                }
            }

            Message::LoadFollowing | Message::LoadMoreFollowing => {
                let next = if matches!(message, Message::LoadMoreFollowing) {
                    let Some(next) = self.following.next_href.clone() else {
                        return Task::none();
                    };
                    Some(next)
                } else {
                    self.following = PaginatedData::default();
                    None
                };
                if let (Some(client), Some(user)) = (self.api_client.clone(), &self.current_user) {
                    self.following.loading = true;
                    let user_id = user.id;
                    return cosmic::task::future(async move {
                        Message::FollowingLoaded(
                            client.get_followings(user_id, next.as_deref()).await.map_err(|e| e.to_string()),
                        )
                    })
                    .map(cosmic::Action::App);
                }
            }

            Message::FollowingLoaded(result) => {
                self.following.loading = false;
                match result {
                    Ok((users, next_href)) => {
                        let avatars = users.iter().filter_map(|user| user.avatar_url.clone()).collect();
                        self.following.items.extend(users);
                        self.following.next_href = next_href;
                        return self.load_artwork(avatars);
                    }
                    Err(err) => eprintln!("Failed to load who you follow: {err}"),
                }
            }

            // === Track Actions ===
            Message::PlayTrack(track) => {
                // Set playlist from current view
                let playlist = match self.current_tab {
                    LibraryTab::Likes => self.likes.items.clone(),
                    LibraryTab::History => self.history.items.clone(),
                    _ => vec![track.clone()],
                };
                let index = playlist.iter().position(|t| t.id == track.id).unwrap_or(0);

                return cosmic::task::message(cosmic::Action::App(Message::PlayTrackInPlaylist(
                    track, playlist, index,
                )));
            }

            Message::PlayTrackInPlaylist(_track, playlist, index) => {
                if let Some(player) = &self.player {
                    player.play_queue(playlist, index);
                }
            }

            // === Player ===
            Message::PlayerReady(player) => {
                player.set_client(self.api_client.clone());
                player.set_scrobbler(self.rocksky_credentials.clone());
                player.set_repeat_mode(self.config.repeat_mode);
                player.set_shuffle(self.config.shuffle);
                player.set_autoplay(self.config.autoplay);
                // The player stays at full volume: the volume slider sets the system volume
                self.player = Some(player);
            }

            Message::Player(event) => match event {
                PlayerEvent::QueueChanged { tracks, index } => {
                    self.queue = tracks;
                    self.queue_index = index;
                    self.playback_position = 0.0;
                    self.playback_error = None;
                    self.update_mpris_track();
                    return self.load_current_artwork();
                }
                PlayerEvent::QueueUpdated { tracks, index } => {
                    self.queue = tracks;
                    self.queue_index = index;
                    self.update_mpris_can_go();
                    let artwork = self.queue.iter().filter_map(|t| t.artwork_url.clone()).collect();
                    return self.load_artwork(artwork);
                }
                PlayerEvent::IndexChanged(index) => {
                    self.queue_index = Some(index);
                    self.playback_position = 0.0;
                    self.playback_error = None;
                    self.update_mpris_track();
                    return self.load_current_artwork();
                }
                PlayerEvent::Status(status) => {
                    self.playback_status = status;
                    self.send_mpris(mpris::Update::Status(status));
                }
                PlayerEvent::Position(seconds) => {
                    // Playback moves on a second or so between reports; more is a seek
                    let seeked = (seconds - self.playback_position).abs() > 2.0;
                    self.playback_position = seconds;
                    self.send_mpris(mpris::Update::Position { seconds, seeked });
                }
                PlayerEvent::DrmProtected { track_url } => {
                    self.playback_error = Some("This track's DRM only works in a browser, so it was opened there.".into());
                    if !track_url.is_empty()
                        && let Err(e) = open_in_browser(&track_url)
                    {
                        eprintln!("Failed to open browser: {e}");
                    }
                }
                PlayerEvent::Error(message) => {
                    eprintln!("[playback] {message}");
                    self.playback_error = Some(message);
                }
                // DJ mode is only in the macOS app so far, so nothing here starts it
                PlayerEvent::DjChanged(_) => {}
            },

            Message::TogglePlayPause => {
                if let Some(player) = &self.player {
                    player.toggle_play_pause();
                }
            }

            Message::NextTrack => {
                if let Some(player) = &self.player {
                    player.next();
                }
            }

            Message::PreviousTrack => {
                if let Some(player) = &self.player {
                    player.previous();
                }
            }

            Message::SetVolume(vol) => {
                self.volume = vol.clamp(0.0, 1.0);
                // Set system volume instead of internal player volume
                system_volume::set_volume(self.volume);
            }

            Message::SeekTo(seconds) => self.seek_position = Some(seconds),

            Message::SeekReleased => {
                if let Some(seconds) = self.seek_position.take()
                    && let Some(player) = &self.player
                {
                    self.playback_position = seconds;
                    player.seek(seconds);
                }
            }

            Message::ToggleShuffle => self.set_shuffle(!self.config.shuffle),

            Message::CycleRepeat => {
                // Off → All → One → Off
                self.set_repeat_mode(match self.config.repeat_mode {
                    RepeatMode::None => RepeatMode::All,
                    RepeatMode::All => RepeatMode::One,
                    RepeatMode::One => RepeatMode::None,
                });
            }

            Message::ToggleAutoplay => {
                self.config.autoplay = !self.config.autoplay;
                self.save_config();
                if let Some(player) = &self.player {
                    player.set_autoplay(self.config.autoplay);
                }
                self.update_mpris_can_go();
            }

            // === Queue ===
            Message::PlayQueueItem(index) => {
                if let Some(player) = &self.player {
                    player.play_index(index);
                }
            }

            Message::PlayNext(tracks) => {
                self.track_menu = None;
                if let Some(player) = &self.player {
                    player.play_next(tracks);
                }
            }

            Message::AddToQueue(tracks) => {
                self.track_menu = None;
                if let Some(player) = &self.player {
                    player.add_to_queue(tracks);
                }
            }

            Message::RemoveFromQueue(index) => {
                if let Some(player) = &self.player {
                    player.remove_from_queue(index);
                }
            }

            Message::ToggleTrackMenu(track_id) => {
                self.track_menu = if self.track_menu == Some(track_id) { None } else { Some(track_id) };
            }

            Message::CloseTrackMenu => self.track_menu = None,

            // === Desktop media controls ===
            Message::MprisReady(handle) => {
                handle.send(mpris::Update::Shuffle(self.config.shuffle));
                handle.send(mpris::Update::Repeat(self.config.repeat_mode));
                handle.send(mpris::Update::Status(self.playback_status));
                self.mpris = Some(handle);
                self.update_mpris_track();
            }

            Message::Mpris(command) => {
                let Some(player) = &self.player else {
                    return Task::none();
                };
                match command {
                    mpris::Command::PlayPause => player.toggle_play_pause(),
                    mpris::Command::Play => player.play(),
                    mpris::Command::Pause | mpris::Command::Stop => player.pause(),
                    mpris::Command::Next => player.next(),
                    mpris::Command::Previous => player.previous(),
                    mpris::Command::SeekBy(offset) => {
                        let duration = self.current_track().map_or(0.0, |t| t.duration as f32 / 1000.0);
                        let target = self.playback_position + offset;
                        // MPRIS says seeking past the end goes to the next track
                        if target >= duration {
                            player.next();
                        } else {
                            player.seek(target.max(0.0));
                        }
                    }
                    mpris::Command::SetPosition { track_id, seconds } => {
                        // Ignored if the track has changed since the desktop asked
                        if self.current_track().is_some_and(|t| t.id == track_id) {
                            player.seek(seconds.max(0.0));
                        }
                    }
                    mpris::Command::SetShuffle(on) => self.set_shuffle(on),
                    mpris::Command::SetRepeat(mode) => self.set_repeat_mode(mode),
                }
            }

            // === Artwork ===
            Message::LoadArtwork(url) => {
                if !self.artwork_cache.contains_key(&url) && !self.artwork_loading.contains(&url) {
                    self.artwork_loading.insert(url.clone());
                    return cosmic::task::future(async move {
                        match reqwest::get(&url).await {
                            Ok(response) => match response.bytes().await {
                                Ok(bytes) => Message::ArtworkLoaded(url, bytes.to_vec()),
                                Err(_) => Message::ArtworkLoaded(url, Vec::new()),
                            },
                            Err(_) => Message::ArtworkLoaded(url, Vec::new()),
                        }
                    })
                    .map(cosmic::Action::App);
                }
            }

            Message::ArtworkLoaded(url, data) => {
                self.artwork_loading.remove(&url);
                if !data.is_empty() {
                    self.artwork_cache
                        .insert(url, image::Handle::from_bytes(data));
                }
            }

            // === Artist Navigation ===
            Message::NavigateToArtist(user_id, username, avatar_url) => {
                // Update recent artists list
                let recent_artist = RecentArtist {
                    id: user_id,
                    username: username.clone(),
                    avatar_url: avatar_url.clone(),
                };

                // Remove if already exists, then add to front
                self.config
                    .recent_artists
                    .retain(|a| a.id != user_id);
                self.config.recent_artists.insert(0, recent_artist);

                // Keep only 10 most recent
                self.config.recent_artists.truncate(10);

                // Save to config
                if let Ok(config_context) =
                    cosmic_config::Config::new(Self::APP_ID, Config::VERSION)
                {
                    let _ = self.config.write_entry(&config_context);
                }

                // Switch to artist page
                self.current_page = Page::Artist(user_id);
                self.artist_user = None;
                self.artist_albums = Vec::new();
                self.artist_tracks = PaginatedData { loading: true, ..PaginatedData::default() };
                self.artist_tab = ArtistTab::default();
                self.artist_tab_model.activate_position(0);
                self.artist_album_filter = AlbumTypeFilter::default();

                // Rebuild nav with recent artists
                self.rebuild_nav();

                // Fetch artist data
                if let Some(client) = &self.api_client {
                    let client = client.clone();
                    return cosmic::task::future(async move {
                        match client.get_user(user_id).await {
                            Ok(user) => Message::ArtistLoaded(Ok(user)),
                            Err(e) => Message::ArtistLoaded(Err(e.to_string())),
                        }
                    })
                    .map(cosmic::Action::App);
                }
            }

            Message::NavigateToLibrary => {
                self.current_page = Page::Library;
                self.rebuild_nav();
            }

            Message::ArtistLoaded(result) => match result {
                Ok(user) => {
                    let user_id = user.id;

                    // Load avatar artwork if available
                    let avatar_task = if let Some(avatar_url) = &user.avatar_url {
                        if !self.artwork_cache.contains_key(avatar_url)
                            && !self.artwork_loading.contains(avatar_url)
                        {
                            Some(cosmic::task::message(cosmic::Action::App(
                                Message::LoadArtwork(avatar_url.clone()),
                            )))
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    self.artist_user = Some(user);

                    // Load albums and tracks in parallel
                    if let Some(client) = &self.api_client {
                        let client1 = client.clone();
                        let client2 = client.clone();

                        let albums_task = cosmic::task::future(async move {
                            match client1.get_user_albums(user_id).await {
                                Ok(albums) => Message::ArtistAlbumsLoaded(Ok(albums)),
                                Err(e) => Message::ArtistAlbumsLoaded(Err(e.to_string())),
                            }
                        })
                        .map(cosmic::Action::App);

                        let tracks_task = cosmic::task::future(async move {
                            match client2.get_user_tracks(user_id, None).await {
                                Ok((tracks, next)) => Message::ArtistTracksLoaded(Ok((tracks, next))),
                                Err(e) => Message::ArtistTracksLoaded(Err(e.to_string())),
                            }
                        })
                        .map(cosmic::Action::App);

                        let mut tasks = vec![albums_task, tracks_task];
                        if let Some(avatar) = avatar_task {
                            tasks.push(avatar);
                        }
                        return Task::batch(tasks);
                    }
                }
                Err(err) => {
                    eprintln!("Failed to load artist: {err}");
                }
            },

            Message::ArtistAlbumsLoaded(result) => {
                if let Ok(albums) = result {
                    // Load album artwork
                    let artwork_tasks: Vec<_> = albums
                        .iter()
                        .filter_map(|album| {
                            album.artwork_url.as_ref().and_then(|url| {
                                if !self.artwork_cache.contains_key(url)
                                    && !self.artwork_loading.contains(url)
                                {
                                    Some(cosmic::task::message(cosmic::Action::App(
                                        Message::LoadArtwork(url.clone()),
                                    )))
                                } else {
                                    None
                                }
                            })
                        })
                        .collect();

                    self.artist_albums = dedup_albums(albums);

                    if !artwork_tasks.is_empty() {
                        return Task::batch(artwork_tasks);
                    }
                }
            }

            Message::ArtistTracksLoaded(result) => {
                match result {
                    Ok((tracks, next_href)) => {
                        // Load track artwork
                        let artwork_tasks: Vec<_> = tracks
                            .iter()
                            .filter_map(|track| {
                                track.artwork_url.as_ref().and_then(|url| {
                                    if !self.artwork_cache.contains_key(url)
                                        && !self.artwork_loading.contains(url)
                                    {
                                        Some(cosmic::task::message(cosmic::Action::App(
                                            Message::LoadArtwork(url.clone()),
                                        )))
                                    } else {
                                        None
                                    }
                                })
                            })
                            .collect();

                        self.artist_tracks.items.extend(tracks);
                        self.artist_tracks.next_href = next_href;
                        self.artist_tracks.loading = false;

                        if !artwork_tasks.is_empty() {
                            return Task::batch(artwork_tasks);
                        }
                    }
                    Err(err) => {
                        eprintln!("Failed to load artist tracks: {err}");
                        self.artist_tracks.loading = false;
                    }
                }
            }

            Message::LoadMoreArtistTracks => {
                if let (Some(client), Page::Artist(user_id), Some(next_href)) = (
                    &self.api_client,
                    &self.current_page,
                    &self.artist_tracks.next_href,
                ) {
                    self.artist_tracks.loading = true;
                    let client = client.clone();
                    let next = next_href.clone();
                    let user_id = *user_id;
                    return cosmic::task::future(async move {
                        match client.get_user_tracks(user_id, Some(&next)).await {
                            Ok((tracks, next)) => Message::ArtistTracksLoaded(Ok((tracks, next))),
                            Err(e) => Message::ArtistTracksLoaded(Err(e.to_string())),
                        }
                    })
                    .map(cosmic::Action::App);
                }
            }

            Message::SwitchArtistTab(entity) => {
                self.artist_tab_model.activate(entity);
                if let Some(tab) = self.artist_tab_model.active_data::<ArtistTab>() {
                    self.artist_tab = *tab;
                }
            }

            Message::SetAlbumTypeFilter(index) => {
                if let Some(filter) = AlbumTypeFilter::all().get(index) {
                    self.artist_album_filter = *filter;
                }
            }

            // === Album Playback ===
            Message::PlayAlbum(album_id) => {
                if let Some(client) = &self.api_client {
                    let client = client.clone();
                    return cosmic::task::future(async move {
                        match client.get_playlist_tracks(album_id).await {
                            Ok(tracks) => Message::AlbumTracksLoaded(Ok(tracks)),
                            Err(e) => Message::AlbumTracksLoaded(Err(e.to_string())),
                        }
                    })
                    .map(cosmic::Action::App);
                }
            }

            Message::AlbumTracksLoaded(result) => {
                if let Ok(tracks) = result {
                    if !tracks.is_empty() {
                        // Set as playlist and play first track
                        let first_track = tracks[0].clone();
                        let playlist = tracks;
                        return cosmic::task::message(cosmic::Action::App(
                            Message::PlayTrackInPlaylist(first_track, playlist, 0),
                        ));
                    }
                } else if let Err(e) = result {
                    eprintln!("Failed to load album tracks: {e}");
                }
            }

            // === Search ===
            Message::NavigateToSearch => {
                self.current_page = Page::Search;
                self.rebuild_nav();
            }

            Message::SearchQueryInput(query) => {
                self.search_query = query;
            }

            Message::SubmitSearch => {
                let query = self.search_query.trim().to_string();
                if !query.is_empty()
                    && let Some(client) = self.api_client.clone()
                {
                    self.search_submitted.clone_from(&query);
                    self.search_tracks = PaginatedData::loading();
                    self.search_albums = PaginatedData::loading();
                    self.search_artists = PaginatedData::loading();
                    // All three at once, so switching tabs shows results straight away
                    return cosmic::task::batch([
                        search_tracks(client.clone(), query.clone(), None),
                        search_albums(client.clone(), query.clone(), None),
                        search_artists(client, query, None),
                    ]);
                }
            }

            Message::SwitchSearchScope(entity) => {
                self.search_scope_model.activate(entity);
            }

            Message::SearchTracksLoaded(query, result) => {
                if query == self.search_submitted {
                    self.search_tracks.loading = false;
                    match result {
                        Ok((tracks, next_href)) => {
                            let artwork = tracks.iter().filter_map(|t| t.artwork_url.clone()).collect::<Vec<_>>();
                            self.search_tracks.items.extend(tracks);
                            self.search_tracks.next_href = next_href;
                            return self.load_artwork(artwork);
                        }
                        Err(err) => eprintln!("Failed to search tracks: {err}"),
                    }
                }
            }

            Message::SearchAlbumsLoaded(query, result) => {
                if query == self.search_submitted {
                    self.search_albums.loading = false;
                    match result {
                        Ok((albums, next_href)) => {
                            let artwork = albums.iter().filter_map(|a| a.artwork_url.clone()).collect::<Vec<_>>();
                            self.search_albums.items.extend(albums);
                            self.search_albums.next_href = next_href;
                            return self.load_artwork(artwork);
                        }
                        Err(err) => eprintln!("Failed to search albums: {err}"),
                    }
                }
            }

            Message::SearchArtistsLoaded(query, result) => {
                if query == self.search_submitted {
                    self.search_artists.loading = false;
                    match result {
                        Ok((users, next_href)) => {
                            let avatars = users.iter().filter_map(|u| u.avatar_url.clone()).collect::<Vec<_>>();
                            self.search_artists.items.extend(users);
                            self.search_artists.next_href = next_href;
                            return self.load_artwork(avatars);
                        }
                        Err(err) => eprintln!("Failed to search artists: {err}"),
                    }
                }
            }

            Message::LoadMoreSearchResults => {
                let Some(client) = self.api_client.clone() else {
                    return Task::none();
                };
                let query = self.search_submitted.clone();
                match self.search_scope() {
                    SearchScope::Tracks => {
                        if let Some(next) = self.search_tracks.next_href.clone()
                            && !self.search_tracks.loading
                        {
                            self.search_tracks.loading = true;
                            return search_tracks(client, query, Some(next));
                        }
                    }
                    SearchScope::Albums => {
                        if let Some(next) = self.search_albums.next_href.clone()
                            && !self.search_albums.loading
                        {
                            self.search_albums.loading = true;
                            return search_albums(client, query, Some(next));
                        }
                    }
                    SearchScope::Artists => {
                        if let Some(next) = self.search_artists.next_href.clone()
                            && !self.search_artists.loading
                        {
                            self.search_artists.loading = true;
                            return search_artists(client, query, Some(next));
                        }
                    }
                }
            }

            // === Recommendations ===
            Message::NavigateToRecommendations => {
                self.current_page = Page::Recommendations;
                self.rebuild_nav();

                // Load recommendations if not already loaded
                if self.recommendations.is_empty() && !self.recommendations_loading {
                    return cosmic::task::message(cosmic::Action::App(Message::LoadRecommendations));
                }
            }

            Message::LoadRecommendations => {
                if let Some(client) = &self.api_client {
                    self.recommendations_loading = true;
                    let client = client.clone();
                    return cosmic::task::future(async move {
                        match client.get_recommendations().await {
                            Ok(playlists) => Message::RecommendationsLoaded(Ok(playlists)),
                            Err(e) => Message::RecommendationsLoaded(Err(e.to_string())),
                        }
                    })
                    .map(cosmic::Action::App);
                }
            }

            Message::RecommendationsLoaded(result) => {
                self.recommendations_loading = false;
                match result {
                    Ok(playlists) => {
                        // Queue artwork loading for playlists
                        let artwork_urls: Vec<_> = playlists
                            .iter()
                            .filter_map(|p| p.artwork_url.clone())
                            .filter(|url| {
                                !self.artwork_cache.contains_key(url)
                                    && !self.artwork_loading.contains(url)
                            })
                            .collect();

                        self.recommendations = playlists;

                        if !artwork_urls.is_empty() {
                            let tasks: Vec<Task<cosmic::Action<Message>>> = artwork_urls
                                .into_iter()
                                .map(|url| {
                                    cosmic::task::message(cosmic::Action::App(Message::LoadArtwork(
                                        url,
                                    )))
                                })
                                .collect();
                            return cosmic::task::batch(tasks);
                        }
                    }
                    Err(err) => {
                        eprintln!("Failed to load recommendations: {err}");
                    }
                }
            }

            Message::PlayPlaylist(playlist_id) => {
                // Reuse the album/playlist loading logic
                return cosmic::task::message(cosmic::Action::App(Message::PlayAlbum(playlist_id)));
            }

            // === Rocksky Settings ===
            Message::RockskyApiKeyInput(input) => {
                self.rocksky_api_key_input = input;
            }
            Message::RockskySharedSecretInput(input) => {
                self.rocksky_shared_secret_input = input;
            }
            Message::RockskySessionKeyInput(input) => {
                self.rocksky_session_key_input = input;
            }
            Message::RockskyHandleInput(input) => {
                self.rocksky_handle_input = input;
            }
            Message::RockskySignIn => {
                let handle = self.rocksky_handle_input.clone();
                self.rocksky_save_message = Some(fl!("rocksky-approve-in-browser"));
                let (task, handle_) = cosmic::task::future(async move {
                    let result = async {
                        let login = rocksky::Login::start(&handle).await.map_err(|e| e.to_string())?;
                        open::that_detached(&login.authorize_url)
                            .map_err(|e| format!("Couldn't open your browser: {e}"))?;
                        let handle = login.handle.clone();
                        let session_key = login.session_key().await.map_err(|e| e.to_string())?;
                        Ok((handle, session_key))
                    }
                    .await;
                    Message::RockskySignedIn(result)
                })
                .abortable();
                // Replacing an earlier sign-in drops its handle, which stops it
                self.rocksky_sign_in = Some(handle_.abort_on_drop());
                return task.map(cosmic::Action::App);
            }
            Message::CancelRockskySignIn => {
                self.rocksky_sign_in = None;
                self.rocksky_save_message = None;
            }
            Message::RockskySignedIn(result) => {
                self.rocksky_sign_in = None;
                match result {
                    Ok((handle, session_key)) => {
                        self.rocksky_handle_input = handle;
                        self.rocksky_session_key_input = session_key;
                        self.save_rocksky_credentials();
                    }
                    Err(error) => self.rocksky_save_message = Some(error),
                }
            }
            Message::SaveRockskyCredentials => self.save_rocksky_credentials(),
            Message::ClearRockskyCredentials => {
                if let Err(e) = keyring::delete_rocksky_credentials() {
                    eprintln!("[rocksky] Couldn't delete the credentials from the keyring: {e}");
                }
                self.rocksky_sign_in = None;
                self.rocksky_credentials = None;
                if let Some(player) = &self.player {
                    player.set_scrobbler(None);
                }
                self.rocksky_api_key_input.clear();
                self.rocksky_shared_secret_input.clear();
                self.rocksky_session_key_input.clear();
                self.rocksky_save_message = None;
            }
        }
        Task::none()
    }

    fn on_nav_select(&mut self, id: nav_bar::Id) -> Task<cosmic::Action<Self::Message>> {
        self.nav.activate(id);

        // Handle page navigation based on nav data
        if let Some(page) = self.nav.data::<Page>(id) {
            match page {
                Page::Library => {
                    self.current_page = Page::Library;
                }
                Page::Artist(user_id) => {
                    // Navigate to artist page - find the artist info from recent_artists
                    if let Some(artist) = self
                        .config
                        .recent_artists
                        .iter()
                        .find(|a| a.id == *user_id)
                    {
                        let user_id = artist.id;
                        let username = artist.username.clone();
                        let avatar_url = artist.avatar_url.clone();
                        return cosmic::task::message(cosmic::Action::App(
                            Message::NavigateToArtist(user_id, username, avatar_url),
                        ));
                    }
                }
                Page::Search => {
                    return cosmic::task::message(cosmic::Action::App(Message::NavigateToSearch));
                }
                Page::Recommendations => {
                    return cosmic::task::message(cosmic::Action::App(
                        Message::NavigateToRecommendations,
                    ));
                }
            }
        }

        self.update_title()
    }
}

impl AppModel {
    pub fn update_title(&mut self) -> Task<cosmic::Action<Message>> {
        let mut window_title = fl!("app-title");

        if let Some(page) = self.nav.text(self.nav.active()) {
            window_title.push_str(" — ");
            window_title.push_str(page);
        }

        if let Some(id) = self.core.main_window_id() {
            self.set_window_title(window_title, id)
        } else {
            Task::none()
        }
    }

    /// Rebuild the navigation model with Library, Search, Recommendations, and recent artists
    fn rebuild_nav(&mut self) {
        self.nav.clear();

        // Clone data we need to avoid borrow issues
        let recent_artists: Vec<_> = self
            .config
            .recent_artists
            .iter()
            .map(|a| (a.id, a.username.clone()))
            .collect();
        let current_page = self.current_page.clone();

        // Add Library entry
        let library_id = self
            .nav
            .insert()
            .text(fl!("library"))
            .icon(icon::from_name("folder-music-symbolic"))
            .data::<Page>(Page::Library)
            .id();

        // Add Search entry
        let search_id = self
            .nav
            .insert()
            .text(fl!("search"))
            .icon(icon::from_name("system-search-symbolic"))
            .data::<Page>(Page::Search)
            .id();

        // Add Recommendations entry
        let recommendations_id = self
            .nav
            .insert()
            .text(fl!("recommendations"))
            .icon(icon::from_name("starred-symbolic"))
            .data::<Page>(Page::Recommendations)
            .id();

        // Add recent artists section header and entries
        let mut artist_nav_id = None;
        if !recent_artists.is_empty() {
            // Add "Recent Artists" section header (no icon, no page data = non-navigable)
            let header_id = self
                .nav
                .insert()
                .text(fl!("recent-artists"))
                .id();
            self.nav.divider_above_set(header_id, true);
        }

        for (artist_id, username) in recent_artists {
            let nav_id = self
                .nav
                .insert()
                .text(username)
                .icon(icon::from_name("system-users-symbolic"))
                .data::<Page>(Page::Artist(artist_id))
                .id();

            if let Page::Artist(current_id) = &current_page
                && *current_id == artist_id
            {
                artist_nav_id = Some(nav_id);
            }
        }

        // Activate the appropriate nav item based on current page
        match current_page {
            Page::Library => {
                self.nav.activate(library_id);
            }
            Page::Artist(_) => {
                if let Some(nav_id) = artist_nav_id {
                    self.nav.activate(nav_id);
                }
            }
            Page::Search => {
                self.nav.activate(search_id);
            }
            Page::Recommendations => {
                self.nav.activate(recommendations_id);
            }
        }
    }

    /// Main layout with content based on current page and player bar at bottom
    fn view_main_layout(&self) -> Element<'_, Message> {
        let content: Element<_> = match &self.current_page {
            Page::Library => self.view_library(),
            Page::Artist(_) => self.view_artist(),
            Page::Search => self.view_search(),
            Page::Recommendations => self.view_recommendations(),
        };

        widget::column::with_capacity(2)
            .push(
                widget::container(content)
                    .width(Length::Fill)
                    .height(Length::FillPortion(4)),
            )
            .push(self.view_player_bar())
            .into()
    }

    /// Bottom player bar with transport controls
    fn view_player_bar(&self) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;
        let space_m = cosmic::theme::spacing().space_m;

        // Left: Track info
        let track_info: Element<_> = if let Some(track) = self.current_track() {
            let artwork: Element<_> = if let Some(artwork_url) = &track.artwork_url {
                if let Some(handle) = self.artwork_cache.get(artwork_url) {
                    widget::image(handle.clone())
                        .width(Length::Fixed(64.0))
                        .height(Length::Fixed(64.0))
                        .content_fit(cosmic::iced::ContentFit::Cover)
                        .into()
                } else {
                    widget::icon::from_name("audio-x-generic-symbolic")
                        .size(64)
                        .apply(Element::from)
                }
            } else {
                widget::icon::from_name("audio-x-generic-symbolic")
                    .size(64)
                    .apply(Element::from)
            };

            widget::row::with_capacity(2)
                .push(artwork)
                .push(
                    widget::column::with_capacity(2)
                        .push(widget::text::body(&track.title))
                        .push(widget::text::caption(&track.user.username)),
                )
                .spacing(space_s)
                .align_y(Alignment::Center)
                .into()
        } else {
            widget::text::caption("No track playing").into()
        };

        // Center: Transport controls
        let play_icon = match self.playback_status {
            PlaybackStatus::Playing => "media-playback-pause-symbolic",
            PlaybackStatus::Buffering => "content-loading-symbolic",
            _ => "media-playback-start-symbolic",
        };

        let like_button: Element<_> = if let Some(track) = self.current_track() {
            let track_id = track.id;
            let is_liked = self.liked_track_ids.contains(&track_id);
            let icon_name = if is_liked {
                "starred-symbolic"
            } else {
                "non-starred-symbolic"
            };
            widget::button::icon(widget::icon::from_name(icon_name))
                .on_press(Message::ToggleLike(track_id))
                .class(cosmic::theme::Button::Text)
                .into()
        } else {
            widget::horizontal_space().width(Length::Shrink).into()
        };

        let shuffle_button = widget::tooltip(
            widget::button::icon(widget::icon::from_name("media-playlist-shuffle-symbolic"))
                .selected(self.config.shuffle)
                .on_press(Message::ToggleShuffle),
            widget::text::caption(if self.config.shuffle { fl!("shuffle-on") } else { fl!("shuffle-off") }),
            widget::tooltip::Position::Top,
        );

        let (repeat_icon, repeat_label) = match self.config.repeat_mode {
            RepeatMode::None => ("media-playlist-repeat-symbolic", fl!("repeat-off")),
            RepeatMode::All => ("media-playlist-repeat-symbolic", fl!("repeat-all")),
            RepeatMode::One => ("media-playlist-repeat-song-symbolic", fl!("repeat-one")),
        };
        let repeat_button = widget::tooltip(
            widget::button::icon(widget::icon::from_name(repeat_icon))
                .selected(self.config.repeat_mode != RepeatMode::None)
                .on_press(Message::CycleRepeat),
            widget::text::caption(repeat_label),
            widget::tooltip::Position::Top,
        );

        let controls = widget::row::with_capacity(6)
            .push(shuffle_button)
            .push(
                widget::button::icon(widget::icon::from_name("media-skip-backward-symbolic"))
                    .on_press(Message::PreviousTrack),
            )
            .push(
                widget::button::icon(widget::icon::from_name(play_icon))
                    .on_press(Message::TogglePlayPause)
                    .class(cosmic::theme::Button::Suggested),
            )
            .push(
                widget::button::icon(widget::icon::from_name("media-skip-forward-symbolic"))
                    .on_press(Message::NextTrack),
            )
            .push(repeat_button)
            .push(like_button)
            .spacing(space_s)
            .align_y(Alignment::Center);

        // Progress, which can be dragged to seek once a track is loaded
        let progress_display: Element<_> = if let Some(track) = self.current_track() {
            let duration_secs = track.duration as f32 / 1000.0;
            let position_secs = self
                .seek_position
                .unwrap_or(self.playback_position)
                .clamp(0.0, duration_secs.max(0.0));
            let time_text = format!("{} / {}", format_time(position_secs), format_time(duration_secs));

            let can_seek = duration_secs > 0.0
                && matches!(self.playback_status, PlaybackStatus::Playing | PlaybackStatus::Paused);
            let progress: Element<_> = if can_seek {
                widget::slider(0.0..=duration_secs, position_secs, Message::SeekTo)
                    .on_release(Message::SeekReleased)
                    .step(0.5)
                    .width(Length::Fixed(240.0))
                    .into()
            } else {
                let ratio = if duration_secs > 0.0 { position_secs / duration_secs } else { 0.0 };
                widget::progress_bar(0.0..=1.0, ratio)
                    .width(Length::Fixed(240.0))
                    .height(Length::Fixed(4.0))
                    .into()
            };

            let caption = match &self.playback_error {
                Some(error) => widget::text::caption(error.clone()),
                None => widget::text::caption(time_text),
            };

            widget::column::with_capacity(2)
                .push(progress)
                .push(caption)
                .spacing(space_s / 2)
                .align_x(Alignment::Center)
                .into()
        } else {
            let status_text = match (&self.playback_error, self.playback_status) {
                (Some(error), _) => error.clone(),
                (None, PlaybackStatus::Buffering) => "Buffering...".to_string(),
                (None, _) => String::new(),
            };
            widget::text::caption(status_text).into()
        };

        let center = widget::column::with_capacity(2)
            .push(controls)
            .push(progress_display)
            .spacing(space_s / 2)
            .align_x(Alignment::Center);

        // Right: Volume and Queue toggle
        let volume_control = widget::row::with_capacity(4)
            .push(
                widget::icon::from_name("audio-volume-high-symbolic")
                    .size(16)
                    .apply(Element::from),
            )
            .push(
                widget::slider(0.0..=1.0, self.volume, Message::SetVolume)
                    .step(0.1)
                    .width(Length::Fixed(100.0)),
            )
            .push(widget::horizontal_space().width(Length::Fixed(space_s as f32)))
            .push(
                widget::button::icon(widget::icon::from_name("view-list-symbolic"))
                    .on_press(Message::ToggleContextPage(ContextPage::Queue))
                    .class(if self.context_page == ContextPage::Queue && self.core.window.show_context {
                        cosmic::theme::Button::Suggested
                    } else {
                        cosmic::theme::Button::Standard
                    }),
            )
            .push(
                widget::button::icon(widget::icon::from_name("preferences-system-symbolic"))
                    .on_press(Message::ToggleContextPage(ContextPage::RockskySettings))
                    .class(if self.context_page == ContextPage::RockskySettings && self.core.window.show_context {
                        cosmic::theme::Button::Suggested
                    } else if self.rocksky_credentials.is_some() {
                        cosmic::theme::Button::Suggested
                    } else {
                        cosmic::theme::Button::Standard
                    }),
            )
            .spacing(space_s)
            .align_y(Alignment::Center);

        let player_bar = widget::container(
            widget::row::with_capacity(3)
                .push(
                    widget::container(track_info)
                        .width(Length::FillPortion(1))
                        .align_x(Horizontal::Left),
                )
                .push(
                    widget::container(center)
                        .width(Length::FillPortion(1))
                        .align_x(Horizontal::Center),
                )
                .push(
                    widget::container(volume_control)
                        .width(Length::FillPortion(1))
                        .align_x(Horizontal::Right),
                )
                .padding(space_m)
                .align_y(Alignment::Center),
        )
        .class(cosmic::theme::Container::Card)
        .width(Length::Fill)
        .height(Length::Fixed(100.0));

        widget::container(player_bar)
            .padding([0, 0, space_s / 2, 0])
            .width(Length::Fill)
            .into()
    }

    fn view_login(&self) -> Element<'_, Message> {
        let space_m = cosmic::theme::spacing().space_m;
        let space_l = cosmic::theme::spacing().space_l;

        let content = widget::column::with_capacity(9)
            .push(widget::text::title1("Welcome to SoundCloud for COSMIC"))
            .push(widget::vertical_space().height(Length::Fixed(space_l as f32)))
            .push(widget::text::body(
                "Sign in with two cookies from soundcloud.com:\n\
                 1. Open a private window (Ctrl+Shift+P in Firefox, Ctrl+Shift+N in Chrome) and log in at soundcloud.com.\n\
                 2. Open the developer tools and find soundcloud.com's cookies (Storage in Firefox, Application in Chrome).\n\
                 3. Copy oauth_token and oauth_refresh_token into the fields below.\n\
                 4. Close the private window without logging out. The app renews this sign-in from now on,\n\
                 and a browser renewing it too would sign the app out.",
            ))
            .push_maybe(self.login_error.as_deref().map(|error| {
                widget::column::with_capacity(2)
                    .push(widget::vertical_space().height(Length::Fixed(space_m as f32)))
                    .push(widget::text::body(error).class(cosmic::theme::Text::Accent))
            }))
            .push(widget::vertical_space().height(Length::Fixed(space_m as f32)))
            .push(
                widget::text_input("oauth_token", &self.login_token_input)
                    .on_input(Message::LoginTokenInput)
                    .on_submit(|_| Message::SubmitToken)
                    .password()
                    .width(Length::Fixed(400.0)),
            )
            .push(widget::vertical_space().height(Length::Fixed(space_m as f32)))
            .push(
                widget::text_input("oauth_refresh_token", &self.login_refresh_token_input)
                    .on_input(Message::LoginRefreshTokenInput)
                    .on_submit(|_| Message::SubmitToken)
                    .password()
                    .width(Length::Fixed(400.0)),
            )
            .push(widget::vertical_space().height(Length::Fixed(space_m as f32)))
            .push(widget::button::suggested("Login").on_press(Message::SubmitToken))
            .align_x(Alignment::Center);

        widget::container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center)
            .into()
    }

    fn view_loading<'a>(&'a self, message: &'a str) -> Element<'a, Message> {
        let content = widget::column::with_capacity(2)
            .push(widget::text::title3(message))
            .push(widget::text::body("Please wait..."))
            .align_x(Alignment::Center);

        widget::container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center)
            .into()
    }

    fn view_error<'a>(&'a self, error: &'a str) -> Element<'a, Message> {
        let space_m = cosmic::theme::spacing().space_m;

        let content = widget::column::with_capacity(4)
            .push(widget::text::title3("Couldn't Sign In"))
            .push(widget::text::body(error))
            .push(widget::vertical_space().height(Length::Fixed(space_m as f32)))
            .push(
                widget::row::with_capacity(2)
                    .spacing(space_m)
                    .push(widget::button::standard("Use Different Tokens").on_press(Message::Logout))
                    .push(widget::button::suggested("Try Again").on_press(Message::RetryLogin)),
            )
            .align_x(Alignment::Center);

        widget::container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center)
            .into()
    }

    fn view_expired(&self) -> Element<'_, Message> {
        let space_m = cosmic::theme::spacing().space_m;

        let content = widget::column::with_capacity(4)
            .push(widget::text::title3("Your SoundCloud sign-in has expired"))
            .push(widget::text::body("Sign in again with fresh cookies from soundcloud.com."))
            .push(widget::vertical_space().height(Length::Fixed(space_m as f32)))
            .push(widget::button::suggested("Sign In Again").on_press(Message::Logout))
            .align_x(Alignment::Center);

        widget::container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center)
            .into()
    }

    /// Check the sign-in by fetching the signed-in user
    fn load_user(client: SoundCloudClient) -> Task<cosmic::Action<Message>> {
        cosmic::task::future(async move {
            eprintln!("[login] Making API request to /me...");
            match client.get_me().await {
                Ok(user) => {
                    eprintln!("[login] API success: got user {}", user.username);
                    Message::UserLoaded(Ok(user))
                }
                Err(e) => {
                    eprintln!("[login] API error: {e}");
                    Message::UserLoaded(Err(e.to_string()))
                }
            }
        })
        .map(cosmic::Action::App)
    }

    /// View for artist page showing artist info with tabs for albums and tracks
    fn view_artist(&self) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;
        let space_m = cosmic::theme::spacing().space_m;
        let space_l = cosmic::theme::spacing().space_l;

        // Back button to library
        let back_button = widget::button::icon(icon::from_name("go-previous-symbolic"))
            .on_press(Message::NavigateToLibrary)
            .class(cosmic::theme::Button::Text);

        // Loading state
        let Some(user) = &self.artist_user else {
            return widget::column::with_capacity(2)
                .push(back_button)
                .push(self.view_loading("Loading artist..."))
                .spacing(space_m)
                .into();
        };

        // Header with artist info
        let avatar: Element<_> = if let Some(avatar_url) = &user.avatar_url {
            if let Some(handle) = self.artwork_cache.get(avatar_url) {
                widget::image(handle.clone())
                    .width(Length::Fixed(80.0))
                    .height(Length::Fixed(80.0))
                    .content_fit(cosmic::iced::ContentFit::Cover)
                    .into()
            } else {
                widget::icon::from_name("avatar-default-symbolic")
                    .size(80)
                    .apply(Element::from)
            }
        } else {
            widget::icon::from_name("avatar-default-symbolic")
                .size(80)
                .apply(Element::from)
        };

        let stats_text = format!(
            "{} tracks · {} followers",
            format_number(user.track_count), format_number(user.followers_count)
        );

        let header = widget::row::with_capacity(3)
            .push(back_button)
            .push(avatar)
            .push(
                widget::column::with_capacity(2)
                    .push(widget::text::title1(&user.username))
                    .push(widget::text::body(stats_text))
                    .spacing(space_s),
            )
            .spacing(space_m)
            .align_y(Alignment::Center);

        // Tab bar for artist page
        let tabs = widget::segmented_button::horizontal(&self.artist_tab_model)
            .on_activate(Message::SwitchArtistTab)
            .spacing(space_s)
            .width(Length::Fill)
            .button_alignment(Alignment::Center);

        // Tab content
        let tab_content = match self.artist_tab {
            ArtistTab::Albums => self.view_artist_albums(),
            ArtistTab::Tracks => self.view_artist_tracks(),
        };

        let content = widget::column::with_capacity(3)
            .push(header)
            .push(tabs)
            .push(tab_content)
            .spacing(space_l)
            .width(Length::Fill);

        // Add padding - right padding for scrollbar, bottom padding for player bar clearance
        let padded_content = widget::container(content)
            .padding([space_m as u16, space_m as u16, 120, space_m as u16]);

        widget::scrollable(padded_content)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    /// View for the Albums tab on the artist page - grid layout with type filter
    fn view_artist_albums(&self) -> Element<'_, Message> {
        let space_m = cosmic::theme::spacing().space_m;

        // Filter albums by selected type
        let filtered_albums: Vec<&Album> = self
            .artist_albums
            .iter()
            .filter(|album| album.track_count > 0)
            .filter(|album| match self.artist_album_filter.set_type_value() {
                Some(type_value) => album.set_type.as_deref() == Some(type_value),
                None => true,
            })
            .collect();

        // Summary heading: "12 albums 2012–2024"
        let heading_text = {
            let count = filtered_albums.len();
            let years: Vec<u32> = filtered_albums
                .iter()
                .filter_map(|a| extract_year(a.release_date.as_deref()))
                .collect();
            let min_year = years.iter().min();
            let max_year = years.iter().max();
            match (min_year, max_year) {
                (Some(min), Some(max)) if min == max => format!("{count} albums · {min}"),
                (Some(min), Some(max)) => format!("{count} albums · {min}–{max}"),
                _ => format!("{count} albums"),
            }
        };

        // Filter dropdown in the top-right
        let selected_index = AlbumTypeFilter::all()
            .iter()
            .position(|f| *f == self.artist_album_filter);

        let filter_dropdown = widget::dropdown(
            AlbumTypeFilter::all_labels(),
            selected_index,
            Message::SetAlbumTypeFilter,
        );

        let filter_row = widget::row::with_capacity(3)
            .push(widget::text::body(heading_text))
            .push(widget::horizontal_space())
            .push(filter_dropdown)
            .align_y(Alignment::Center);

        if filtered_albums.is_empty() {
            return widget::column::with_capacity(2)
                .push(filter_row)
                .push(widget::text::body("No albums found."))
                .spacing(space_m)
                .into();
        }

        // Grid of album cards - flex wrap for responsive layout
        let items: Vec<Element<_>> = filtered_albums
            .iter()
            .map(|album| self.view_album_grid_card(album, false))
            .collect();

        let grid = widget::flex_row(items)
            .column_spacing(space_m)
            .row_spacing(space_m);

        widget::column::with_capacity(2)
            .push(filter_row)
            .push(grid)
            .spacing(space_m)
            .into()
    }

    /// View for a single album card in the grid layout. `show_artist` puts the artist's
    /// name under the title, for albums that aren't on their artist's page.
    fn view_album_grid_card(&self, album: &Album, show_artist: bool) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;
        let album_id = album.id;

        let artwork: Element<_> = if let Some(artwork_url) = &album.artwork_url {
            if let Some(handle) = self.artwork_cache.get(artwork_url) {
                widget::image(handle.clone())
                    .width(Length::Fixed(120.0))
                    .height(Length::Fixed(120.0))
                    .content_fit(cosmic::iced::ContentFit::Cover)
                    .into()
            } else {
                widget::icon::from_name("folder-music-symbolic")
                    .size(120)
                    .apply(Element::from)
            }
        } else {
            widget::icon::from_name("folder-music-symbolic")
                .size(120)
                .apply(Element::from)
        };

        let title_text = album.title.clone();
        let title = widget::container(
            widget::text::body(title_text).width(Length::Fixed(120.0)),
        )
        .max_height(66.0)
        .clip(true);

        // Subtitle: "2024 · 12 tracks", or "Artist · 2024"
        let year = album.release_date.as_deref().map(|date| date.split('-').next().unwrap_or(date));
        let subtitle_text = match (show_artist, year) {
            (true, Some(year)) => format!("{} · {year}", album.user.username),
            (true, None) => album.user.username.clone(),
            (false, Some(year)) => format!("{year} · {} tracks", album.track_count),
            (false, None) => format!("{} tracks", album.track_count),
        };
        let subtitle = widget::text::caption(subtitle_text);

        let card_content = widget::column::with_capacity(3)
            .push(artwork)
            .push(title)
            .push(subtitle)
            .spacing(space_s)
            .width(Length::Fixed(120.0));

        widget::button::custom(card_content)
            .on_press(Message::PlayAlbum(album_id))
            .class(cosmic::theme::Button::Text)
            .padding(space_s)
            .into()
    }

    /// View for the Tracks tab on the artist page - same design as library track listing
    fn view_artist_tracks(&self) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;

        if self.artist_tracks.items.is_empty() && self.artist_tracks.loading {
            return self.view_loading("Loading tracks...");
        }

        if self.artist_tracks.items.is_empty() {
            return widget::text::body("No tracks found.").into();
        }

        // Clone the full track list for playlist context
        let playlist = self.artist_tracks.items.clone();
        let track_items: Vec<Element<_>> = self
            .artist_tracks
            .items
            .iter()
            .enumerate()
            .map(|(idx, track)| self.view_track_item_in_playlist(track, playlist.clone(), idx))
            .collect();

        let mut tracks = widget::column::with_children(track_items).spacing(space_s);

        // Load more button
        if self.artist_tracks.next_href.is_some() {
            tracks = tracks.push(widget::vertical_space().height(Length::Fixed(8.0)));
            tracks = tracks.push(
                widget::button::text(if self.artist_tracks.loading {
                    "Loading..."
                } else {
                    "Load More"
                })
                .on_press_maybe(if self.artist_tracks.loading {
                    None
                } else {
                    Some(Message::LoadMoreArtistTracks)
                }),
            );
        }

        tracks.into()
    }

    fn view_library(&self) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;
        let space_m = cosmic::theme::spacing().space_m;

        // Tab bar (full width, evenly distributed, centered labels)
        let tabs = widget::segmented_button::horizontal(&self.tab_model)
            .on_activate(Message::SwitchTab)
            .spacing(space_s)
            .width(Length::Fill)
            .button_alignment(Alignment::Center);

        // Tab content
        let tab_content = match self.current_tab {
            LibraryTab::Overview => self.view_overview(),
            LibraryTab::Feed => self.view_feed(),
            LibraryTab::Likes => self.view_likes(),
            LibraryTab::History => self.view_history(),
            LibraryTab::Following => self.view_following(),
            _ => self.view_coming_soon(),
        };

        widget::column::with_capacity(2)
            .push(tabs)
            .push(
                widget::container(tab_content)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .padding(space_m),
            )
            .spacing(space_s)
            .into()
    }

    fn view_overview(&self) -> Element<'_, Message> {
        let space_m = cosmic::theme::spacing().space_m;

        let mut content = widget::column::with_capacity(4);

        if let Some(user) = &self.current_user {
            let welcome_text = format!("Welcome, {}!", user.username);
            content = content
                .push(widget::text::title2(welcome_text))
                .push(widget::vertical_space().height(Length::Fixed(space_m as f32)));

            let stats = widget::row::with_capacity(4)
                .push(self.view_stat_owned("Tracks", user.track_count))
                .push(self.view_stat_owned("Playlists", user.playlist_count))
                .push(self.view_stat_owned("Followers", user.followers_count))
                .push(self.view_stat_owned("Following", user.followings_count))
                .spacing(space_m);

            content = content.push(stats);
        }

        content.into()
    }

    fn view_stat_owned(&self, label: &'static str, count: u32) -> Element<'_, Message> {
        widget::column::with_capacity(2)
            .push(widget::text::title3(format_number(count)))
            .push(widget::text::caption(label))
            .align_x(Alignment::Center)
            .into()
    }

    fn view_likes(&self) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;
        let space_m = cosmic::theme::spacing().space_m;

        if self.likes.loading && self.likes.items.is_empty() {
            return self.view_loading("Loading likes...");
        }

        if self.likes.items.is_empty() {
            return widget::text::body("No liked tracks yet.").into();
        }

        // Clone the full track list for playlist context
        let playlist = self.likes.items.clone();
        let tracks: Vec<Element<_>> = self
            .likes
            .items
            .iter()
            .enumerate()
            .map(|(idx, track)| self.view_track_item_in_playlist(track, playlist.clone(), idx))
            .collect();

        let mut content = widget::column::with_children(tracks).spacing(space_s);

        // Load more button
        if self.likes.next_href.is_some() {
            content = content.push(widget::vertical_space().height(Length::Fixed(8.0)));
            content = content.push(
                widget::button::text(if self.likes.loading {
                    "Loading..."
                } else {
                    "Load More"
                })
                .on_press_maybe(if self.likes.loading {
                    None
                } else {
                    Some(Message::LoadMoreLikes)
                }),
            );
        }

        // Add bottom padding for player bar clearance and right padding for scrollbar
        let padded_content = widget::container(content)
            .padding([0, space_m as u16, 120, 0]);

        widget::scrollable(padded_content)
            .on_scroll(Message::LikesScrolled)
            .into()
    }

    fn view_feed(&self) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;
        let space_m = cosmic::theme::spacing().space_m;

        if self.feed.loading && self.feed.items.is_empty() {
            return self.view_loading("Loading your feed...");
        }

        let refresh = widget::button::standard(fl!("feed-refresh"))
            .leading_icon(widget::icon::from_name("view-refresh-symbolic"))
            .on_press_maybe((!self.feed.loading).then_some(Message::LoadFeed));

        if self.feed.items.is_empty() {
            return widget::column::with_capacity(2)
                .push(widget::text::body(fl!("feed-empty")))
                .push(refresh)
                .spacing(space_s)
                .into();
        }

        // The whole feed is the queue when a track is played from it
        let playlist: Vec<Track> = self.feed.items.iter().map(|item| item.track.clone()).collect();
        let mut content = widget::column::with_capacity(self.feed.items.len() + 2)
            .push(refresh)
            .spacing(space_s);
        for (index, item) in self.feed.items.iter().enumerate() {
            let row = self.view_track_item_in_playlist(&item.track, playlist.clone(), index);
            content = content.push(match &item.reposted_by {
                Some(reposter) => widget::column::with_capacity(2)
                    .push(
                        widget::button::text(fl!("feed-reposted-by", name = reposter.username.clone()))
                            .leading_icon(widget::icon::from_name("media-playlist-repeat-symbolic"))
                            .on_press(Message::NavigateToArtist(
                                reposter.id,
                                reposter.username.clone(),
                                reposter.avatar_url.clone(),
                            ))
                            .class(cosmic::theme::Button::Link)
                            .padding(0),
                    )
                    .push(row)
                    .spacing(space_s / 2)
                    .into(),
                None => row,
            });
        }

        if self.feed.next_href.is_some() {
            content = content.push(
                widget::button::text(if self.feed.loading { "Loading..." } else { "Load More" })
                    .on_press_maybe((!self.feed.loading).then_some(Message::LoadMoreFeed)),
            );
        }

        widget::scrollable(widget::container(content).padding([0, space_m as u16, 120, 0])).into()
    }

    fn view_following(&self) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;
        let space_m = cosmic::theme::spacing().space_m;

        if self.following.loading && self.following.items.is_empty() {
            return self.view_loading("Loading who you follow...");
        }

        if self.following.items.is_empty() {
            return widget::text::body(fl!("following-empty")).into();
        }

        let mut content = widget::column::with_children(
            self.following.items.iter().map(|user| self.view_user_search_result(user)),
        )
        .spacing(space_s);

        if self.following.next_href.is_some() {
            content = content.push(
                widget::button::text(if self.following.loading { "Loading..." } else { "Load More" })
                    .on_press_maybe((!self.following.loading).then_some(Message::LoadMoreFollowing)),
            );
        }

        widget::scrollable(widget::container(content).padding([0, space_m as u16, 120, 0])).into()
    }

    fn view_history(&self) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;
        let space_m = cosmic::theme::spacing().space_m;

        if self.history.loading && self.history.items.is_empty() {
            return self.view_loading("Loading history...");
        }

        if self.history.items.is_empty() {
            return widget::text::body("No listening history yet.").into();
        }

        // Clone the full track list for playlist context
        let playlist = self.history.items.clone();
        let tracks: Vec<Element<_>> = self
            .history
            .items
            .iter()
            .enumerate()
            .map(|(idx, track)| self.view_track_item_in_playlist(track, playlist.clone(), idx))
            .collect();

        let content = widget::column::with_children(tracks).spacing(space_s);

        // Add bottom padding for player bar clearance and right padding for scrollbar
        let padded_content = widget::container(content)
            .padding([0, space_m as u16, 120, 0]);

        widget::scrollable(padded_content).into()
    }

    /// Render a track item. If playlist_context is Some, clicking plays in playlist context.
    fn view_track_item_in_playlist(
        &self,
        track: &Track,
        playlist: Vec<Track>,
        index: usize,
    ) -> Element<'_, Message> {
        self.view_track_item_inner(track, Some((playlist, index)))
    }

    fn view_track_item_inner(
        &self,
        track: &Track,
        playlist_context: Option<(Vec<Track>, usize)>,
    ) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;

        // Highlight currently playing track
        let is_playing = self.current_track().is_some_and(|t| t.id == track.id);

        // Get artwork element
        let artwork: Element<_> = if let Some(artwork_url) = &track.artwork_url {
            if let Some(handle) = self.artwork_cache.get(artwork_url) {
                widget::image(handle.clone())
                    .width(Length::Fixed(48.0))
                    .height(Length::Fixed(48.0))
                    .content_fit(cosmic::iced::ContentFit::Cover)
                    .into()
            } else {
                // Show placeholder while loading
                let icon_name = if is_playing && self.playback_status == PlaybackStatus::Playing {
                    "media-playback-start-symbolic"
                } else {
                    "audio-x-generic-symbolic"
                };
                widget::icon::from_name(icon_name)
                    .size(48)
                    .apply(Element::from)
            }
        } else {
            // No artwork URL - show icon
            let icon_name = if is_playing && self.playback_status == PlaybackStatus::Playing {
                "media-playback-start-symbolic"
            } else {
                "audio-x-generic-symbolic"
            };
            widget::icon::from_name(icon_name)
                .size(48)
                .apply(Element::from)
        };

        let title = track.title.clone();
        let duration_text = track.duration_formatted();
        let track_clone = track.clone();

        // Make artist name clickable
        let user_id = track.user.id;
        let username = track.user.username.clone();
        let avatar_url = track.user.avatar_url.clone();

        // Use contrasting text colors when track is playing (accent background)
        let (title_element, artist_element, duration_element): (Element<_>, Element<_>, Element<_>) =
            if is_playing {
                // Use on_accent color for text on accent background
                let on_accent_style = cosmic::style::Text::Custom(|theme| {
                    cosmic::iced_widget::text::Style {
                        color: Some(theme.cosmic().on_accent_color().into()),
                    }
                });

                let title_text = widget::text::body(title).class(on_accent_style);
                let artist_text =
                    widget::text::caption(username.clone()).class(on_accent_style);
                let duration_text_widget =
                    widget::text::caption(duration_text).class(on_accent_style);

                // Wrap artist in a button that looks like text
                let artist_btn = widget::button::custom(artist_text)
                    .on_press(Message::NavigateToArtist(user_id, username, avatar_url))
                    .class(cosmic::theme::Button::Text)
                    .padding(0);

                (title_text.into(), artist_btn.into(), duration_text_widget.into())
            } else {
                // Normal styling
                let title_text = widget::text::body(title);
                let artist_btn = widget::button::text(username.clone())
                    .on_press(Message::NavigateToArtist(user_id, username, avatar_url))
                    .class(cosmic::theme::Button::Link)
                    .padding(0);
                let duration_text_widget = widget::text::caption(duration_text);

                (title_text.into(), artist_btn.into(), duration_text_widget.into())
            };

        let info = widget::column::with_capacity(2)
            .push(title_element)
            .push(artist_element);

        let duration = duration_element;

        // Play button - if playlist context is provided, play in playlist mode
        let play_message = if let Some((playlist, idx)) = playlist_context {
            Message::PlayTrackInPlaylist(track_clone, playlist, idx)
        } else {
            Message::PlayTrack(track_clone)
        };

        let play_button = widget::button::custom(artwork)
            .on_press(play_message)
            .class(cosmic::theme::Button::Text)
            .padding(0);

        widget::container(
            widget::row::with_capacity(5)
                .push(play_button)
                .push(info)
                .push(widget::horizontal_space())
                .push(duration)
                .push(self.view_track_menu(track))
                .spacing(space_s)
                .align_y(Alignment::Center),
        )
        .class(cosmic::theme::Container::custom(move |theme| {
            let cosmic = theme.cosmic();
            cosmic::iced_widget::container::Style {
                background: if is_playing {
                    Some(cosmic::iced::Background::Color(
                        cosmic.accent_color().into(),
                    ))
                } else {
                    None
                },
                border: cosmic::iced::Border {
                    radius: cosmic.corner_radii.radius_s.into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        }))
        .padding(space_s)
        .width(Length::Fill)
        .into()
    }

    /// The "more" button on a track row, and its menu of queue actions
    fn view_track_menu(&self, track: &Track) -> Element<'_, Message> {
        let button = widget::button::icon(widget::icon::from_name("view-more-symbolic"))
            .on_press(Message::ToggleTrackMenu(track.id))
            .class(cosmic::theme::Button::Text);
        let mut menu = widget::popover(button).position(widget::popover::Position::Bottom);

        if self.track_menu == Some(track.id) {
            let item = |label: String, message: Message| {
                widget::button::text(label)
                    .on_press(message)
                    .class(cosmic::theme::Button::MenuItem)
                    .width(Length::Fill)
            };
            let items = widget::column::with_capacity(2)
                .push(item(fl!("play-next"), Message::PlayNext(vec![track.clone()])))
                .push(item(fl!("add-to-queue"), Message::AddToQueue(vec![track.clone()])))
                .width(Length::Fixed(180.0));
            menu = menu
                .popup(
                    widget::container(items)
                        .padding(cosmic::theme::spacing().space_xxs)
                        .class(cosmic::theme::Container::Dropdown),
                )
                .on_close(Message::CloseTrackMenu);
        }

        menu.into()
    }

    fn view_coming_soon(&self) -> Element<'_, Message> {
        let content = widget::column::with_capacity(2)
            .push(widget::text::title3("Coming Soon"))
            .push(widget::text::body("This feature is not yet implemented."))
            .align_x(Alignment::Center);

        widget::container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center)
            .into()
    }

    fn search_scope(&self) -> SearchScope {
        self.search_scope_model.active_data::<SearchScope>().copied().unwrap_or_default()
    }

    /// The track the player is on, playing or not
    fn current_track(&self) -> Option<&Track> {
        self.queue_index.and_then(|index| self.queue.get(index))
    }

    /// Load the current track's artwork for the player bar
    fn load_current_artwork(&self) -> Task<cosmic::Action<Message>> {
        self.load_artwork(self.current_track().and_then(|t| t.artwork_url.clone()).into_iter().collect())
    }

    fn set_shuffle(&mut self, on: bool) {
        self.config.shuffle = on;
        self.save_config();
        if let Some(player) = &self.player {
            player.set_shuffle(on);
        }
        self.send_mpris(mpris::Update::Shuffle(on));
    }

    fn set_repeat_mode(&mut self, mode: RepeatMode) {
        self.config.repeat_mode = mode;
        self.save_config();
        if let Some(player) = &self.player {
            player.set_repeat_mode(mode);
        }
        self.send_mpris(mpris::Update::Repeat(mode));
        self.update_mpris_can_go();
    }

    fn send_mpris(&self, update: mpris::Update) {
        if let Some(mpris) = &self.mpris {
            mpris.send(update);
        }
    }

    /// Tell the desktop's media controls about the current track
    fn update_mpris_track(&self) {
        self.send_mpris(mpris::Update::Track(self.current_track().cloned().map(Box::new)));
        self.update_mpris_can_go();
    }

    fn update_mpris_can_go(&self) {
        let Some(index) = self.queue_index else {
            self.send_mpris(mpris::Update::CanGo { next: false, previous: false });
            return;
        };
        // Previous wraps round to the end of the queue, so it always goes somewhere
        let next = index + 1 < self.queue.len() || self.config.repeat_mode != RepeatMode::None || self.config.autoplay;
        self.send_mpris(mpris::Update::CanGo { next, previous: true });
    }

    fn save_config(&self) {
        match cosmic_config::Config::new(<Self as cosmic::Application>::APP_ID, Config::VERSION) {
            Ok(context) => {
                if let Err(e) = self.config.write_entry(&context) {
                    eprintln!("[config] Couldn't save the settings: {e}");
                }
            }
            Err(e) => eprintln!("[config] Couldn't open the settings: {e}"),
        }
    }

    /// Load the artwork at these URLs that isn't cached or on its way
    fn load_artwork(&self, urls: Vec<String>) -> Task<cosmic::Action<Message>> {
        let urls: HashSet<String> = urls
            .into_iter()
            .filter(|url| !self.artwork_cache.contains_key(url) && !self.artwork_loading.contains(url))
            .collect();
        let tasks: Vec<Task<cosmic::Action<Message>>> = urls
            .into_iter()
            .map(|url| cosmic::task::message(cosmic::Action::App(Message::LoadArtwork(url))))
            .collect();
        cosmic::task::batch(tasks)
    }

    /// View for the search page
    fn view_search(&self) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;
        let space_m = cosmic::theme::spacing().space_m;

        // Search input
        let search_input = widget::text_input(fl!("search-placeholder"), &self.search_query)
            .on_input(Message::SearchQueryInput)
            .on_submit(|_| Message::SubmitSearch)
            .width(Length::Fill);

        let search_button = widget::button::suggested(fl!("search"))
            .on_press(Message::SubmitSearch);

        let search_bar = widget::row::with_capacity(2)
            .push(search_input)
            .push(search_button)
            .spacing(space_s)
            .align_y(Alignment::Center);

        let tabs = widget::segmented_button::horizontal(&self.search_scope_model)
            .on_activate(Message::SwitchSearchScope);

        let scope = self.search_scope();
        let (loading, empty, has_more) = match scope {
            SearchScope::Tracks => (
                self.search_tracks.loading,
                self.search_tracks.items.is_empty(),
                self.search_tracks.next_href.is_some(),
            ),
            SearchScope::Albums => (
                self.search_albums.loading,
                self.search_albums.items.is_empty(),
                self.search_albums.next_href.is_some(),
            ),
            SearchScope::Artists => (
                self.search_artists.loading,
                self.search_artists.items.is_empty(),
                self.search_artists.next_href.is_some(),
            ),
        };

        let results_content: Element<_> = if self.search_submitted.is_empty() {
            widget::text::body(fl!("search-prompt")).into()
        } else if empty && loading {
            self.view_loading("Loading...")
        } else if empty {
            widget::text::body(fl!("no-results")).into()
        } else {
            let items: Element<_> = match scope {
                SearchScope::Tracks => {
                    // Playing a result queues the rest of the results after it
                    let playlist = self.search_tracks.items.clone();
                    widget::column::with_children(
                        self.search_tracks
                            .items
                            .iter()
                            .enumerate()
                            .map(|(index, track)| self.view_track_item_in_playlist(track, playlist.clone(), index)),
                    )
                    .spacing(space_s)
                    .into()
                }
                SearchScope::Albums => widget::flex_row(
                    self.search_albums
                        .items
                        .iter()
                        .map(|album| self.view_album_grid_card(album, true))
                        .collect(),
                )
                .column_spacing(space_m)
                .row_spacing(space_m)
                .into(),
                SearchScope::Artists => widget::column::with_children(
                    self.search_artists.items.iter().map(|user| self.view_user_search_result(user)),
                )
                .spacing(space_s)
                .into(),
            };

            let mut results = widget::column::with_capacity(3).push(items).spacing(space_s);
            if has_more {
                results = results.push(widget::vertical_space().height(Length::Fixed(8.0)));
                results = results.push(
                    widget::button::text(if loading { "Loading..." } else { "Load More" })
                        .on_press_maybe((!loading).then_some(Message::LoadMoreSearchResults)),
                );
            }

            // Add bottom padding for player bar clearance
            let padded_results =
                widget::container(results).padding([0, space_m as u16, 120, 0]);

            widget::scrollable(padded_results)
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        };

        widget::column::with_capacity(3)
            .push(search_bar)
            .push(tabs)
            .push(results_content)
            .spacing(space_m)
            .padding(space_m)
            .into()
    }

    /// View for a user search result item
    fn view_user_search_result(&self, user: &User) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;

        let avatar: Element<_> = if let Some(avatar_url) = &user.avatar_url {
            if let Some(handle) = self.artwork_cache.get(avatar_url) {
                widget::image(handle.clone())
                    .width(Length::Fixed(48.0))
                    .height(Length::Fixed(48.0))
                    .content_fit(cosmic::iced::ContentFit::Cover)
                    .into()
            } else {
                widget::icon::from_name("avatar-default-symbolic")
                    .size(48)
                    .apply(Element::from)
            }
        } else {
            widget::icon::from_name("avatar-default-symbolic")
                .size(48)
                .apply(Element::from)
        };

        let stats_text = format!(
            "{} tracks · {} followers",
            format_number(user.track_count), format_number(user.followers_count)
        );

        // Clone user data to avoid lifetime issues
        let username_display = user.username.clone();
        let user_id = user.id;
        let username = user.username.clone();
        let avatar_url = user.avatar_url.clone();

        let info = widget::column::with_capacity(2)
            .push(widget::text::body(username_display))
            .push(widget::text::caption(stats_text));

        widget::button::custom(
            widget::row::with_capacity(2)
                .push(avatar)
                .push(info)
                .spacing(space_s)
                .align_y(Alignment::Center)
                .width(Length::Fill),
        )
        .on_press(Message::NavigateToArtist(user_id, username, avatar_url))
        .class(cosmic::theme::Button::Text)
        .padding(space_s)
        .width(Length::Fill)
        .into()
    }

    /// View for the recommendations page
    fn view_recommendations(&self) -> Element<'_, Message> {
        let space_m = cosmic::theme::spacing().space_m;

        let header = widget::text::title2(fl!("recommendations"));

        let content: Element<_> = if self.recommendations_loading && self.recommendations.is_empty()
        {
            self.view_loading("Loading...")
        } else if self.recommendations.is_empty() {
            widget::text::body("No recommendations available.").into()
        } else {
            // Grid of playlist cards - flex wrap for responsive layout
            let items: Vec<Element<_>> = self
                .recommendations
                .iter()
                .map(|playlist| self.view_playlist_card(playlist))
                .collect();

            let grid = widget::flex_row(items)
                .column_spacing(space_m)
                .row_spacing(space_m);

            // Add bottom padding for player bar clearance
            let padded_grid = widget::container(grid).padding([0, space_m as u16, 120, 0]);

            widget::scrollable(padded_grid)
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        };

        widget::column::with_capacity(2)
            .push(header)
            .push(content)
            .spacing(space_m)
            .padding(space_m)
            .into()
    }

    /// View for a playlist card
    fn view_playlist_card(&self, playlist: &Playlist) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;
        let playlist_id = playlist.id;

        let artwork: Element<_> = if let Some(artwork_url) = &playlist.artwork_url {
            if let Some(handle) = self.artwork_cache.get(artwork_url) {
                widget::image(handle.clone())
                    .width(Length::Fixed(120.0))
                    .height(Length::Fixed(120.0))
                    .content_fit(cosmic::iced::ContentFit::Cover)
                    .into()
            } else {
                widget::icon::from_name("folder-music-symbolic")
                    .size(120)
                    .apply(Element::from)
            }
        } else {
            widget::icon::from_name("folder-music-symbolic")
                .size(120)
                .apply(Element::from)
        };

        // Clone data to avoid lifetime issues - limit title to ~3 lines
        let title_text = playlist.title.clone();
        let track_count = playlist.track_count;

        let title = widget::container(widget::text::body(title_text).width(Length::Fixed(120.0)))
            .max_height(54.0)
            .clip(true);
        let subtitle = widget::text::caption(format!("{track_count} tracks"));

        let card_content = widget::column::with_capacity(3)
            .push(artwork)
            .push(title)
            .push(subtitle)
            .spacing(space_s)
            .width(Length::Fixed(120.0));

        widget::button::custom(card_content)
            .on_press(Message::PlayPlaylist(playlist_id))
            .class(cosmic::theme::Button::Text)
            .padding(space_s)
            .into()
    }

    /// View for the queue sidebar showing upcoming tracks
    fn view_queue(&self) -> Element<'_, Message> {
        let space_s = cosmic::theme::spacing().space_s;
        let space_m = cosmic::theme::spacing().space_m;

        let autoplay = widget::settings::item(
            fl!("autoplay"),
            widget::toggler(self.config.autoplay).on_toggle(|_| Message::ToggleAutoplay),
        );
        let autoplay_hint = widget::text::caption(fl!("autoplay-hint"));

        if self.queue.is_empty() {
            return widget::column::with_capacity(3)
                .push(widget::text::body(fl!("queue-empty")))
                .push(autoplay)
                .push(autoplay_hint)
                .spacing(space_s)
                .padding(space_m)
                .width(Length::Fill)
                .into();
        }

        // Build list of tracks, highlighting the current one
        let mut items = widget::column::with_capacity(self.queue.len()).spacing(space_s);

        for (idx, track) in self.queue.iter().enumerate() {
            let is_current = Some(idx) == self.queue_index;

            // Track number and title
            let track_num = widget::text::caption(format!("{}.", idx + 1)).width(Length::Fixed(24.0));

            let track_title = if is_current {
                widget::text::body(&track.title).class(cosmic::style::Text::Accent)
            } else {
                widget::text::body(&track.title)
            };

            let track_info = widget::column::with_capacity(2)
                .push(track_title)
                .push(widget::text::caption(&track.user.username));

            let row = widget::row::with_capacity(3)
                .push(track_num)
                .push(track_info.width(Length::Fill))
                .push(widget::text::caption(track.duration_formatted()))
                .spacing(space_s)
                .align_y(Alignment::Center)
                .padding([space_s / 2, 0]);

            let play = widget::button::custom(row)
                .on_press(Message::PlayQueueItem(idx))
                .class(if is_current {
                    cosmic::theme::Button::HeaderBar
                } else {
                    cosmic::theme::Button::Text
                })
                .width(Length::Fill);

            // The current track can't be removed: skip it instead
            let remove: Element<_> = if is_current {
                widget::horizontal_space().width(Length::Fixed(32.0)).into()
            } else {
                widget::tooltip(
                    widget::button::icon(widget::icon::from_name("list-remove-symbolic"))
                        .on_press(Message::RemoveFromQueue(idx))
                        .class(cosmic::theme::Button::Text),
                    widget::text::caption(fl!("remove-from-queue")),
                    widget::tooltip::Position::Left,
                )
                .into()
            };

            items = items.push(
                widget::row::with_capacity(2)
                    .push(play)
                    .push(remove)
                    .align_y(Alignment::Center),
            );
        }

        let content = widget::column::with_capacity(3)
            .push(items)
            .push(autoplay)
            .push(autoplay_hint)
            .spacing(space_m);

        widget::scrollable(widget::container(content).padding([0, space_m]).width(Length::Fill))
            .height(Length::Fill)
            .into()
    }

    /// View for the Rocksky scrobbling settings drawer
    fn view_rocksky_settings(&self) -> Element<'_, Message> {
        let space_m = cosmic::theme::spacing().space_m;
        let space_s = cosmic::theme::spacing().space_s;
        let gap = || widget::vertical_space().height(Length::Fixed(space_s as f32));

        let status = match &self.rocksky_credentials {
            Some(_) if !self.config.rocksky_handle.is_empty() => {
                fl!("rocksky-configured-as", handle = self.config.rocksky_handle.clone())
            }
            Some(_) => fl!("rocksky-configured"),
            None => fl!("rocksky-not-configured"),
        };

        let sign_in: Element<_> = if self.rocksky_sign_in.is_some() {
            widget::button::standard(fl!("rocksky-cancel"))
                .on_press(Message::CancelRockskySignIn)
                .into()
        } else {
            widget::button::standard(fl!("rocksky-sign-in"))
                .on_press_maybe(
                    (!self.rocksky_handle_input.trim().is_empty()).then_some(Message::RockskySignIn),
                )
                .into()
        };

        let mut col = widget::column::with_capacity(20)
            .spacing(space_s)
            .padding([space_m, space_m])
            .push(widget::text::body(status))
            .push(gap())
            .push(
                widget::row::with_capacity(2)
                    .spacing(space_s / 2)
                    .align_y(Alignment::Center)
                    .push(widget::text::caption(fl!("rocksky-intro")))
                    .push(
                        widget::button::link("rocksky.app/apikeys")
                            .on_press(Message::LaunchUrl("https://rocksky.app/apikeys".into())),
                    ),
            )
            .push(widget::text::heading(fl!("rocksky-api-key")))
            .push(
                widget::text_input("", &self.rocksky_api_key_input)
                    .on_input(Message::RockskyApiKeyInput)
                    .password()
                    .width(Length::Fill),
            )
            .push(widget::text::heading(fl!("rocksky-shared-secret")))
            .push(
                widget::text_input("", &self.rocksky_shared_secret_input)
                    .on_input(Message::RockskySharedSecretInput)
                    .password()
                    .width(Length::Fill),
            )
            .push(gap())
            .push(widget::text::heading(fl!("rocksky-handle")))
            .push(widget::text::caption(fl!("rocksky-handle-hint")))
            .push({
                // Without on_input the field is read-only, as it is while signing in
                let input = widget::text_input("name.bsky.social", &self.rocksky_handle_input).width(Length::Fill);
                if self.rocksky_sign_in.is_none() {
                    input.on_input(Message::RockskyHandleInput).on_submit(|_| Message::RockskySignIn)
                } else {
                    input
                }
            })
            .push(sign_in)
            .push(gap())
            .push(widget::text::heading(fl!("rocksky-session-key")))
            .push(widget::text::caption(fl!("rocksky-session-key-hint")))
            .push(
                widget::text_input("", &self.rocksky_session_key_input)
                    .on_input(Message::RockskySessionKeyInput)
                    .password()
                    .width(Length::Fill),
            )
            .push(gap())
            .push(
                widget::button::suggested(fl!("rocksky-save"))
                    .on_press_maybe(self.rocksky_sign_in.is_none().then_some(Message::SaveRockskyCredentials)),
            );

        if let Some(msg) = &self.rocksky_save_message {
            col = col.push(widget::text::caption(msg.as_str()));
        }

        if self.rocksky_credentials.is_some() {
            col = col.push(
                widget::button::destructive(fl!("rocksky-clear"))
                    .on_press(Message::ClearRockskyCredentials),
            );
        }

        col.into()
    }

    /// Check the Rocksky fields and save them to the keyring.
    fn save_rocksky_credentials(&mut self) {
        let credentials = RockskyCredentials {
            api_key: self.rocksky_api_key_input.trim().to_string(),
            shared_secret: self.rocksky_shared_secret_input.trim().to_string(),
            session_key: self.rocksky_session_key_input.trim().to_string(),
        };
        let problem = if credentials.api_key.is_empty() || credentials.shared_secret.is_empty() {
            Some(fl!("rocksky-keys-required"))
        } else if credentials.session_key.is_empty() {
            Some(fl!("rocksky-session-required"))
        } else if rocksky::session_key_did(&credentials.session_key).is_none() {
            Some(fl!("rocksky-invalid-session-key"))
        } else {
            None
        };
        if let Some(problem) = problem {
            self.rocksky_save_message = Some(problem);
            return;
        }

        match keyring::store_rocksky_credentials(&credentials) {
            Ok(()) => {
                self.config.rocksky_handle = self.rocksky_handle_input.trim().trim_start_matches('@').to_string();
                self.save_config();
                if let Some(player) = &self.player {
                    player.set_scrobbler(Some(credentials.clone()));
                }
                self.rocksky_credentials = Some(credentials);
                self.rocksky_save_message = Some(fl!("rocksky-save-success"));
            }
            Err(e) => {
                self.rocksky_save_message = Some(fl!("rocksky-save-failed", error = e.to_string()));
            }
        }
    }
}

fn search_tracks(client: SoundCloudClient, query: String, next: Option<String>) -> Task<cosmic::Action<Message>> {
    cosmic::task::future(async move {
        let result = client.search_tracks(&query, next.as_deref()).await.map_err(|e| e.to_string());
        Message::SearchTracksLoaded(query, result)
    })
    .map(cosmic::Action::App)
}

fn search_albums(client: SoundCloudClient, query: String, next: Option<String>) -> Task<cosmic::Action<Message>> {
    cosmic::task::future(async move {
        let result = client.search_albums(&query, next.as_deref()).await.map_err(|e| e.to_string());
        Message::SearchAlbumsLoaded(query, result)
    })
    .map(cosmic::Action::App)
}

fn search_artists(client: SoundCloudClient, query: String, next: Option<String>) -> Task<cosmic::Action<Message>> {
    cosmic::task::future(async move {
        let result = client.search_users(&query, next.as_deref()).await.map_err(|e| e.to_string());
        Message::SearchArtistsLoaded(query, result)
    })
    .map(cosmic::Action::App)
}

/// The Rocksky credentials in the keyring. Older versions kept them in the config file, so
/// move any found there into the keyring, and clear them from the config.
fn load_rocksky_credentials(config: &mut Config) -> Option<RockskyCredentials> {
    match keyring::get_rocksky_credentials() {
        Ok(Some(credentials)) => return Some(credentials),
        Ok(None) => {}
        Err(e) => {
            eprintln!("[rocksky] Couldn't read the credentials from the keyring: {e}");
            return None;
        }
    }

    let field = |value: &Option<String>| value.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(String::from);
    let legacy = RockskyCredentials {
        api_key: field(&config.rocksky_api_key)?,
        shared_secret: field(&config.rocksky_shared_secret)?,
        session_key: field(&config.rocksky_session_key)?,
    };
    match keyring::store_rocksky_credentials(&legacy) {
        Ok(()) => {
            config.rocksky_api_key = None;
            config.rocksky_shared_secret = None;
            config.rocksky_session_key = None;
            if let Ok(ctx) = cosmic_config::Config::new(<AppModel as cosmic::Application>::APP_ID, Config::VERSION) {
                let _ = config.write_entry(&ctx);
            }
            eprintln!("[rocksky] Moved the credentials from the config file to the keyring");
        }
        Err(e) => eprintln!("[rocksky] Couldn't move the credentials to the keyring: {e}"),
    }
    Some(legacy)
}

/// The context page to display in the context drawer.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum ContextPage {
    #[default]
    About,
    /// Shows upcoming tracks in the current playlist
    Queue,
    /// Rocksky scrobbling settings
    RockskySettings,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MenuAction {
    About,
}

impl menu::action::MenuAction for MenuAction {
    type Message = Message;

    fn message(&self) -> Self::Message {
        match self {
            MenuAction::About => Message::ToggleContextPage(ContextPage::About),
        }
    }
}
