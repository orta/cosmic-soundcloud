// SPDX-License-Identifier: MPL-2.0

//! Rocksky scrobbling integration.
//!
//! Rocksky is a Last.fm-compatible scrobbling service.
//! Docs: https://docs.rocksky.app/migrations/from-lastfm.md
//!
//! Scrobbling needs three things. The API key and shared secret come from
//! rocksky.app/apikeys. The session key comes from signing in with [`Login`].

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Client;
use std::collections::BTreeMap;
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

const BASE_URL: &str = "https://audioscrobbler.rocksky.app/2.0";

// === Minimal MD5 implementation ===
// Per RFC 1321. No external crate needed.

#[allow(clippy::many_single_char_names, clippy::unreadable_literal)]
fn md5(input: &[u8]) -> [u8; 16] {
    // Per-round shift amounts
    const S: [u32; 64] = [
        7, 12, 17, 22,  7, 12, 17, 22,  7, 12, 17, 22,  7, 12, 17, 22,
        5,  9, 14, 20,  5,  9, 14, 20,  5,  9, 14, 20,  5,  9, 14, 20,
        4, 11, 16, 23,  4, 11, 16, 23,  4, 11, 16, 23,  4, 11, 16, 23,
        6, 10, 15, 21,  6, 10, 15, 21,  6, 10, 15, 21,  6, 10, 15, 21,
    ];
    // Precomputed table: floor(2^32 * |sin(i+1)|)
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee,
        0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
        0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa,
        0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
        0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05,
        0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039,
        0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
        0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    // Pre-processing: pad message
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = input.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    // Process each 512-bit (64-byte) chunk
    for chunk in msg.chunks(64) {
        // Break chunk into sixteen 32-bit words
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            let b = i * 4;
            *w = u32::from_le_bytes([chunk[b], chunk[b+1], chunk[b+2], chunk[b+3]]);
        }

        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);

        for i in 0u32..64 {
            let (f, g) = match i {
                0..=15  => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _       => (c ^ (b | !d), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(
                (a.wrapping_add(f).wrapping_add(K[i as usize]).wrapping_add(m[g as usize]))
                    .rotate_left(S[i as usize])
            );
            a = temp;
        }

        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut digest = [0u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());
    digest
}

fn md5_hex(input: &[u8]) -> String {
    let digest = md5(input);
    digest.iter().fold(String::with_capacity(32), |mut s, b| {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
        s
    })
}

// === Rocksky API ===

/// Compute the API signature.
/// Sort all params by key, concatenate key+value pairs, append shared secret, MD5 hash.
fn compute_signature(params: &BTreeMap<&str, String>, shared_secret: &str) -> String {
    let mut sig_str = String::new();
    for (key, value) in params {
        sig_str.push_str(key);
        sig_str.push_str(value);
    }
    sig_str.push_str(shared_secret);
    md5_hex(sig_str.as_bytes())
}

/// Scrobble a track to Rocksky.
pub async fn scrobble(
    client: &Client,
    api_key: &str,
    shared_secret: &str,
    session_key: &str,
    artist: &str,
    track: &str,
    timestamp: u64,
) -> Result<(), String> {
    let mut params: BTreeMap<&str, String> = BTreeMap::new();
    params.insert("api_key", api_key.to_string());
    params.insert("artist[0]", artist.to_string());
    params.insert("method", "track.scrobble".to_string());
    params.insert("sk", session_key.to_string());
    params.insert("timestamp[0]", timestamp.to_string());
    params.insert("track[0]", track.to_string());

    let sig = compute_signature(&params, shared_secret);

    let mut form_params: Vec<(String, String)> = params
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    form_params.push(("api_sig".to_string(), sig));
    form_params.push(("format".to_string(), "json".to_string()));

    let response = client
        .post(BASE_URL)
        .form(&form_params)
        .send()
        .await
        .map_err(|e| format!("Rocksky request failed: {e}"))?;

    if response.status().is_success() {
        eprintln!("[rocksky] Scrobbled: {artist} - {track}");
        Ok(())
    } else {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        Err(format!("Rocksky error {status}: {body}"))
    }
}

/// Get current Unix timestamp in seconds.
pub fn current_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// === Signing in ===

/// Rocksky's account API, which starts the sign-in
const ACCOUNT_API: &str = "https://api.rocksky.app";

/// Once the user approves the sign-in, rocksky.app's page sends the session key to
/// `http://localhost:6996/token`. The port is fixed in that page, and `rocksky login`
/// listens on it too.
pub const LOGIN_PORT: u16 = 6996;

/// How long to wait for the user to approve, before giving the port back
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How long one connection to the listener may take to send its request
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub enum LoginError {
    /// Not a handle, such as `name.bsky.social`
    InvalidHandle,
    /// Something else is using the port, perhaps `rocksky login`
    PortInUse,
    /// Rocksky couldn't be reached, or wouldn't start the sign-in
    Request(String),
    /// The user didn't approve within [`LOGIN_TIMEOUT`]
    TimedOut,
    Io(std::io::Error),
}

impl fmt::Display for LoginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHandle => write!(f, "Enter your Bluesky handle, such as name.bsky.social."),
            Self::PortInUse => write!(
                f,
                "Port {LOGIN_PORT} is in use, so the session key can't be received. Is `rocksky login` running?"
            ),
            Self::Request(message) => write!(f, "{message}"),
            Self::TimedOut => write!(f, "The sign-in wasn't approved in time. Try again."),
            Self::Io(error) => write!(f, "Couldn't wait for the session key: {error}"),
        }
    }
}

impl std::error::Error for LoginError {}

/// A sign-in to Rocksky, done the way `rocksky login` does it:
///
/// 1. Listen on `localhost:`[`LOGIN_PORT`].
/// 2. Send the handle to `api.rocksky.app/login` with `cli: true`, which answers with an
///    AT Protocol page where the user approves Rocksky.
/// 3. The user approves in their browser. rocksky.app's page then POSTs
///    `{"token": "<session key>"}` to the listener.
///
/// Rocksky's session keys are JWTs naming the user's DID. With `cli: true` it issues one
/// that doesn't expire, rather than one that lasts a week.
pub struct Login {
    /// The handle, tidied (no `@`, lowercase, `.bsky.social` added if no domain was given)
    pub handle: String,
    /// Open this in the user's browser
    pub authorize_url: String,
    listener: TokenListener,
}

impl Login {
    /// Start listening for the session key, and ask Rocksky where the user approves.
    pub async fn start(handle: &str) -> Result<Self, LoginError> {
        Self::start_with(&Client::new(), handle, ACCOUNT_API, LOGIN_PORT).await
    }

    async fn start_with(http: &Client, handle: &str, api: &str, port: u16) -> Result<Self, LoginError> {
        let handle = tidy_handle(handle).ok_or(LoginError::InvalidHandle)?;
        // Listen first, so a busy port is reported before the browser opens
        let listener = TokenListener::bind(port).await?;
        let authorize_url = request_authorize_url(http, api, &handle).await?;
        Ok(Self { handle, authorize_url, listener })
    }

    /// Wait for the session key, which arrives once the user approves in the browser.
    pub async fn session_key(self) -> Result<String, LoginError> {
        tokio::time::timeout(LOGIN_TIMEOUT, self.listener.receive())
            .await
            .map_err(|_| LoginError::TimedOut)?
    }
}

/// `@Name.bsky.social ` → `name.bsky.social`, and `name` → `name.bsky.social`
fn tidy_handle(handle: &str) -> Option<String> {
    let handle = handle.trim().trim_start_matches('@').to_lowercase();
    let valid = !handle.is_empty()
        && handle.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && !handle.starts_with('.')
        && !handle.ends_with('.')
        && !handle.contains("..");
    if !valid {
        return None;
    }
    Some(if handle.contains('.') { handle } else { format!("{handle}.bsky.social") })
}

async fn request_authorize_url(http: &Client, api: &str, handle: &str) -> Result<String, LoginError> {
    let response = http
        .post(format!("{api}/login"))
        .json(&serde_json::json!({ "handle": handle, "cli": true }))
        .send()
        .await
        .map_err(|e| LoginError::Request(format!("Couldn't reach Rocksky: {e}")))?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    let url = body.trim();
    if !status.is_success() {
        return Err(LoginError::Request(format!("Rocksky couldn't start the sign-in for {handle}: {url}")));
    }
    // This gets opened in a browser, so it had better be a web page
    if !url.starts_with("https://") || !url.contains("authorize") {
        return Err(LoginError::Request(format!("Rocksky answered with something unexpected: {url}")));
    }
    Ok(url.to_string())
}

/// The DID a Rocksky session key belongs to, or `None` when it isn't a Rocksky session key.
/// The signature isn't checked: only Rocksky can do that.
#[must_use]
pub fn session_key_did(session_key: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Claims {
        did: String,
    }
    let mut parts = session_key.trim().split('.');
    let (Some(_header), Some(payload), Some(_signature), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let claims: Claims = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    claims.did.starts_with("did:").then_some(claims.did)
}

/// Receives the session key that rocksky.app's page sends to localhost.
struct TokenListener {
    listeners: Vec<TcpListener>,
}

impl TokenListener {
    async fn bind(port: u16) -> Result<Self, LoginError> {
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await.map_err(|e| match e.kind() {
            std::io::ErrorKind::AddrInUse => LoginError::PortInUse,
            _ => LoginError::Io(e),
        })?;
        let port = v4.local_addr().map_err(LoginError::Io)?.port();
        let mut listeners = vec![v4];
        // Browsers may look up localhost as ::1. Without IPv6 they use 127.0.0.1.
        if let Ok(v6) = TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await {
            listeners.push(v6);
        }
        Ok(Self { listeners })
    }

    #[cfg(test)]
    fn port(&self) -> u16 {
        self.listeners[0].local_addr().unwrap().port()
    }

    /// Answer requests until one delivers a session key. Dropping this future stops listening.
    async fn receive(self) -> Result<String, LoginError> {
        let (tokens, mut received) = mpsc::channel(1);
        // Dropping these aborts the listeners and their connections
        let mut tasks = JoinSet::new();
        for listener in self.listeners {
            let tokens = tokens.clone();
            tasks.spawn(async move {
                let mut connections = JoinSet::new();
                loop {
                    while connections.try_join_next().is_some() {}
                    let Ok((socket, _)) = listener.accept().await else {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    let tokens = tokens.clone();
                    // Each on its own, so a browser's idle preconnection can't hold up the rest
                    connections.spawn(async move {
                        if let Ok(Some(token)) = tokio::time::timeout(REQUEST_TIMEOUT, answer(socket)).await {
                            let _ = tokens.send(token).await;
                        }
                    });
                }
            });
        }
        drop(tokens);
        received.recv().await.ok_or_else(|| LoginError::Request("Stopped listening for the session key.".into()))
    }
}

/// Answer one request, returning the session key if it delivered one.
///
/// The request comes from rocksky.app's page, so it's cross-origin: the browser first asks
/// with an `OPTIONS` preflight whether it may POST JSON here.
async fn answer(mut socket: TcpStream) -> Option<String> {
    let request = read_request(&mut socket).await?;
    let (status, body, token) = match (request.method.as_str(), request.path.as_str()) {
        ("OPTIONS", _) => ("204 No Content", "", None),
        ("POST", "/token") => {
            #[derive(serde::Deserialize)]
            struct Body {
                token: String,
            }
            match serde_json::from_slice::<Body>(&request.body) {
                Ok(Body { token }) if session_key_did(&token).is_some() => ("200 OK", r#"{"ok":1}"#, Some(token)),
                _ => ("400 Bad Request", r#"{"ok":0}"#, None),
            }
        }
        _ => ("404 Not Found", "", None),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\n\
         access-control-allow-origin: *\r\n\
         access-control-allow-methods: POST, OPTIONS\r\n\
         access-control-allow-headers: content-type\r\n\
         access-control-allow-private-network: true\r\n\
         content-type: application/json\r\n\
         content-length: {}\r\n\
         connection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.write_all(response.as_bytes()).await;
    let _ = socket.shutdown().await;
    token
}

struct Request {
    method: String,
    path: String,
    body: Vec<u8>,
}

/// Read one HTTP/1.1 request. `None` if it's malformed or too big for a session key.
async fn read_request(socket: &mut TcpStream) -> Option<Request> {
    const MAX: usize = 64 * 1024;
    let mut data = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = std::str::from_utf8(&data[..end]).ok()?;
            let mut lines = head.split("\r\n");
            let mut request_line = lines.next()?.split(' ');
            let method = request_line.next()?.to_string();
            let path = request_line.next()?.to_string();
            let length = lines
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
                .map_or(Some(0), |(_, value)| value.trim().parse::<usize>().ok())?;
            if length > MAX {
                return None;
            }
            let body_start = end + 4;
            while data.len() < body_start + length {
                let read = socket.read(&mut buffer).await.ok()?;
                if read == 0 {
                    return None;
                }
                data.extend_from_slice(&buffer[..read]);
            }
            let body = data[body_start..body_start + length].to_vec();
            return Some(Request { method, path, body });
        }
        if data.len() > MAX {
            return None;
        }
        let read = socket.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_rfc_1321_test_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
    }

    /// A session key shaped like Rocksky's (its signature isn't checked here)
    fn session_key(did: &str) -> String {
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD.encode(format!(r#"{{"did":"{did}","exp":32503680000}}"#));
        format!("{header}.{payload}.signature")
    }

    #[test]
    fn tidies_handles() {
        assert_eq!(tidy_handle(" @Orta.io "), Some("orta.io".into()));
        assert_eq!(tidy_handle("orta"), Some("orta.bsky.social".into()));
        assert_eq!(tidy_handle("name.bsky.social"), Some("name.bsky.social".into()));
        for invalid in ["", "@", "na me.bsky.social", ".orta.io", "orta.io.", "orta..io", "orta.io/x"] {
            assert_eq!(tidy_handle(invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn reads_the_did_from_a_session_key() {
        assert_eq!(session_key_did(&session_key("did:plc:abc")), Some("did:plc:abc".into()));
        assert_eq!(session_key_did(&format!(" {}\n", session_key("did:plc:abc"))), Some("did:plc:abc".into()));
        assert_eq!(session_key_did(&session_key("someone")), None);
        assert_eq!(session_key_did("not-a-jwt"), None);
        assert_eq!(session_key_did("a.b.c.d"), None);
    }

    #[tokio::test]
    async fn receives_the_session_key_from_the_browser() {
        let (api, requests) =
            crate::api::test_server::serve(vec![(200, "https://bsky.social/oauth/authorize?request_uri=x\n".into())]).await;
        let http = Client::new();
        let login = Login::start_with(&http, "@Name.bsky.social", &api, 0).await.unwrap();
        assert_eq!(login.handle, "name.bsky.social");
        assert_eq!(login.authorize_url, "https://bsky.social/oauth/authorize?request_uri=x");
        let sent: serde_json::Value = serde_json::from_str(&requests.lock().unwrap()[0]).unwrap();
        assert_eq!(sent, serde_json::json!({ "handle": "name.bsky.social", "cli": true }));

        let url = format!("http://127.0.0.1:{}/token", login.listener.port());
        let waiting = tokio::spawn(login.session_key());

        // What rocksky.app's page does: a CORS preflight, then the POST
        let preflight = http
            .request(reqwest::Method::OPTIONS, &url)
            .header("origin", "https://rocksky.app")
            .header("access-control-request-method", "POST")
            .header("access-control-request-headers", "content-type")
            .header("access-control-request-private-network", "true")
            .send()
            .await
            .unwrap();
        assert_eq!(preflight.status(), 204);
        assert_eq!(preflight.headers()["access-control-allow-origin"], "*");
        assert_eq!(preflight.headers()["access-control-allow-private-network"], "true");

        // Something that isn't a session key is refused, and the wait goes on
        let junk = http.post(&url).json(&serde_json::json!({ "token": "junk" })).send().await.unwrap();
        assert_eq!(junk.status(), 400);
        assert!(!waiting.is_finished());

        let key = session_key("did:plc:abc");
        let delivered = http.post(&url).json(&serde_json::json!({ "token": key })).send().await.unwrap();
        assert_eq!(delivered.status(), 200);
        assert_eq!(delivered.headers()["access-control-allow-origin"], "*");
        assert_eq!(waiting.await.unwrap().unwrap(), key);

        // Once the key has arrived, nothing is listening
        assert!(http.post(&url).send().await.is_err());
    }

    #[tokio::test]
    async fn reports_when_rocksky_refuses_the_handle() {
        let (api, _) = crate::api::test_server::serve(vec![(400, "Invalid handle".into())]).await;
        let error = Login::start_with(&Client::new(), "nobody.example", &api, 0).await.err().unwrap();
        assert!(matches!(&error, LoginError::Request(message) if message.contains("Invalid handle")), "{error}");
    }

    #[tokio::test]
    async fn refuses_to_open_anything_but_a_web_page() {
        let (api, _) = crate::api::test_server::serve(vec![(200, "file:///etc/authorize".into())]).await;
        let error = Login::start_with(&Client::new(), "name.bsky.social", &api, 0).await.err().unwrap();
        assert!(matches!(error, LoginError::Request(_)), "{error}");
    }

    #[tokio::test]
    async fn reports_a_busy_port_before_asking_rocksky() {
        let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = taken.local_addr().unwrap().port();
        // No API server: the port is checked first
        let error = Login::start_with(&Client::new(), "name.bsky.social", "http://127.0.0.1:9", port).await.err().unwrap();
        assert!(matches!(error, LoginError::PortInUse), "{error}");
    }

    #[test]
    fn signature_sorts_params_and_appends_secret() {
        let mut params = BTreeMap::new();
        params.insert("method", "track.scrobble".to_string());
        params.insert("api_key", "key".to_string());
        assert_eq!(
            compute_signature(&params, "secret"),
            md5_hex(b"api_keykeymethodtrack.scrobblesecret")
        );
    }
}
