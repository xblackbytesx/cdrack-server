//! Lyrics (decisions 11, 43, 89): which lyrics a track shows, the owner's
//! replacement, and LRCLIB lookups (the background job and lookups by hand).
//!
//! What a track shows, first that has text: the owner's replacement (or
//! nothing, when the owner removed them); synced local lyrics (embedded, or
//! an `.lrc` file beside the audio); synced lyrics from LRCLIB; plain local
//! lyrics; plain lyrics from LRCLIB. Synced beats plain (decision 89):
//! LRCLIB's synced lyrics are only ever there for a song with plain lyrics
//! of its own when someone asked for them. Nothing is written to files.
//!
//! LRCLIB only runs when the operator turns it on (`CDRACK_LRCLIB=on`): it
//! sends a track's artist, title, album and duration to lrclib.net. One
//! request a second for the job and the lookups by hand together, a plain
//! `CDRack/<version>` user agent. Answers are kept; "not found" is asked
//! again after 30 days; a later answer never replaces lyrics with nothing,
//! nor synced lyrics with plain ones (unless the owner picks them).

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use cdrack_core::lyrics::{self, Parsed};
use cdrack_core::model::Track;
use cdrack_core::tags::TagBag;
use sqlx::PgPool;
use sqlx::types::Json;

/// What a track shows.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Shown {
    /// `owner`, `embedded`, `sidecar` or `lrclib`.
    pub source: &'static str,
    #[serde(flatten)]
    pub parsed: Parsed,
    /// The text as stored, for the owner's editor.
    #[serde(skip)]
    pub raw: String,
}

/// The longest text the owner may store (the column's limit).
pub const MAX_TEXT: usize = 262_144;

pub async fn shown(pool: &PgPool, track: i64) -> sqlx::Result<Option<Shown>> {
    let tags: Option<Json<Vec<TagBag>>> =
        sqlx::query_scalar("SELECT tags FROM tracks WHERE id = $1").bind(track).fetch_optional(pool).await?;
    let Some(tags) = tags else { return Ok(None) };
    let rows: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT source, text FROM lyrics WHERE track_id = $1").bind(track).fetch_all(pool).await?;
    let get = |s: &str| rows.iter().find(|r| r.0 == s).map(|r| r.1.clone());
    if let Some(owner) = get("owner") {
        return Ok(owner.map(|t| Shown { source: "owner", parsed: lyrics::parse(&t), raw: t }));
    }
    let embedded = Track::from_tags(&tags.0).lyrics.map(|l| l.text);
    // In order of preference among equals: the file's own, then LRCLIB's.
    let all: Vec<(&'static str, String)> =
        [("embedded", embedded), ("sidecar", get("sidecar").flatten()), ("lrclib", get("lrclib").flatten())]
            .into_iter()
            .filter_map(|(s, t)| t.filter(|t| !t.trim().is_empty()).map(|t| (s, t)))
            .collect();
    let parsed: Vec<(&'static str, Parsed, String)> =
        all.into_iter().map(|(s, t)| (s, lyrics::parse(&t), t)).filter(|(_, p, _)| !p.lines.is_empty()).collect();
    Ok(parsed.iter().find(|(_, p, _)| p.synced).or_else(|| parsed.first()).map(|(s, p, t)| Shown {
        source: s,
        parsed: p.clone(),
        raw: t.clone(),
    }))
}

/// The owner replaces a track's lyrics (`Some`), removes them (`Some("")`
/// is refused: use `remove`), or goes back to what the files and LRCLIB
/// say (`reset`). The caller checks ownership.
pub async fn set_owner_text(pool: &PgPool, track: i64, text: Option<&str>) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO lyrics (track_id, source, text) VALUES ($1, 'owner', $2) \
         ON CONFLICT (track_id, source) DO UPDATE SET text = EXCLUDED.text, updated_at = now()",
    )
    .bind(track)
    .bind(text)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn reset_owner(pool: &PgPool, track: i64) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM lyrics WHERE track_id = $1 AND source = 'owner'").bind(track).execute(pool).await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Who may do what.

/// A track as the lyrics pages see it, for someone who may look its lyrics
/// up: the library's owner, or an admin (decision 89).
#[derive(Debug, Clone)]
pub struct Access {
    pub title: String,
    pub album: Option<i64>,
    pub library: i64,
    /// The library's owner: may also type, remove and restore lyrics.
    pub owner: bool,
}

/// Title, album, library, its owner.
type AccessRow = (Option<String>, Option<i64>, i64, Option<i64>);

/// `None`: no such track, or the user is neither its library's owner nor an
/// admin.
pub async fn access(pool: &PgPool, user: &crate::accounts::User, track: i64) -> sqlx::Result<Option<Access>> {
    let row: Option<AccessRow> = sqlx::query_as(
        "SELECT t.title, t.album_id, t.library_id, l.owner_id FROM tracks t JOIN libraries l ON l.id = t.library_id \
         WHERE t.id = $1",
    )
    .bind(track)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|(title, album, library, owner_id)| {
        let owner = owner_id == Some(user.id);
        (owner || user.is_admin).then(|| Access {
            title: title.unwrap_or_else(|| "Untitled".into()),
            album,
            library,
            owner,
        })
    }))
}

// ---------------------------------------------------------------------------
// LRCLIB.

/// An HTTP client with rustls on ring (installed once per process), the
/// `CDRack/<version>` user agent and a 20 s timeout (LRCLIB, Last.fm).
pub fn client() -> Result<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .user_agent(format!("CDRack/{}", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(20))
        .build()
        .context("building the HTTP client")
}

/// The spacing between two requests to LRCLIB.
pub const SPACING: Duration = Duration::from_secs(1);

/// LRCLIB as the server talks to it: one client, one request at a time and
/// [`SPACING`] apart (the job and the lookups by hand share it), and a bell
/// that wakes the job when songs are queued.
pub struct Lrclib {
    client: reqwest::Client,
    base: String,
    spacing: Duration,
    last: tokio::sync::Mutex<Option<Instant>>,
    wake: tokio::sync::Notify,
}

impl Lrclib {
    pub fn new(base: &str, spacing: Duration) -> Result<Arc<Self>> {
        let client = client()?;
        Ok(Arc::new(Self {
            client,
            base: base.trim_end_matches('/').to_string(),
            spacing,
            last: tokio::sync::Mutex::new(None),
            wake: tokio::sync::Notify::new(),
        }))
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// GET `path` with `query`: `None` when LRCLIB answers 404.
    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str, query: &[(&str, String)]) -> Result<Option<T>> {
        let url =
            reqwest::Url::parse_with_params(&format!("{}{path}", self.base), query).context("the LRCLIB address")?;
        // One request at a time: the lock is held across the retries.
        let mut last = self.last.lock().await;
        let mut tries = 0;
        let resp = loop {
            if let Some(t) = *last {
                let since = t.elapsed();
                if since < self.spacing {
                    tokio::time::sleep(self.spacing - since).await;
                }
            }
            let sent = self.client.get(url.clone()).send().await;
            *last = Some(Instant::now());
            let resp = match sent {
                Ok(r) => r,
                Err(e) => return Err(noted(anyhow::Error::from(e).context("asking LRCLIB"))),
            };
            tries += 1;
            match crate::musicbrainz::busy_wait(&resp, tries, self.spacing) {
                Some(wait) => tokio::time::sleep(wait).await,
                None => break resp,
            }
        };
        drop(last);
        let answer = match resp.status() {
            s if s.is_success() => resp.json().await.map(Some).context("LRCLIB's answer"),
            reqwest::StatusCode::NOT_FOUND => Ok(None),
            reqwest::StatusCode::BAD_REQUEST => {
                // LRCLIB's reason, e.g. "duration: must be between 1 and 3600".
                let body: serde_json::Value = resp.json().await.unwrap_or_default();
                let why = body.get("message").and_then(|m| m.as_str()).unwrap_or("no reason given");
                Err(anyhow::Error::new(Refused(why.chars().take(200).collect())))
            }
            s => Err(anyhow::anyhow!("LRCLIB answered {s}")),
        };
        match answer {
            Ok(a) => {
                note(|s| s.last_answer = Some(std::time::SystemTime::now()));
                Ok(a)
            }
            Err(e) => Err(noted(e)),
        }
    }
}

/// LRCLIB will not take this song as asked (a 400): asking again changes
/// nothing, so the job moves on (decision 98).
#[derive(Debug, thiserror::Error)]
#[error("LRCLIB refused the song: {0}")]
pub struct Refused(pub String);

/// A failed request as people read it.
pub fn failure(e: &anyhow::Error) -> String {
    match e.downcast_ref::<Refused>() {
        Some(r) => r.to_string(),
        None => format!("LRCLIB could not be asked: {e:#}"),
    }
}

/// The longest song LRCLIB takes, in seconds.
pub const MAX_SECONDS: i64 = 3600;

fn noted(e: anyhow::Error) -> anyhow::Error {
    let msg = format!("{e:#}");
    note(|s| s.last_error = Some((std::time::SystemTime::now(), msg)));
    e
}

/// One LRCLIB record (`/api/get`, `/api/get/{id}`, `/api/search`).
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Record {
    pub id: i64,
    pub track_name: Option<String>,
    pub artist_name: Option<String>,
    pub album_name: Option<String>,
    /// Seconds.
    pub duration: Option<f64>,
    pub instrumental: bool,
    pub plain_lyrics: Option<String>,
    pub synced_lyrics: Option<String>,
}

impl Record {
    /// The text to keep: synced when there is, else plain.
    pub fn text(&self) -> Option<String> {
        let keep = |t: &Option<String>| t.clone().filter(|t| !t.trim().is_empty());
        keep(&self.synced_lyrics)
            .filter(|t| lyrics::parse(t).synced)
            .or_else(|| keep(&self.plain_lyrics))
            .or_else(|| keep(&self.synced_lyrics))
            .map(|t| t.chars().take(MAX_TEXT / 4).collect())
    }

    pub fn synced(&self) -> bool {
        self.text().is_some_and(|t| lyrics::parse(&t).synced)
    }
}

/// One track to look up: id, artist, title, album, duration in seconds.
type Wanted = (i64, String, String, Option<String>, i64);

/// The tracks LRCLIB is still to be asked about (the job's queue): present,
/// with a title, artist and length, not the owner's own, and either never
/// asked while it has no lyrics of its own, or due again (a "not found"
/// after 30 days, or queued by hand: `retry_after` passed).
const WANTED: &str = "t.missing_since IS NULL AND btrim(t.title) <> '' AND btrim(t.artist) <> '' \
    AND (t.duration_ms + 500) / 1000 BETWEEN 1 AND 3600 \
    AND NOT EXISTS (SELECT 1 FROM lyrics o WHERE o.track_id = t.id AND o.source = 'owner') \
    AND CASE WHEN EXISTS (SELECT 1 FROM lyrics l WHERE l.track_id = t.id AND l.source = 'lrclib') \
      THEN EXISTS (SELECT 1 FROM lyrics l WHERE l.track_id = t.id AND l.source = 'lrclib' AND l.retry_after <= now()) \
      ELSE t.lyrics IS NULL AND NOT EXISTS (SELECT 1 FROM lyrics s WHERE s.track_id = t.id AND s.source = 'sidecar') \
    END";

/// The next track LRCLIB should be asked about.
async fn next_wanted(pool: &PgPool) -> sqlx::Result<Option<Wanted>> {
    sqlx::query_as(&format!(
        "SELECT t.id, t.artist, t.title, t.album, (t.duration_ms + 500) / 1000 FROM tracks t WHERE {WANTED} \
         ORDER BY t.id LIMIT 1"
    ))
    .fetch_optional(pool)
    .await
}

/// The lookup job as it runs (the admin's Lyrics page, decision 86): on,
/// the address, the last answer, the last error. Kept in memory; a
/// restart clears it.
#[derive(Debug, Clone, Default)]
pub struct JobStatus {
    pub on: bool,
    pub url: String,
    pub last_answer: Option<std::time::SystemTime>,
    pub last_error: Option<(std::time::SystemTime, String)>,
}

static JOB: std::sync::LazyLock<std::sync::Mutex<JobStatus>> = std::sync::LazyLock::new(Default::default);

pub fn job_status() -> JobStatus {
    JOB.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

fn note(f: impl FnOnce(&mut JobStatus)) {
    f(&mut JOB.lock().unwrap_or_else(|p| p.into_inner()));
}

/// One recent answer.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Answered {
    pub title: Option<String>,
    pub artist: Option<String>,
    /// `synced`, `plain` or `not found`.
    pub result: String,
    pub at: String,
    /// When "not found" is asked again.
    pub retry: Option<String>,
}

/// What the admin's Lyrics page shows (decision 86).
#[derive(Debug, Clone, Default)]
pub struct Overview {
    /// Still to be asked (never, or due again).
    pub waiting: i64,
    /// "Not found", asked again later (or not, after a lookup by hand).
    pub not_found: i64,
    pub synced: i64,
    pub plain: i64,
    /// The next in the queue: title and artist.
    pub next: Vec<(Option<String>, Option<String>)>,
    pub recent: Vec<Answered>,
}

/// Synced lyrics carry a time tag (`[01:23`).
const SYNCED: &str = "'\\[\\d+:\\d+'";

/// The queue and the latest answers; times in `tz`.
pub async fn overview(pool: &PgPool, tz: &str) -> sqlx::Result<Overview> {
    let waiting: i64 =
        sqlx::query_scalar(&format!("SELECT count(*) FROM tracks t WHERE {WANTED}")).fetch_one(pool).await?;
    let (not_found, synced, plain): (i64, i64, i64) = sqlx::query_as(&format!(
        "SELECT count(*) FILTER (WHERE text IS NULL AND retry_after > now()), \
           count(*) FILTER (WHERE text ~ {SYNCED}), \
           count(*) FILTER (WHERE text IS NOT NULL AND text !~ {SYNCED}) \
         FROM lyrics WHERE source = 'lrclib'"
    ))
    .fetch_one(pool)
    .await?;
    let next = sqlx::query_as(&format!("SELECT t.title, t.artist FROM tracks t WHERE {WANTED} ORDER BY t.id LIMIT 10"))
        .fetch_all(pool)
        .await?;
    let recent = sqlx::query_as(&format!(
        "SELECT t.title, t.artist, \
           CASE WHEN l.text IS NULL THEN 'not found' WHEN l.text ~ {SYNCED} THEN 'synced' ELSE 'plain' END AS result, \
           to_char(l.updated_at AT TIME ZONE $1, 'YYYY-MM-DD HH24:MI') AS at, \
           CASE WHEN l.text IS NULL AND l.retry_after < 'infinity' \
             THEN to_char(l.retry_after AT TIME ZONE $1, 'YYYY-MM-DD') END AS retry \
         FROM lyrics l JOIN tracks t ON t.id = l.track_id WHERE l.source = 'lrclib' \
         ORDER BY l.updated_at DESC LIMIT 50"
    ))
    .bind(tz)
    .fetch_all(pool)
    .await?;
    Ok(Overview { waiting, not_found, synced, plain, next, recent })
}

/// Keep an answer for `track`. Unless `force` (the owner picked it), it
/// never replaces lyrics with nothing, nor synced lyrics with plain ones.
/// Nothing found: asked again after 30 days, or never by the job when the
/// song has lyrics of its own (it was asked about by hand).
async fn store(pool: &PgPool, track: i64, text: Option<&str>, force: bool) -> sqlx::Result<()> {
    sqlx::query(&format!(
        "INSERT INTO lyrics (track_id, source, text, retry_after) \
         SELECT $1, 'lrclib', $2::text, CASE WHEN $2::text IS NOT NULL THEN NULL \
           WHEN t.lyrics IS NOT NULL OR EXISTS (SELECT 1 FROM lyrics s WHERE s.track_id = t.id AND s.source = 'sidecar') \
             THEN 'infinity'::timestamptz \
           ELSE now() + interval '30 days' END \
         FROM tracks t WHERE t.id = $1 \
         ON CONFLICT (track_id, source) DO UPDATE SET \
           text = CASE WHEN $3 THEN EXCLUDED.text \
             WHEN EXCLUDED.text IS NULL THEN lyrics.text \
             WHEN lyrics.text ~ {SYNCED} AND EXCLUDED.text !~ {SYNCED} THEN lyrics.text \
             ELSE EXCLUDED.text END, \
           retry_after = CASE WHEN EXCLUDED.text IS NULL AND (lyrics.text IS NULL OR $3) THEN EXCLUDED.retry_after END, \
           updated_at = now()"
    ))
    .bind(track)
    .bind(text)
    .bind(force)
    .execute(pool)
    .await?;
    Ok(())
}

fn result_of(text: Option<&str>) -> &'static str {
    match text {
        None => "not found",
        Some(t) if lyrics::parse(t).synced => "synced",
        Some(_) => "plain",
    }
}

/// Ask LRCLIB about the next track (its exact lookup). `Ok(false)`:
/// nothing left to ask.
pub async fn lookup_next(pool: &PgPool, lr: &Lrclib) -> Result<bool> {
    let Some((id, artist, title, album, seconds)) = next_wanted(pool).await? else { return Ok(false) };
    let mut q: Vec<(&str, String)> =
        vec![("artist_name", artist), ("track_name", title), ("duration", seconds.to_string())];
    if let Some(a) = album {
        q.push(("album_name", a));
    }
    let found: Option<Record> = match lr.get("/api/get", &q).await {
        Ok(f) => f,
        // Kept as "not found" (asked again in 30 days), so the songs after
        // it are not held up behind it.
        Err(e) if e.is::<Refused>() => {
            tracing::warn!(track = id, error = %e, "LRCLIB lookup");
            store(pool, id, None, false).await?;
            return Ok(true);
        }
        Err(e) => return Err(e),
    };
    let text = found.and_then(|r| r.text());
    // One line per answer, the track's id only (no titles in the log).
    tracing::info!(track = id, result = result_of(text.as_deref()), "LRCLIB answered");
    store(pool, id, text.as_deref(), false).await?;
    Ok(true)
}

/// One of LRCLIB's matches for a song, for the owner to pick.
#[derive(Debug, Clone)]
pub struct Match {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    /// `m:ss`.
    pub length: String,
    pub synced: bool,
    /// The first lines, without time tags.
    pub preview: String,
    /// The one kept by this lookup.
    pub chosen: bool,
}

impl Match {
    fn of(r: &Record, chosen: bool) -> Option<Match> {
        let text = r.text()?;
        let parsed = lyrics::parse(&text);
        let preview: Vec<&str> = parsed.lines.iter().map(|l| l.text.trim()).filter(|t| !t.is_empty()).take(2).collect();
        let s = r.duration.unwrap_or(0.0).round() as i64;
        Some(Match {
            id: r.id,
            title: r.track_name.clone().unwrap_or_default(),
            artist: r.artist_name.clone().unwrap_or_default(),
            album: r.album_name.clone(),
            length: format!("{}:{:02}", s / 60, s % 60),
            synced: parsed.synced,
            preview: preview.join(" / "),
            chosen,
        })
    }
}

/// What a lookup by hand did.
#[derive(Debug, Clone)]
pub struct Lookup {
    /// What LRCLIB had at best: `synced`, `plain` or `not found`.
    pub result: &'static str,
    /// Lyrics found earlier stay (nothing better came back).
    pub kept: bool,
    /// Every match with lyrics, the chosen one first (for the web page).
    pub matches: Vec<Match>,
}

#[derive(Debug, thiserror::Error)]
pub enum LookupError {
    #[error("LRCLIB needs the song's title, artist and length; this song lacks one.")]
    Untagged,
    #[error("LRCLIB only has songs up to an hour long.")]
    Length,
    #[error("No such track.")]
    NotFound,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    Lrclib(#[from] anyhow::Error),
}

/// How far a match's length may be from the song's, in seconds.
const LENGTH_SLACK: f64 = 3.0;

/// Artist, title, album, length in milliseconds.
type SongTags = (Option<String>, Option<String>, Option<String>, Option<i64>);

/// Look a song up now (decision 89): the exact lookup the job makes, then
/// LRCLIB's search when that has no synced lyrics. The best is kept:
/// synced before plain, the exact answer before a search hit, then the same
/// album, then the closest length (search hits more than 3 s off are not
/// taken, but listed). Ignores the queue and the 30-day wait.
pub async fn lookup_track(pool: &PgPool, lr: &Lrclib, track: i64) -> Result<Lookup, LookupError> {
    let row: Option<SongTags> = sqlx::query_as("SELECT artist, title, album, duration_ms FROM tracks WHERE id = $1")
        .bind(track)
        .fetch_optional(pool)
        .await?;
    let Some((artist, title, album, ms)) = row else { return Err(LookupError::NotFound) };
    let filled = |s: Option<String>| s.filter(|s| !s.trim().is_empty());
    let (Some(artist), Some(title), Some(ms)) = (filled(artist), filled(title), ms) else {
        return Err(LookupError::Untagged);
    };
    let seconds = (ms + 500) / 1000;
    if !(1..=MAX_SECONDS).contains(&seconds) {
        return Err(LookupError::Length);
    }
    let mut q: Vec<(&str, String)> =
        vec![("artist_name", artist.clone()), ("track_name", title.clone()), ("duration", seconds.to_string())];
    if let Some(a) = &album {
        q.push(("album_name", a.clone()));
    }
    let exact: Option<Record> = lr.get("/api/get", &q).await?;
    let mut found: Vec<Record> = Vec::new();
    if let Some(e) = exact.clone().filter(|r| r.text().is_some() && !r.instrumental) {
        found.push(e);
    }
    if !exact.as_ref().is_some_and(Record::synced) {
        let hits: Vec<Record> = lr
            .get("/api/search", &[("track_name", title.clone()), ("artist_name", artist.clone())])
            .await?
            .unwrap_or_default();
        for h in hits {
            if !h.instrumental && h.text().is_some() && !found.iter().any(|f| f.id == h.id) {
                found.push(h);
            }
        }
    }
    let exact_id = exact.as_ref().map(|e| e.id);
    let off = |r: &Record| r.duration.map_or(f64::MAX, |d| (d - ms as f64 / 1000.0).abs());
    let same_album = |r: &Record| {
        album.as_ref().zip(r.album_name.as_ref()).is_some_and(|(a, b)| a.trim().eq_ignore_ascii_case(b.trim()))
    };
    found.sort_by(|a, b| {
        let key = |r: &Record| (!r.synced(), Some(r.id) != exact_id, !same_album(r));
        key(a).cmp(&key(b)).then(off(a).total_cmp(&off(b)))
    });
    let best = found.iter().find(|r| Some(r.id) == exact_id || off(r) <= LENGTH_SLACK).cloned();
    let text = best.as_ref().and_then(Record::text);
    let before: Option<String> =
        sqlx::query_scalar("SELECT text FROM lyrics WHERE track_id = $1 AND source = 'lrclib'")
            .bind(track)
            .fetch_optional(pool)
            .await?
            .flatten();
    tracing::info!(track, result = result_of(text.as_deref()), "LRCLIB answered a lookup by hand");
    store(pool, track, text.as_deref(), false).await?;
    let after: Option<String> = sqlx::query_scalar("SELECT text FROM lyrics WHERE track_id = $1 AND source = 'lrclib'")
        .bind(track)
        .fetch_optional(pool)
        .await?
        .flatten();
    let kept = before.is_some() && after == before && text != before;
    let chosen = best.as_ref().map(|b| b.id).filter(|_| !kept);
    let mut matches: Vec<Match> = Vec::new();
    if let Some(b) = best.as_ref().filter(|_| chosen.is_some()) {
        matches.extend(Match::of(b, true));
    }
    matches.extend(found.iter().filter(|r| Some(r.id) != chosen).filter_map(|r| Match::of(r, false)).take(10));
    Ok(Lookup { result: result_of(text.as_deref()), kept, matches })
}

/// A lookup's outcome as a key (for a redirect) given what the song shows
/// afterwards: `synced`, `synced-hidden` (the song keeps its own synced
/// lyrics or the owner's text), `plain`, `plain-hidden`, `kept`, `none`.
pub fn outcome(l: &Lookup, shown: Option<&str>) -> &'static str {
    let lrclib = shown == Some("lrclib");
    match (l.kept, l.result) {
        (true, _) => "kept",
        (_, "synced") if lrclib => "synced",
        (_, "synced") => "synced-hidden",
        (_, "plain") if lrclib => "plain",
        (_, "plain") => "plain-hidden",
        _ => "none",
    }
}

/// The sentence for an [`outcome`] key.
pub fn outcome_line(key: Option<&str>) -> &'static str {
    match key {
        Some("synced") => "Found synced lyrics.",
        Some("synced-hidden") => "Found synced lyrics, but the song keeps showing its own synced lyrics or your text.",
        Some("plain") => "LRCLIB only has plain lyrics for this song.",
        Some("plain-hidden") => "LRCLIB only has plain lyrics; the song keeps showing its own.",
        Some("kept") => "Nothing better at LRCLIB; the lyrics found before stay.",
        _ => "LRCLIB has no lyrics for this song.",
    }
}

/// The owner (or an admin) picks one of LRCLIB's matches: it replaces what
/// LRCLIB gave the song before. `Ok(None)`: LRCLIB no longer has it.
pub async fn use_match(pool: &PgPool, lr: &Lrclib, track: i64, id: i64) -> Result<Option<&'static str>, LookupError> {
    let found: Option<Record> = lr.get(&format!("/api/get/{id}"), &[]).await?;
    let Some(text) = found.and_then(|r| r.text()) else { return Ok(None) };
    store(pool, track, Some(&text), true).await?;
    Ok(Some(result_of(Some(&text))))
}

/// Forget what LRCLIB gave a song; the job does not ask about it again (a
/// lookup by hand still may).
pub async fn forget(pool: &PgPool, track: i64) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE lyrics SET text = NULL, retry_after = 'infinity', updated_at = now() \
         WHERE track_id = $1 AND source = 'lrclib'",
    )
    .bind(track)
    .execute(pool)
    .await?;
    Ok(())
}

/// Which songs to ask LRCLIB about again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskAgain {
    /// Songs without lyrics LRCLIB had nothing for.
    NotFound,
    /// Songs showing plain lyrics (their own or LRCLIB's): for synced ones.
    Plain,
}

/// Queue a library's songs for the job, now (decision 89). How many.
pub async fn ask_again(pool: &PgPool, lr: Option<&Lrclib>, library: i64, what: AskAgain) -> sqlx::Result<u64> {
    let which = match what {
        AskAgain::NotFound => "k.kind = 'none' AND k.asked AND k.retry_after < 'infinity'",
        AskAgain::Plain => "k.kind = 'plain' AND k.source <> 'owner'",
    };
    let done = sqlx::query(&format!(
        "WITH {KINDS} \
         INSERT INTO lyrics (track_id, source, text, retry_after) \
         SELECT k.id, 'lrclib', NULL, now() FROM k WHERE {which} AND k.lookable \
         ON CONFLICT (track_id, source) DO UPDATE SET retry_after = now(), updated_at = now()"
    ))
    .bind(library)
    .execute(pool)
    .await?
    .rows_affected();
    if let Some(lr) = lr {
        lr.wake.notify_one();
    }
    Ok(done)
}

/// Every present song of library `$1` with what it shows: `kind`
/// (`synced`, `plain`, `none`, `removed`), `source` (`owner`, `files`,
/// `lrclib`, none) and LRCLIB's row. Mirrors [`shown`].
const KINDS: &str = "k AS (SELECT t.id, t.title, t.artist, t.album, t.album_id, \
     (t.title IS NOT NULL AND t.artist IS NOT NULL AND t.duration_ms IS NOT NULL) AS lookable, \
     lr.track_id IS NOT NULL AS asked, lr.text IS NOT NULL AS lrclib_text, lr.retry_after, \
     CASE WHEN o.track_id IS NOT NULL THEN \
         CASE WHEN o.text IS NULL THEN 'removed' WHEN o.text ~ '\\[\\d+:\\d+' THEN 'synced' ELSE 'plain' END \
       WHEN t.lyrics = 'synced' OR sc.text ~ '\\[\\d+:\\d+' OR lr.text ~ '\\[\\d+:\\d+' THEN 'synced' \
       WHEN t.lyrics = 'plain' OR nullif(trim(sc.text), '') IS NOT NULL OR nullif(trim(lr.text), '') IS NOT NULL \
         THEN 'plain' \
       ELSE 'none' END AS kind, \
     CASE WHEN o.track_id IS NOT NULL THEN 'owner' \
       WHEN t.lyrics = 'synced' OR sc.text ~ '\\[\\d+:\\d+' THEN 'files' \
       WHEN lr.text ~ '\\[\\d+:\\d+' THEN 'lrclib' \
       WHEN t.lyrics = 'plain' OR nullif(trim(sc.text), '') IS NOT NULL THEN 'files' \
       WHEN nullif(trim(lr.text), '') IS NOT NULL THEN 'lrclib' \
       ELSE '' END AS source \
   FROM tracks t \
   LEFT JOIN lyrics o ON o.track_id = t.id AND o.source = 'owner' \
   LEFT JOIN lyrics sc ON sc.track_id = t.id AND sc.source = 'sidecar' \
   LEFT JOIN lyrics lr ON lr.track_id = t.id AND lr.source = 'lrclib' \
   WHERE t.library_id = $1 AND t.missing_since IS NULL)";

/// A library's lyrics in numbers (the owner's Lyrics tab and overview).
#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct Counts {
    pub songs: i64,
    pub synced: i64,
    pub plain: i64,
    /// No lyrics, or removed by the owner.
    pub none: i64,
    /// Without lyrics, LRCLIB asked and had nothing.
    pub not_found: i64,
    /// Showing plain lyrics that are not the owner's own.
    pub plain_lookable: i64,
}

pub async fn counts(pool: &PgPool, library: i64) -> sqlx::Result<Counts> {
    sqlx::query_as(&format!(
        "WITH {KINDS} SELECT count(*) AS songs, \
           count(*) FILTER (WHERE kind = 'synced') AS synced, \
           count(*) FILTER (WHERE kind = 'plain') AS plain, \
           count(*) FILTER (WHERE kind IN ('none', 'removed')) AS none, \
           count(*) FILTER (WHERE kind = 'none' AND asked AND lookable AND retry_after > now() \
             AND retry_after < 'infinity') AS not_found, \
           count(*) FILTER (WHERE kind = 'plain' AND source <> 'owner' AND lookable) AS plain_lookable \
         FROM k"
    ))
    .bind(library)
    .fetch_one(pool)
    .await
}

/// One song on the Lyrics tab.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Song {
    pub id: i64,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_id: Option<i64>,
    pub kind: String,
    pub source: String,
    pub lookable: bool,
    pub asked: bool,
    pub lrclib_text: bool,
    /// LRCLIB is asked again from this day; `never` after a lookup by hand.
    pub retry: Option<String>,
    /// Queued: the job asks soon.
    pub due: bool,
}

/// The songs of one kind (`none` includes removed), 50 a page, by artist,
/// album and title. Also the total.
pub async fn songs(pool: &PgPool, library: i64, kind: &str, page: i64, tz: &str) -> sqlx::Result<(Vec<Song>, i64)> {
    let kinds: &[&str] = match kind {
        "synced" => &["synced"],
        "plain" => &["plain"],
        _ => &["none", "removed"],
    };
    let kinds: Vec<String> = kinds.iter().map(|s| s.to_string()).collect();
    let total: i64 = sqlx::query_scalar(&format!("WITH {KINDS} SELECT count(*) FROM k WHERE kind = ANY($2)"))
        .bind(library)
        .bind(&kinds)
        .fetch_one(pool)
        .await?;
    let rows = sqlx::query_as(&format!(
        "WITH {KINDS} SELECT id, title, artist, album, album_id, kind, source, lookable, asked, lrclib_text, \
           CASE WHEN retry_after = 'infinity' THEN 'never' WHEN retry_after > now() \
             THEN to_char(retry_after AT TIME ZONE $5, 'YYYY-MM-DD') END AS retry, \
           coalesce(retry_after <= now(), false) AS due \
         FROM k WHERE kind = ANY($2) \
         ORDER BY lower(coalesce(artist, '')), lower(coalesce(album, '')), lower(coalesce(title, '')), id \
         LIMIT $3 OFFSET $4"
    ))
    .bind(library)
    .bind(&kinds)
    .bind(PAGE)
    .bind((page.max(1) - 1) * PAGE)
    .bind(tz)
    .fetch_all(pool)
    .await?;
    Ok((rows, total))
}

/// Songs per page on the Lyrics tab.
pub const PAGE: i64 = 50;

/// The lookup loop: one request a second while there is work, a look every
/// ten minutes after (sooner when songs are queued by hand); a minute's
/// pause after an error.
pub fn spawn_lrclib(pool: PgPool, lr: Arc<Lrclib>) {
    note(|s| {
        s.on = true;
        s.url = lr.base.clone();
    });
    tokio::spawn(async move {
        loop {
            match lookup_next(&pool, &lr).await {
                Ok(true) => {}
                Ok(false) => {
                    tokio::select! {
                        () = tokio::time::sleep(Duration::from_secs(600)) => {}
                        () = lr.wake.notified() => {}
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %format!("{e:#}"), "LRCLIB lookup");
                    tokio::time::sleep(Duration::from_secs(60)).await;
                }
            }
        }
    });
}
