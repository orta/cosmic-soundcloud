// SPDX-License-Identifier: MPL-2.0

use cosmic::cosmic_config::{self, CosmicConfigEntry, cosmic_config_derive::CosmicConfigEntry};
use serde::{Deserialize, Serialize};

/// Repeat mode for audio playback, shared with the core (same variants, so stored configs
/// keep loading).
pub use soundcloud_core::playback::RepeatMode;

/// A recently viewed artist for quick navigation
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecentArtist {
    pub id: u64,
    pub username: String,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, CosmicConfigEntry, PartialEq)]
#[version = 2]
pub struct Config {
    /// OAuth token for SoundCloud API authentication
    /// DEPRECATED: Token is now stored in system keyring for security.
    /// This field is kept for migration from older versions.
    pub oauth_token: Option<String>,
    /// Volume level (0.0 - 1.0)
    pub volume: f32,
    /// Shuffle mode enabled
    pub shuffle: bool,
    /// Repeat mode
    pub repeat_mode: RepeatMode,
    /// When the queue runs out, keep playing tracks SoundCloud suggests
    pub autoplay: bool,
    /// Recently viewed artists (max 10)
    pub recent_artists: Vec<RecentArtist>,
    /// DEPRECATED: Rocksky credentials are now stored in the system keyring. These three
    /// fields are kept so older configs can be moved there, then cleared.
    pub rocksky_api_key: Option<String>,
    pub rocksky_shared_secret: Option<String>,
    pub rocksky_session_key: Option<String>,
    /// The Bluesky handle last used to sign in to Rocksky
    pub rocksky_handle: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            oauth_token: None,
            volume: 0.8,
            shuffle: false,
            repeat_mode: RepeatMode::None,
            autoplay: true,
            recent_artists: Vec::new(),
            rocksky_api_key: None,
            rocksky_shared_secret: None,
            rocksky_session_key: None,
            rocksky_handle: String::new(),
        }
    }
}

