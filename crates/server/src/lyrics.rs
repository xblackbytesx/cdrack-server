//! Lyrics (decision 11, phase 2 step 7): which lyrics a track shows, the
//! owner's replacement, and LRCLIB lookups.
//!
//! What a track shows, first that has text: the owner's replacement (or
//! nothing, when the owner removed them); synced local lyrics (embedded, or
//! an `.lrc` file beside the audio); plain local lyrics; LRCLIB's. Nothing
//! is written to files.
//!
//! LRCLIB only runs when the operator turns it on (`CDRACK_LRCLIB=on`): it
//! sends a track's artist, title, album and duration to lrclib.net. One
//! request a second, a plain `CDRack/<version>` user agent; answers and "not
//! found" are kept, "not found" asked again after 30 days.

use std::time::Duration;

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
    let local: Vec<(&'static str, String)> = [("embedded", embedded), ("sidecar", get("sidecar").flatten())]
        .into_iter()
        .filter_map(|(s, t)| t.filter(|t| !t.trim().is_empty()).map(|t| (s, t)))
        .collect();
    let parsed: Vec<(&'static str, Parsed, String)> =
        local.into_iter().map(|(s, t)| (s, lyrics::parse(&t), t)).filter(|(_, p, _)| !p.lines.is_empty()).collect();
    if let Some((s, p, t)) = parsed.iter().find(|(_, p, _)| p.synced).or_else(|| parsed.first()) {
        return Ok(Some(Shown { source: s, parsed: p.clone(), raw: t.clone() }));
    }
    Ok(get("lrclib").flatten().map(|t| Shown { source: "lrclib", parsed: lyrics::parse(&t), raw: t }))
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
// LRCLIB.

/// An HTTP client with rustls on ring (installed once per process).
pub fn client() -> Result<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .user_agent(format!("CDRack/{}", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(20))
        .build()
        .context("building the HTTP client")
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Answer {
    synced_lyrics: Option<String>,
    plain_lyrics: Option<String>,
}

/// One track to look up: id, artist, title, album, duration in seconds.
type Wanted = (i64, String, String, Option<String>, i64);

/// The next track LRCLIB should be asked about: present, with a title,
/// artist and length, no lyrics of its own (tags, sidecar, owner), and not
/// asked yet (or not found more than 30 days ago).
async fn next_wanted(pool: &PgPool) -> sqlx::Result<Option<Wanted>> {
    sqlx::query_as(
        "SELECT t.id, t.artist, t.title, t.album, (t.duration_ms + 500) / 1000 FROM tracks t \
         WHERE t.missing_since IS NULL AND t.lyrics IS NULL AND t.title IS NOT NULL AND t.artist IS NOT NULL \
           AND t.duration_ms IS NOT NULL \
           AND NOT EXISTS (SELECT 1 FROM lyrics l WHERE l.track_id = t.id AND (l.source IN ('sidecar', 'owner') \
             OR (l.source = 'lrclib' AND (l.text IS NOT NULL OR l.retry_after > now())))) \
         ORDER BY t.id LIMIT 1",
    )
    .fetch_optional(pool)
    .await
}

/// Ask LRCLIB about the next track. `Ok(false)`: nothing left to ask.
pub async fn lookup_next(pool: &PgPool, client: &reqwest::Client, base: &str) -> Result<bool> {
    let Some((id, artist, title, album, seconds)) = next_wanted(pool).await? else { return Ok(false) };
    let mut q: Vec<(&str, String)> =
        vec![("artist_name", artist), ("track_name", title), ("duration", seconds.to_string())];
    if let Some(a) = album {
        q.push(("album_name", a));
    }
    let url = reqwest::Url::parse_with_params(&format!("{}/api/get", base.trim_end_matches('/')), &q)
        .context("the LRCLIB address")?;
    let resp = client.get(url).send().await?;
    let text = match resp.status() {
        s if s.is_success() => {
            let a: Answer = resp.json().await.context("LRCLIB's answer")?;
            a.synced_lyrics.or(a.plain_lyrics).filter(|t| !t.trim().is_empty())
        }
        reqwest::StatusCode::NOT_FOUND => None,
        s => anyhow::bail!("LRCLIB answered {s}"),
    };
    let text: Option<String> = text.map(|t| t.chars().take(MAX_TEXT / 4).collect());
    sqlx::query(
        "INSERT INTO lyrics (track_id, source, text, retry_after) \
         VALUES ($1, 'lrclib', $2, CASE WHEN $2::text IS NULL THEN now() + interval '30 days' END) \
         ON CONFLICT (track_id, source) DO UPDATE SET text = EXCLUDED.text, retry_after = EXCLUDED.retry_after, \
           updated_at = now()",
    )
    .bind(id)
    .bind(text)
    .execute(pool)
    .await?;
    Ok(true)
}

/// The lookup loop: one request a second while there is work, a look every
/// ten minutes after; a minute's pause after an error.
pub fn spawn_lrclib(pool: PgPool, base: String) -> Result<()> {
    let client = client()?;
    tokio::spawn(async move {
        loop {
            let wait = match lookup_next(&pool, &client, &base).await {
                Ok(true) => Duration::from_secs(1),
                Ok(false) => Duration::from_secs(600),
                Err(e) => {
                    tracing::warn!(error = %format!("{e:#}"), "LRCLIB lookup");
                    Duration::from_secs(60)
                }
            };
            tokio::time::sleep(wait).await;
        }
    });
    Ok(())
}
