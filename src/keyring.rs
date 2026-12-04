// SPDX-License-Identifier: MPL-2.0

//! Secure credential storage using the system keyring.
//!
//! This module stores sensitive credentials (like OAuth tokens) in the
//! system's secure credential store (GNOME Keyring, KDE Wallet, etc.)
//! instead of in plain config files. This ensures tokens survive config
//! version changes and are encrypted at rest.

use keyring::Entry;
use soundcloud_core::api::{SessionListener, SessionTokens, SoundCloudClient};
use soundcloud_core::playback::RockskyCredentials;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

const SERVICE_NAME: &str = "com.github.orta.cosmic-soundcloud";
const TOKEN_KEY: &str = "oauth_token";
const REFRESH_TOKEN_KEY: &str = "oauth_refresh_token";

/// Store the OAuth token in the system keyring
pub fn store_token(token: &str) -> Result<(), keyring::Error> {
    eprintln!("[keyring] store_token: creating entry for service={SERVICE_NAME}, key={TOKEN_KEY}");
    let entry = match Entry::new(SERVICE_NAME, TOKEN_KEY) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("[keyring] store_token: Entry::new failed: {e}");
            return Err(e);
        }
    };
    eprintln!("[keyring] store_token: setting password (len={})", token.len());
    match entry.set_password(token) {
        Ok(()) => {
            eprintln!("[keyring] store_token: success");
            Ok(())
        }
        Err(e) => {
            eprintln!("[keyring] store_token: set_password failed: {e}");
            Err(e)
        }
    }
}

/// Retrieve the OAuth token from the system keyring
pub fn get_token() -> Result<Option<String>, keyring::Error> {
    eprintln!("[keyring] get_token: creating entry...");
    let entry = match Entry::new(SERVICE_NAME, TOKEN_KEY) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("[keyring] get_token: Entry::new failed: {e}");
            return Err(e);
        }
    };
    eprintln!("[keyring] get_token: getting password...");
    match entry.get_password() {
        Ok(token) => {
            eprintln!("[keyring] get_token: got token (len={})", token.len());
            Ok(Some(token))
        }
        Err(keyring::Error::NoEntry) => {
            eprintln!("[keyring] get_token: NoEntry");
            Ok(None)
        }
        Err(e) => {
            eprintln!("[keyring] get_token: error: {e}");
            Err(e)
        }
    }
}

/// Delete the OAuth token and its refresh token from the system keyring
pub fn delete_token() -> Result<(), keyring::Error> {
    for key in [TOKEN_KEY, REFRESH_TOKEN_KEY] {
        match Entry::new(SERVICE_NAME, key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => {} // Already deleted
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Retrieve the refresh token, which renews the OAuth token, from the system keyring
pub fn get_refresh_token() -> Result<Option<String>, keyring::Error> {
    match Entry::new(SERVICE_NAME, REFRESH_TOKEN_KEY)?.get_password() {
        Ok(token) => Ok(Some(token)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Store both tokens of a sign-in in the system keyring
fn store_session(tokens: &SessionTokens) -> Result<(), keyring::Error> {
    store_token(&tokens.access_token)?;
    let entry = Entry::new(SERVICE_NAME, REFRESH_TOKEN_KEY)?;
    match &tokens.refresh_token {
        Some(refresh_token) => entry.set_password(refresh_token),
        None => match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e),
        },
    }
}

/// Keeps a client's tokens in the keyring as it renews them, until signing out, and
/// notes when they stop being accepted.
///
/// soundcloud.com's access token expires a day after it's issued, and the client renews it
/// with the refresh token. Each renewal spends the refresh token, so the new one has to be
/// saved for the next launch.
#[derive(Clone)]
pub struct SessionStore {
    /// False once signed out. Held while saving, so older tokens never replace newer ones.
    active: Arc<Mutex<bool>>,
    rejected: Arc<AtomicBool>,
}

impl SessionListener for SessionStore {
    fn renewed(&self, tokens: &SessionTokens) {
        self.save(|| tokens.clone());
    }

    fn rejected(&self) {
        self.rejected.store(true, Ordering::Release);
    }
}

impl SessionStore {
    pub fn new() -> Self {
        Self { active: Arc::new(Mutex::new(true)), rejected: Arc::new(AtomicBool::new(false)) }
    }

    /// A client signed in with `token`, which saves its tokens here whenever it renews them
    pub fn client(&self, token: &str, refresh_token: Option<&str>) -> SoundCloudClient {
        SoundCloudClient::with_refresh_token(token, refresh_token, self.clone())
    }

    /// Whether the client's sign-in has stopped being accepted. It's set during the
    /// request that found out, before that request's result reaches the app.
    pub fn is_rejected(&self) -> bool {
        self.rejected.load(Ordering::Acquire)
    }

    /// Save the tokens `tokens` returns. It's called under the lock, so a renewal on another
    /// thread is either already in them or saved after them.
    pub fn save(&self, tokens: impl FnOnce() -> SessionTokens) {
        let active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        if *active
            && let Err(e) = store_session(&tokens())
        {
            eprintln!("[keyring] Couldn't save the tokens: {e}");
        }
    }

    /// Stop saving, after signing out, in case a request still in flight renews the tokens
    pub fn invalidate(&self) {
        *self.active.lock().unwrap_or_else(PoisonError::into_inner) = false;
    }
}

// === Rocksky credentials ===

const ROCKSKY_API_KEY: &str = "rocksky_api_key";
const ROCKSKY_SHARED_SECRET: &str = "rocksky_shared_secret";
const ROCKSKY_SESSION_KEY: &str = "rocksky_session_key";

/// Store Rocksky credentials in the system keyring
pub fn store_rocksky_credentials(
    api_key: &str,
    shared_secret: &str,
    session_key: &str,
) -> Result<(), keyring::Error> {
    Entry::new(SERVICE_NAME, ROCKSKY_API_KEY)?.set_password(api_key)?;
    Entry::new(SERVICE_NAME, ROCKSKY_SHARED_SECRET)?.set_password(shared_secret)?;
    Entry::new(SERVICE_NAME, ROCKSKY_SESSION_KEY)?.set_password(session_key)?;
    Ok(())
}

/// Retrieve Rocksky credentials from the system keyring.
/// Returns None if any credential is missing.
pub fn get_rocksky_credentials() -> Result<Option<(String, String, String)>, keyring::Error> {
    let api_key = match Entry::new(SERVICE_NAME, ROCKSKY_API_KEY)?.get_password() {
        Ok(v) => v,
        Err(keyring::Error::NoEntry) => return Ok(None),
        Err(e) => return Err(e),
    };
    let shared_secret = match Entry::new(SERVICE_NAME, ROCKSKY_SHARED_SECRET)?.get_password() {
        Ok(v) => v,
        Err(keyring::Error::NoEntry) => return Ok(None),
        Err(e) => return Err(e),
    };
    let session_key = match Entry::new(SERVICE_NAME, ROCKSKY_SESSION_KEY)?.get_password() {
        Ok(v) => v,
        Err(keyring::Error::NoEntry) => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(Some((api_key, shared_secret, session_key)))
}

/// Delete Rocksky credentials from the system keyring
pub fn delete_rocksky_credentials() -> Result<(), keyring::Error> {
    for key in [ROCKSKY_API_KEY, ROCKSKY_SHARED_SECRET, ROCKSKY_SESSION_KEY] {
        let entry = Entry::new(SERVICE_NAME, key)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
