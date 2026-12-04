// SPDX-License-Identifier: MPL-2.0

//! The tokens of a soundcloud.com sign-in, renewed before they expire.
//!
//! Since October 2026 the `oauth_token` cookie that soundcloud.com signs in with is a JWT
//! that expires a day after it's issued. The web player renews it by posting its
//! `oauth_refresh_token` cookie to [`TOKEN_URL`], and [`Session`] does the same. A refresh
//! token works once. Each renewal returns the next one, so after one holder renews, the
//! cookie stops working everywhere else, including in the browser it came from.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::{Client, StatusCode};
use serde::Deserialize;

use super::client::ApiError;

/// Where soundcloud.com renews its access token
pub const TOKEN_URL: &str = "https://secure.soundcloud.com/oauth/token";

/// Renew the access token this long before it expires
const RENEW_BEFORE_EXPIRY: Duration = Duration::from_secs(5 * 60);
/// After a renewal fails while the access token still works (offline, a server error),
/// wait this long before trying again
const RETRY_DELAY: Duration = Duration::from_secs(60);

/// An access token, and the refresh token that renews it
#[derive(Clone)]
pub struct SessionTokens {
    /// soundcloud.com's `oauth_token` cookie, or the Authorization header it's sent as
    pub access_token: String,
    /// soundcloud.com's `oauth_refresh_token` cookie
    pub refresh_token: Option<String>,
}

impl SessionTokens {
    /// Tidies tokens copied from a browser: surrounding whitespace, the "OAuth " of an
    /// Authorization header, and an empty refresh token.
    #[must_use]
    pub fn new(access_token: &str, refresh_token: Option<&str>) -> Self {
        Self {
            access_token: clean(access_token),
            refresh_token: refresh_token.map(clean).filter(|token| !token.is_empty()),
        }
    }
}

fn clean(token: &str) -> String {
    let token = token.trim();
    token.strip_prefix("OAuth ").unwrap_or(token).trim().to_string()
}

/// The claims of a JWT access token that matter here. Older, opaque tokens have none.
#[derive(Default, Deserialize)]
struct Claims {
    /// Expiry, in seconds since the Unix epoch
    exp: Option<u64>,
    /// The client the token was issued to, which is the one that can renew it
    client_id: Option<String>,
}

/// Reads a JWT's claims without verifying it, which is the server's job.
fn claims(token: &str) -> Claims {
    let mut parts = token.split('.');
    let (Some(_header), Some(payload), Some(_signature), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Claims::default();
    };
    URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()
        .and_then(|json| serde_json::from_slice(&json).ok())
        .unwrap_or_default()
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs())
}

/// The reply from [`TOKEN_URL`]
#[derive(Deserialize)]
struct Renewed {
    access_token: String,
    refresh_token: Option<String>,
}

struct State {
    tokens: SessionTokens,
    /// When the access token expires, if it says
    expires_at: Option<u64>,
    client_id: Option<String>,
}

impl State {
    fn new(tokens: SessionTokens) -> Self {
        let Claims { exp, client_id } = claims(&tokens.access_token);
        Self { tokens, expires_at: exp, client_id }
    }

    fn expires_within(&self, margin: Duration) -> bool {
        self.expires_at.is_some_and(|expiry| expiry <= now().saturating_add(margin.as_secs()))
    }

    /// Opaque tokens don't say when they expire, so they're never renewed.
    fn renewable_within(&self, margin: Duration) -> bool {
        self.tokens.refresh_token.is_some() && self.expires_within(margin)
    }
}

/// Hears what happens to a client's sign-in. Called on the thread of the request that
/// caused it, so return quickly.
pub trait SessionListener: Send + Sync {
    /// The tokens were renewed. Save them: the old refresh token no longer works.
    fn renewed(&self, tokens: &SessionTokens);
    /// The sign-in is no longer accepted, so only signing in again will help.
    /// Called once.
    fn rejected(&self) {}
}

/// A client's tokens. Every request asks it for the Authorization header, and it renews the
/// access token first when it's about to expire.
pub(crate) struct Session {
    state: Mutex<State>,
    /// Held while renewing, so requests that find the token expiring renew it only once.
    /// Holds when to try again after a failed renewal.
    retry_at: tokio::sync::Mutex<Option<Instant>>,
    listener: Option<Box<dyn SessionListener>>,
    rejected: AtomicBool,
    token_url: String,
}

impl Session {
    pub(crate) fn new(tokens: SessionTokens, listener: Option<Box<dyn SessionListener>>) -> Self {
        Self {
            state: Mutex::new(State::new(tokens)),
            retry_at: tokio::sync::Mutex::new(None),
            listener,
            rejected: AtomicBool::new(false),
            token_url: TOKEN_URL.to_string(),
        }
    }

    /// The server turned the sign-in down. Tells the listener, the first time.
    pub(crate) fn reject(&self) {
        if !self.rejected.swap(true, Ordering::AcqRel) {
            eprintln!("[auth] SoundCloud no longer accepts the sign-in");
            if let Some(listener) = &self.listener {
                listener.rejected();
            }
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn tokens(&self) -> SessionTokens {
        self.state().tokens.clone()
    }

    /// The Authorization header for a request, after renewing the access token if it's
    /// about to expire.
    pub(crate) async fn authorization(&self, http: &Client, default_client_id: &str) -> Result<String, ApiError> {
        if self.state().renewable_within(RENEW_BEFORE_EXPIRY) {
            let mut retry_at = self.retry_at.lock().await;
            // Once the token has expired, renewing is the only way a request can work, so
            // the wait after a failure only applies while it still works.
            let expired = self.state().expires_within(Duration::ZERO);
            let due = expired || retry_at.is_none_or(|at| Instant::now() >= at);
            // Check again: another request may have renewed it while this one waited
            if due && self.state().renewable_within(RENEW_BEFORE_EXPIRY) {
                match self.renew(http, default_client_id).await {
                    Ok(()) => *retry_at = None,
                    Err(error) => {
                        if let ApiError::Unauthorized = error {
                            // Spent or revoked: only signing in again helps
                            eprintln!("[auth] SoundCloud didn't accept the refresh token");
                            self.state().tokens.refresh_token = None;
                        } else {
                            eprintln!("[auth] Couldn't renew the access token: {error}");
                            *retry_at = Some(Instant::now() + RETRY_DELAY);
                        }
                        // Otherwise it has a few minutes left
                        if expired {
                            if let ApiError::Unauthorized = error {
                                self.reject();
                            }
                            return Err(error);
                        }
                    }
                }
            }
        }
        Ok(format!("OAuth {}", self.state().tokens.access_token))
    }

    async fn renew(&self, http: &Client, default_client_id: &str) -> Result<(), ApiError> {
        let (refresh_token, client_id) = {
            let state = self.state();
            (state.tokens.refresh_token.clone(), state.client_id.clone())
        };
        let refresh_token = refresh_token.ok_or(ApiError::Unauthorized)?;

        let response = http
            .post(&self.token_url)
            .form(&[
                // Only the client the token was issued to can renew it: the app's own
                // client_id gets `invalid_client` (checked against the real endpoint, December 2026)
                ("client_id", client_id.as_deref().unwrap_or(default_client_id)),
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh_token),
            ])
            .send()
            .await?;
        if matches!(response.status(), StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            return Err(ApiError::Unauthorized);
        }
        let renewed: Renewed = response.error_for_status()?.json().await?;

        let tokens = SessionTokens {
            access_token: renewed.access_token,
            refresh_token: renewed.refresh_token.or(Some(refresh_token)),
        };
        *self.state() = State::new(tokens.clone());
        eprintln!("[auth] Renewed the access token");
        if let Some(listener) = &self.listener {
            listener.renewed(&tokens);
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::api::test_server::serve;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    const CLIENT_ID: &str = "default-client";

    /// A JWT access token that expires `expires_in` seconds from now
    pub(crate) fn jwt(expires_in: i64) -> String {
        let expiry = now().saturating_add_signed(expires_in);
        let payload = format!(r#"{{"exp":{expiry},"client_id":"web-client","sub":"soundcloud:users:1"}}"#);
        format!("{}.{}.signature", URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#), URL_SAFE_NO_PAD.encode(payload))
    }

    fn renewed(access_token: &str, refresh_token: &str) -> String {
        format!(r#"{{"access_token":"{access_token}","refresh_token":"{refresh_token}","expires_in":86400}}"#)
    }

    /// Records what a session tells its listener
    #[derive(Default)]
    pub(crate) struct Recorder {
        renewed: Mutex<Vec<SessionTokens>>,
        rejections: AtomicUsize,
    }

    impl Recorder {
        pub(crate) fn renewals(&self) -> Vec<SessionTokens> {
            self.renewed.lock().unwrap().clone()
        }

        pub(crate) fn rejections(&self) -> usize {
            self.rejections.load(Ordering::Relaxed)
        }
    }

    impl SessionListener for Arc<Recorder> {
        fn renewed(&self, tokens: &SessionTokens) {
            self.renewed.lock().unwrap().push(tokens.clone());
        }

        fn rejected(&self) {
            self.rejections.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A session renewing at `token_url`, and what it tells its listener
    fn renewing(tokens: SessionTokens, token_url: &str) -> (Session, Arc<Recorder>) {
        let recorder = Arc::new(Recorder::default());
        let mut session = Session::new(tokens, Some(Box::new(recorder.clone())));
        session.token_url = token_url.to_string();
        (session, recorder)
    }

    #[test]
    fn reads_claims_from_a_jwt() {
        let token = jwt(3600);
        let claims = claims(&token);
        assert_eq!(claims.client_id.as_deref(), Some("web-client"));
        assert!(claims.exp.is_some_and(|exp| exp > now()));

        let opaque = super::claims("2-310174-123456-AbCdEfGh");
        assert!(opaque.exp.is_none() && opaque.client_id.is_none());
    }

    #[test]
    fn tidies_pasted_tokens() {
        let tokens = SessionTokens::new(" OAuth abc.def.ghi\n", Some("  "));
        assert_eq!(tokens.access_token, "abc.def.ghi");
        assert!(tokens.refresh_token.is_none());
        assert_eq!(SessionTokens::new("abc", Some(" r1 ")).refresh_token.as_deref(), Some("r1"));
    }

    #[tokio::test]
    async fn renews_an_expiring_token_and_keeps_the_new_refresh_token() {
        let new_token = jwt(86400);
        let (base_url, bodies) = serve(vec![(200, renewed(&new_token, "r2"))]).await;
        let (session, recorder) = renewing(SessionTokens::new(&jwt(60), Some("r1")), &base_url);
        let http = Client::new();

        let header = session.authorization(&http, CLIENT_ID).await.unwrap();
        assert_eq!(header, format!("OAuth {new_token}"));
        assert_eq!(
            bodies.lock().unwrap().as_slice(),
            ["client_id=web-client&grant_type=refresh_token&refresh_token=r1"]
        );
        let renewals = recorder.renewals();
        assert_eq!(renewals.len(), 1);
        assert_eq!(renewals[0].access_token, new_token);
        assert_eq!(renewals[0].refresh_token.as_deref(), Some("r2"));
        assert_eq!(session.tokens().refresh_token.as_deref(), Some("r2"));

        // The new token is good for a day, so this doesn't renew (the server has stopped)
        assert_eq!(session.authorization(&http, CLIENT_ID).await.unwrap(), header);
        assert_eq!(recorder.rejections(), 0);
    }

    #[tokio::test]
    async fn concurrent_requests_renew_once() {
        let new_token = jwt(86400);
        let (base_url, bodies) = serve(vec![(200, renewed(&new_token, "r2"))]).await;
        let (session, recorder) = renewing(SessionTokens::new(&jwt(-60), Some("r1")), &base_url);
        let http = Client::new();

        let (a, b, c) = tokio::join!(
            session.authorization(&http, CLIENT_ID),
            session.authorization(&http, CLIENT_ID),
            session.authorization(&http, CLIENT_ID),
        );
        for header in [a, b, c] {
            assert_eq!(header.unwrap(), format!("OAuth {new_token}"));
        }
        assert_eq!(bodies.lock().unwrap().len(), 1);
        assert_eq!(recorder.renewals().len(), 1);
    }

    #[tokio::test]
    async fn leaves_fresh_and_opaque_tokens_alone() {
        // Nothing listens here, so any renewal would fail
        let url = "http://127.0.0.1:9/oauth/token";
        let http = Client::new();

        let fresh = jwt(3600);
        let (session, _) = renewing(SessionTokens::new(&fresh, Some("r1")), url);
        assert_eq!(session.authorization(&http, CLIENT_ID).await.unwrap(), format!("OAuth {fresh}"));

        let (session, _) = renewing(SessionTokens::new("2-310174-123456-AbCdEfGh", Some("r1")), url);
        assert_eq!(session.authorization(&http, CLIENT_ID).await.unwrap(), "OAuth 2-310174-123456-AbCdEfGh");

        // Without a refresh token an expired token is sent as is, for SoundCloud to reject
        let expired = jwt(-60);
        let (session, recorder) = renewing(SessionTokens::new(&expired, None), url);
        assert_eq!(session.authorization(&http, CLIENT_ID).await.unwrap(), format!("OAuth {expired}"));
        assert_eq!(recorder.rejections(), 0);
    }

    #[tokio::test]
    async fn a_rejected_refresh_token_ends_the_sign_in() {
        let (base_url, bodies) = serve(vec![(400, r#"{"error":"invalid_grant"}"#.to_string())]).await;
        let (session, recorder) = renewing(SessionTokens::new(&jwt(-60), Some("spent")), &base_url);
        let http = Client::new();

        assert!(matches!(session.authorization(&http, CLIENT_ID).await, Err(ApiError::Unauthorized)));
        assert!(session.tokens().refresh_token.is_none());
        assert!(recorder.renewals().is_empty());
        assert_eq!(recorder.rejections(), 1);

        // It isn't tried again (the server has stopped), and the listener only hears once
        assert!(session.authorization(&http, CLIENT_ID).await.is_ok());
        session.reject();
        assert_eq!(bodies.lock().unwrap().len(), 1);
        assert_eq!(recorder.rejections(), 1);
    }

    #[tokio::test]
    async fn a_rejected_refresh_token_waits_for_the_access_token_to_run_out() {
        let old_token = jwt(120);
        let (base_url, _) = serve(vec![(400, r#"{"error":"invalid_grant"}"#.to_string())]).await;
        let (session, recorder) = renewing(SessionTokens::new(&old_token, Some("spent")), &base_url);

        let header = session.authorization(&Client::new(), CLIENT_ID).await.unwrap();
        assert_eq!(header, format!("OAuth {old_token}"));
        assert_eq!(recorder.rejections(), 0);
    }

    #[tokio::test]
    async fn keeps_using_a_token_that_still_works_when_renewal_fails() {
        let old_token = jwt(120);
        let (base_url, bodies) = serve(vec![(503, "{}".to_string())]).await;
        let (session, recorder) = renewing(SessionTokens::new(&old_token, Some("r1")), &base_url);
        let http = Client::new();

        assert_eq!(session.authorization(&http, CLIENT_ID).await.unwrap(), format!("OAuth {old_token}"));
        // Waits before trying again (the server has stopped)
        assert_eq!(session.authorization(&http, CLIENT_ID).await.unwrap(), format!("OAuth {old_token}"));
        assert_eq!(bodies.lock().unwrap().len(), 1);
        assert_eq!(session.tokens().refresh_token.as_deref(), Some("r1"));
        assert!(recorder.renewals().is_empty());
        assert_eq!(recorder.rejections(), 0);
    }
}
