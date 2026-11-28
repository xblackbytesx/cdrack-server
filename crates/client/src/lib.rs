//! CDRack on the phone (decision 62): Rust does the bookkeeping, Kotlin
//! the device. This crate keeps the catalog the account may read in
//! SQLite and in step with the server (`sync`), queues listens and sends
//! them (`listens`), plans, fetches and checks downloads (`downloads`),
//! and answers the app's questions from the store (`browse`), online or
//! not. `cdrack-ffi` exposes it to Kotlin.
//!
//! One [`Client`] per paired server. The device token comes from the app
//! (kept encrypted with an Android Keystore key, decision 61); this crate
//! never stores it.

pub mod browse;
pub mod downloads;
pub mod listens;
pub mod pairing;
pub mod playlists;
pub mod store;
pub mod sync;
pub mod tls;
pub mod wrapped;

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use cdrack_core::api::ApiError;
use rusqlite::Connection;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The token is unknown, revoked, or its account disabled: pair again.
    #[error("This phone is no longer paired with the server. Pair it again.")]
    Unauthorized,
    /// No answer from the server (offline, unreachable, timed out).
    #[error("The server cannot be reached: {0}")]
    Offline(String),
    /// The server answered with a refusal.
    #[error("{message}")]
    Server { status: u16, error: String, message: String },
    /// A download whose bytes did not match the server's length or hash.
    #[error("The downloaded file did not check out: {0}")]
    Check(String),
    #[error("Storage: {0}")]
    Storage(String),
}

pub type Result<T> = std::result::Result<T, ClientError>;

impl From<rusqlite::Error> for ClientError {
    fn from(e: rusqlite::Error) -> Self {
        ClientError::Storage(e.to_string())
    }
}

impl From<std::io::Error> for ClientError {
    fn from(e: std::io::Error) -> Self {
        ClientError::Storage(e.to_string())
    }
}

impl From<serde_json::Error> for ClientError {
    fn from(e: serde_json::Error) -> Self {
        ClientError::Storage(format!("unreadable data: {e}"))
    }
}

impl From<reqwest::Error> for ClientError {
    fn from(e: reqwest::Error) -> Self {
        ClientError::Offline(chain(&e))
    }
}

/// The error and its causes: reqwest's own text ("error sending request
/// for url ...") hides why (DNS, refused, certificate), which is in the
/// source chain.
pub(crate) fn chain(e: &dyn std::error::Error) -> String {
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        let next = cause.to_string();
        if !text.ends_with(&next) {
            text.push_str(": ");
            text.push_str(&next);
        }
        source = cause.source();
    }
    text
}

/// Where a client keeps things.
#[derive(Debug, Clone)]
pub struct Config {
    /// `https://music.example` (or `http://` on a local network, decision
    /// 70), as paired; no trailing slash needed.
    pub server: String,
    pub token: String,
    /// The SQLite file.
    pub database: PathBuf,
    /// Downloaded audio (app-private storage, decision 63).
    pub files: PathBuf,
}

pub struct Client {
    pub(crate) db: Mutex<Connection>,
    pub(crate) http: reqwest::Client,
    pub(crate) server: String,
    pub(crate) token: String,
    pub(crate) files: PathBuf,
    /// Browse only what is on the phone (offline mode).
    pub(crate) downloaded_only: std::sync::atomic::AtomicBool,
}

impl Client {
    pub fn open(cfg: Config) -> Result<Client> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        std::fs::create_dir_all(&cfg.files)?;
        if let Some(dir) = cfg.database.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let db = store::open(&cfg.database)?;
        let http = tls::apply(reqwest::Client::builder())
            .user_agent(format!("CDRack-Android/{}", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(15))
            // Reads, not whole downloads: a stalled connection fails, a
            // slow one does not.
            .read_timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| ClientError::Storage(format!("HTTP client: {e}")))?;
        Ok(Client {
            db: Mutex::new(db),
            http,
            server: cfg.server.trim_end_matches('/').to_string(),
            token: cfg.token,
            files: cfg.files,
            downloaded_only: std::sync::atomic::AtomicBool::new(false),
        })
    }

    pub(crate) fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.server)
    }

    pub(crate) fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.http.get(self.url(path)).bearer_auth(&self.token)
    }

    pub(crate) fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.http.post(self.url(path)).bearer_auth(&self.token)
    }

    /// Who this token is (also a cheap check that the server answers and
    /// the pairing holds).
    pub async fn me(&self) -> Result<cdrack_core::api::Me> {
        json(self.get("/me").send().await?).await
    }

    /// Where Media3 streams a track (send the token as a bearer header).
    pub fn stream_url(&self, track: i64, quality: &str) -> String {
        self.url(&format!("/tracks/{track}/stream/{quality}"))
    }

    /// A cover thumbnail (256, 512 or 1024 px; send the token too).
    pub fn art_url(&self, cover: &str, size: u32) -> String {
        self.url(&format!("/art/{cover}/{size}"))
    }

    /// A track's lyrics (decision 43): synced lines carry their start.
    pub async fn lyrics(&self, track: i64) -> Result<cdrack_core::api::Lyrics> {
        json(self.get(&format!("/lyrics/{track}")).send().await?).await
    }

    /// Ask LRCLIB about a song now (decision 89; the library's owner or an
    /// admin): what it shows afterwards and one sentence on the result.
    pub async fn lookup_lyrics(&self, track: i64) -> Result<cdrack_core::api::LyricsLookup> {
        json(self.post(&format!("/lyrics/{track}/lookup")).send().await?).await
    }

    /// A complete file's facts (waits for a transcode to finish): what the
    /// player needs of an Opus stream (its end padding, decision 57).
    pub async fn file_info(&self, track: i64, quality: &str) -> Result<cdrack_core::api::FileInfo> {
        json(self.get(&format!("/tracks/{track}/file/{quality}")).send().await?).await
    }

    /// Forget this phone on the server (signing out).
    pub async fn unpair(&self) -> Result<()> {
        check(self.post("/me/unpair").send().await?).await.map(|_| ())
    }
}

/// A refusal as an error; 401 is always [`ClientError::Unauthorized`].
pub(crate) async fn check(r: reqwest::Response) -> Result<reqwest::Response> {
    let status = r.status();
    if status.is_success() {
        return Ok(r);
    }
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(ClientError::Unauthorized);
    }
    let text = r.text().await.unwrap_or_default();
    let (error, message) = match serde_json::from_str::<ApiError>(&text) {
        Ok(e) => (e.error, e.message),
        Err(_) => (String::new(), if text.is_empty() { status.to_string() } else { text }),
    };
    Err(ClientError::Server { status: status.as_u16(), error, message })
}

pub(crate) async fn json<T: serde::de::DeserializeOwned>(r: reqwest::Response) -> Result<T> {
    let r = check(r).await?;
    let bytes = r.bytes().await?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
