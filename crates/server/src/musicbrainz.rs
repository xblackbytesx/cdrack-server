//! Which MusicBrainz artist each of a library's artists is (phase 6 step 1,
//! decisions 92 to 95).
//!
//! Every artist and album artist of a library gets a row in
//! `artist_matches`. One whose files carry an id is `files`. The others are
//! looked up at MusicBrainz by a background job (only with
//! `CDRACK_MUSICBRAINZ=on`): a name that matches exactly one MusicBrainz
//! artist, with at least one of our albums among its release groups, is
//! `certain`; anything else goes to the owner (`review`) with the
//! candidates, or is `not_found`. The owner picks (`owner`) or says none of
//! these (`none`). Confirmed ids reach the tracks only as ordinary edits:
//! `stage` puts them into the owner's draft; Apply and "Write to files" do
//! the rest.
//!
//! MusicBrainz is asked politely: one request a second, a user agent naming
//! CDRack and its source, answers cached in `mb_cache`. A busy answer
//! (503, which MusicBrainz gives everyone when it sheds load) is asked
//! again after a growing wait (decision 98). Only artist names
//! and the release groups of candidates are asked for; our album titles are
//! compared here.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use cdrack_core::normalize::fold;
use cdrack_core::overlay::{Field, FieldEdit, Value};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

/// The spacing between two requests (MusicBrainz asks for at most one a
/// second).
pub const SPACING: Duration = Duration::from_secs(1);

/// How long a cached answer is used.
const CACHE_DAYS: i32 = 30;

/// MusicBrainz as the server talks to it.
pub struct MusicBrainz {
    client: reqwest::Client,
    base: String,
    spacing: Duration,
    last: tokio::sync::Mutex<Option<Instant>>,
    wake: tokio::sync::Notify,
}

impl MusicBrainz {
    pub fn new(base: &str, spacing: Duration) -> Result<Arc<Self>> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .user_agent(format!("CDRack/{} ( {} )", env!("CARGO_PKG_VERSION"), crate::web::SOURCE_URL))
            .timeout(Duration::from_secs(20))
            .build()
            .context("building the HTTP client")?;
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

    /// Wake the job (artists were queued).
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// GET a `/ws/2` path as JSON, from the cache when it is fresh.
    async fn get(&self, pool: &PgPool, path: &str, query: &[(&str, String)]) -> Result<serde_json::Value> {
        let url = reqwest::Url::parse_with_params(&format!("{}/ws/2/{path}", self.base), query)
            .context("the MusicBrainz address")?;
        let key = url.to_string();
        let cached: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT answer FROM mb_cache WHERE url = $1 AND fetched_at > now() - make_interval(days => $2)",
        )
        .bind(&key)
        .bind(CACHE_DAYS)
        .fetch_optional(pool)
        .await?;
        if let Some(a) = cached {
            return Ok(a);
        }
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
            let sent = self.client.get(url.clone()).header("accept", "application/json").send().await;
            *last = Some(Instant::now());
            let resp = sent.context("asking MusicBrainz")?;
            tries += 1;
            match busy_wait(&resp, tries, self.spacing) {
                Some(wait) => tokio::time::sleep(wait).await,
                None => break resp,
            }
        };
        drop(last);
        let status = resp.status();
        let answer: serde_json::Value = if status.is_success() {
            resp.json().await.context("MusicBrainz's answer")?
        } else if status == reqwest::StatusCode::NOT_FOUND {
            serde_json::json!({})
        } else {
            anyhow::bail!("MusicBrainz answered {status}");
        };
        sqlx::query(
            "INSERT INTO mb_cache (url, answer) VALUES ($1, $2) \
             ON CONFLICT (url) DO UPDATE SET answer = EXCLUDED.answer, fetched_at = now()",
        )
        .bind(&key)
        .bind(&answer)
        .execute(pool)
        .await?;
        Ok(answer)
    }
}

/// How often a busy answer is asked again before the lookup fails.
pub const BUSY_TRIES: u32 = 6;

/// A busy answer (503 or 429) worth asking again: how long to wait first.
/// MusicBrainz sheds load with a 503 and `Retry-After` when its servers are
/// busy for everyone (`x-ratelimit-zone: global`); the wait is the larger
/// of that and a doubling of the spacing (2, 4, 8, 16, 32 s at one a
/// second), at most a minute. `None`: not busy, or out of tries.
pub fn busy_wait(resp: &reqwest::Response, tries: u32, spacing: Duration) -> Option<Duration> {
    let s = resp.status();
    if !(s == reqwest::StatusCode::SERVICE_UNAVAILABLE || s == reqwest::StatusCode::TOO_MANY_REQUESTS)
        || tries >= BUSY_TRIES
    {
        return None;
    }
    let asked = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or_default();
    Some(asked.max(spacing * 2u32.pow(tries)).min(Duration::from_secs(60)))
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct MbArtist {
    id: String,
    name: String,
    disambiguation: Option<String>,
    country: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(rename = "life-span")]
    life_span: Option<LifeSpan>,
    aliases: Vec<Alias>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct LifeSpan {
    begin: Option<String>,
    end: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Alias {
    name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct ReleaseGroup {
    title: String,
}

/// One candidate for the owner (stored in `artist_matches.candidates`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub mbid: String,
    pub name: String,
    pub disambiguation: Option<String>,
    pub country: Option<String>,
    pub kind: Option<String>,
    /// `1990 to 2004`, `1990`, or empty.
    pub years: String,
    /// The name is ours (case and accents aside, or an alias).
    pub exact: bool,
    /// Our album titles found among its release groups.
    pub common: Vec<String>,
    /// Its release groups were looked at (only the first few candidates).
    pub checked: bool,
}

/// How a title compares: folded, without a trailing `(...)` or `[...]`
/// (`Rec (Remastered 2011)` is `Rec`).
pub fn title_key(s: &str) -> String {
    let f = fold(s);
    let cut = f.find(" (").into_iter().chain(f.find(" [")).min().unwrap_or(f.len());
    f[..cut].trim().to_string()
}

/// A MusicBrainz id from what the owner typed: the id, or an artist link.
pub fn parse_mbid(input: &str) -> Option<String> {
    let s = input.trim().trim_end_matches('/');
    let id = s.rsplit('/').next().unwrap_or(s).to_ascii_lowercase();
    let ok = id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        });
    ok.then_some(id)
}

/// Lucene's special characters escaped inside a quoted phrase.
fn phrase(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// How many candidates get their release groups looked at.
const CHECKED: usize = 3;

/// Look one artist up: the candidates, best first, and the certain match
/// if there is one (decision 93).
async fn look_up(
    pool: &PgPool,
    mb: &MusicBrainz,
    name: &str,
    ours: &[String],
) -> Result<(Vec<Candidate>, Option<String>)> {
    let q = format!("artist:{} OR alias:{}", phrase(name), phrase(name));
    let found = mb.get(pool, "artist", &[("query", q), ("limit", "10".into()), ("fmt", "json".into())]).await?;
    let artists: Vec<MbArtist> =
        serde_json::from_value(found.get("artists").cloned().unwrap_or_default()).context("MusicBrainz's artists")?;
    let key = fold(name);
    let mut cands: Vec<Candidate> = artists
        .into_iter()
        .filter(|a| !a.id.is_empty())
        .map(|a| {
            let exact = fold(&a.name) == key || a.aliases.iter().any(|x| fold(&x.name) == key);
            let years = match a.life_span.as_ref().map(|l| (l.begin.as_deref(), l.end.as_deref())) {
                Some((Some(b), Some(e))) => format!("{} to {}", &b[..b.len().min(4)], &e[..e.len().min(4)]),
                Some((Some(b), None)) => b[..b.len().min(4)].to_string(),
                _ => String::new(),
            };
            Candidate {
                mbid: a.id.to_ascii_lowercase(),
                name: a.name,
                disambiguation: a.disambiguation.filter(|d| !d.is_empty()),
                country: a.country,
                kind: a.kind,
                years,
                exact,
                common: Vec::new(),
                checked: false,
            }
        })
        .collect();
    // Exact names first (MusicBrainz's own order after that).
    cands.sort_by_key(|c| !c.exact);
    let ours: Vec<(String, &String)> = ours.iter().map(|t| (title_key(t), t)).collect();
    for c in cands.iter_mut().take(CHECKED) {
        let groups = mb
            .get(pool, "release-group", &[("artist", c.mbid.clone()), ("limit", "100".into()), ("fmt", "json".into())])
            .await?;
        let groups: Vec<ReleaseGroup> =
            serde_json::from_value(groups.get("release-groups").cloned().unwrap_or_default()).unwrap_or_default();
        let theirs: Vec<String> = groups.iter().map(|g| title_key(&g.title)).collect();
        c.common =
            ours.iter().filter(|(k, _)| !k.is_empty() && theirs.contains(k)).map(|(_, t)| (*t).clone()).collect();
        c.common.dedup();
        c.checked = true;
    }
    // Then the ones that share our albums.
    cands.sort_by_key(|c| (!c.exact, std::cmp::Reverse(c.common.len())));
    let exact: Vec<&Candidate> = cands.iter().filter(|c| c.exact).collect();
    let certain = match exact.as_slice() {
        [one] if !one.common.is_empty() => Some(one.mbid.clone()),
        _ => None,
    };
    Ok((cands, certain))
}

/// After the owner's draft lost changes (discarded, a change removed) or an
/// applied changeset is reverted, the ids and names staged from the Artists
/// tab may no longer be in any draft: offer them again. Artists whose files
/// carry the id are left alone (nothing to offer).
pub async fn forget_staged(conn: &mut sqlx::PgConnection, library: i64) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE artist_matches SET staged = (state = 'files'), staged_name = NULL, staged_sort = NULL \
         WHERE library_id = $1",
    )
    .bind(library)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Bring a library's rows up to date with its artists: new artists are
/// queued (or `files` when their files carry an id: nothing to stage for
/// them, so they count as staged); artists gone from the
/// library lose their row (a rename makes a new artist: its ids, once
/// applied, bring it back as `files`).
pub async fn sync(pool: &PgPool, library: i64) -> sqlx::Result<()> {
    sqlx::query(
        "WITH here AS ( \
           SELECT DISTINCT ta.artist_id FROM track_artists ta JOIN tracks t ON t.id = ta.track_id \
           WHERE t.library_id = $1 AND t.missing_since IS NULL \
           UNION SELECT DISTINCT aa.artist_id FROM album_artists aa JOIN albums a ON a.id = aa.album_id \
           WHERE a.library_id = $1) \
         INSERT INTO artist_matches (library_id, artist_id, state, mbid, staged) \
         SELECT $1, h.artist_id, CASE WHEN ar.mbid IS NOT NULL THEN 'files' ELSE 'waiting' END, ar.mbid, \
           ar.mbid IS NOT NULL \
         FROM here h JOIN artists ar ON ar.id = h.artist_id \
         ON CONFLICT (library_id, artist_id) DO UPDATE SET state = 'files', mbid = EXCLUDED.mbid, details_at = NULL, \
           staged = true, updated_at = now() \
         WHERE artist_matches.state IN ('waiting', 'not_found', 'review') AND EXCLUDED.mbid IS NOT NULL",
    )
    .bind(library)
    .execute(pool)
    .await?;
    sqlx::query(
        "DELETE FROM artist_matches m WHERE m.library_id = $1 \
         AND NOT EXISTS (SELECT 1 FROM track_artists ta JOIN tracks t ON t.id = ta.track_id \
           WHERE ta.artist_id = m.artist_id AND t.library_id = $1 AND t.missing_since IS NULL) \
         AND NOT EXISTS (SELECT 1 FROM album_artists aa JOIN albums a ON a.id = aa.album_id \
           WHERE aa.artist_id = m.artist_id AND a.library_id = $1)",
    )
    .bind(library)
    .execute(pool)
    .await?;
    Ok(())
}

/// Our album titles for an artist in a library (as album artist or on a
/// track), for the check in decision 93.
async fn our_titles(pool: &PgPool, library: i64, artist: i64) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT DISTINCT a.title FROM albums a WHERE a.library_id = $1 AND a.title IS NOT NULL AND ( \
           EXISTS (SELECT 1 FROM album_artists aa WHERE aa.album_id = a.id AND aa.artist_id = $2) \
           OR EXISTS (SELECT 1 FROM tracks t JOIN track_artists ta ON ta.track_id = t.id \
             WHERE t.album_id = a.id AND ta.artist_id = $2)) \
         ORDER BY a.title LIMIT 200",
    )
    .bind(library)
    .bind(artist)
    .fetch_all(pool)
    .await
}

/// Look up the next waiting artist. `Ok(false)`: none waits.
pub async fn match_next(pool: &PgPool, mb: &MusicBrainz) -> Result<bool> {
    let next: Option<(i64, i64, String)> = sqlx::query_as(
        "SELECT m.library_id, m.artist_id, ar.name FROM artist_matches m JOIN artists ar ON ar.id = m.artist_id \
         WHERE m.state = 'waiting' ORDER BY m.updated_at, m.artist_id LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    let Some((library, artist, name)) = next else { return Ok(false) };
    let ours = our_titles(pool, library, artist).await?;
    match look_up(pool, mb, &name, &ours).await {
        Ok((cands, certain)) => {
            let state = match (&certain, cands.is_empty()) {
                (Some(_), _) => "certain",
                (None, true) => "not_found",
                (None, false) => "review",
            };
            tracing::info!(artist, state, "MusicBrainz matched an artist");
            sqlx::query(
                "UPDATE artist_matches SET state = $3, mbid = $4, candidates = $5, error = NULL, staged = false, \
                 details_at = NULL, mb_name = NULL, mb_sort = NULL, staged_name = NULL, staged_sort = NULL, \
                 updated_at = now() WHERE library_id = $1 AND artist_id = $2 AND state = 'waiting'",
            )
            .bind(library)
            .bind(artist)
            .bind(state)
            .bind(certain)
            .bind(sqlx::types::Json(&cands))
            .execute(pool)
            .await?;
            Ok(true)
        }
        Err(e) => {
            // Kept waiting, behind the others; the job pauses.
            sqlx::query(
                "UPDATE artist_matches SET error = $3, updated_at = now() WHERE library_id = $1 AND artist_id = $2",
            )
            .bind(library)
            .bind(artist)
            .bind(format!("{e:#}"))
            .execute(pool)
            .await?;
            Err(e)
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Details {
    name: Option<String>,
    #[serde(rename = "sort-name")]
    sort_name: Option<String>,
}

/// Fetch MusicBrainz's name and sort name for the next matched artist
/// without them (step 2, decision 96). `Ok(false)`: none left.
pub async fn details_next(pool: &PgPool, mb: &MusicBrainz) -> Result<bool> {
    let next: Option<(i64, i64, String)> = sqlx::query_as(
        "SELECT library_id, artist_id, mbid FROM artist_matches \
         WHERE state IN ('files', 'certain', 'owner') AND mbid IS NOT NULL AND details_at IS NULL \
         ORDER BY updated_at, artist_id LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    let Some((library, artist, mbid)) = next else { return Ok(false) };
    let found = mb.get(pool, &format!("artist/{mbid}"), &[("fmt", "json".into())]).await?;
    let d: Details = serde_json::from_value(found).unwrap_or_default();
    let clean = |s: Option<String>| s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    sqlx::query(
        "UPDATE artist_matches SET mb_name = $4, mb_sort = $5, details_at = now() \
         WHERE library_id = $1 AND artist_id = $2 AND mbid = $3",
    )
    .bind(library)
    .bind(artist)
    .bind(&mbid)
    .bind(clean(d.name))
    .bind(clean(d.sort_name))
    .execute(pool)
    .await?;
    Ok(true)
}

/// The job: every library's rows kept in step, then one artist at a time;
/// a look every ten minutes when nothing waits (sooner when woken); a
/// minute's pause after an error.
pub fn spawn(pool: PgPool, mb: Arc<MusicBrainz>) {
    tokio::spawn(async move {
        loop {
            let libs: Vec<i64> =
                sqlx::query_scalar("SELECT id FROM libraries").fetch_all(&pool).await.unwrap_or_default();
            for l in libs {
                if let Err(e) = sync(&pool, l).await {
                    tracing::warn!(error = %e, "artist matching: keeping up with the library");
                }
            }
            loop {
                let next = match match_next(&pool, &mb).await {
                    Ok(false) => details_next(&pool, &mb).await,
                    other => other,
                };
                match next {
                    Ok(true) => continue,
                    Ok(false) => {
                        tokio::select! {
                            () = tokio::time::sleep(Duration::from_secs(600)) => {}
                            () = mb.wake.notified() => {}
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %format!("{e:#}"), "MusicBrainz lookup");
                        tokio::time::sleep(Duration::from_secs(60)).await;
                    }
                }
                break;
            }
        }
    });
}

// ---------------------------------------------------------------------------
// The owner's decisions.

#[derive(Debug, thiserror::Error)]
pub enum MatchError {
    #[error("No such artist in a library you own.")]
    NotFound,
    #[error("That is not a MusicBrainz artist id or link.")]
    BadId,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    Changeset(#[from] crate::changesets::ChangesetError),
}

async fn owned(pool: &PgPool, user: i64, library: i64, artist: i64) -> Result<(), MatchError> {
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM artist_matches m JOIN libraries l ON l.id = m.library_id \
         WHERE m.library_id = $1 AND m.artist_id = $2 AND l.owner_id = $3)",
    )
    .bind(library)
    .bind(artist)
    .bind(user)
    .fetch_one(pool)
    .await?;
    if ok { Ok(()) } else { Err(MatchError::NotFound) }
}

/// The owner's pick: an id (typed, or one of the candidates), or none.
pub async fn decide(pool: &PgPool, user: i64, library: i64, artist: i64, pick: Option<&str>) -> Result<(), MatchError> {
    owned(pool, user, library, artist).await?;
    let (state, mbid) = match pick {
        Some(p) => ("owner", Some(parse_mbid(p).ok_or(MatchError::BadId)?)),
        None => ("none", None),
    };
    sqlx::query(
        "UPDATE artist_matches SET state = $3, mbid = $4, decided_by = $5, staged = false, details_at = NULL, \
         mb_name = NULL, mb_sort = NULL, staged_name = NULL, staged_sort = NULL, updated_at = now() \
         WHERE library_id = $1 AND artist_id = $2",
    )
    .bind(library)
    .bind(artist)
    .bind(state)
    .bind(mbid)
    .bind(user)
    .execute(pool)
    .await?;
    Ok(())
}

/// Look an artist up again (its decision goes).
pub async fn again(
    pool: &PgPool,
    mb: Option<&MusicBrainz>,
    user: i64,
    library: i64,
    artist: i64,
) -> Result<(), MatchError> {
    owned(pool, user, library, artist).await?;
    sqlx::query(
        "UPDATE artist_matches SET state = 'waiting', mbid = NULL, candidates = NULL, decided_by = NULL, \
         staged = false, error = NULL, details_at = NULL, mb_name = NULL, mb_sort = NULL, staged_name = NULL, \
         staged_sort = NULL, updated_at = now() WHERE library_id = $1 AND artist_id = $2",
    )
    .bind(library)
    .bind(artist)
    .execute(pool)
    .await?;
    if let Some(mb) = mb {
        mb.wake();
    }
    Ok(())
}

/// What staging did.
#[derive(Debug, Clone, Default)]
pub struct Staged {
    pub draft: Option<i64>,
    /// Changes staged (a track's artist ids, or its album artist ids).
    pub changes: usize,
    /// Tracks left out: an artist on them has no id yet.
    pub incomplete: usize,
}

/// Stage the confirmed ids into the owner's draft (decision 94): for each
/// present track whose artists (and album artists) all have an id, the id
/// lists in the order of the names. Changes the tracks already carry drop
/// out (`changesets::stage`).
pub async fn stage(pool: &PgPool, user: i64, library: i64) -> Result<Staged, MatchError> {
    crate::issues::owned(pool, user, library).await.map_err(|_| MatchError::NotFound)?;
    let ids: HashMap<i64, String> = sqlx::query_as::<_, (i64, String)>(
        "SELECT artist_id, mbid FROM artist_matches WHERE library_id = $1 \
         AND state IN ('files', 'certain', 'owner') AND mbid IS NOT NULL",
    )
    .bind(library)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();
    // Per present track: its artists and its album's artists, in order, with names.
    type Credits = (i64, Vec<i64>, Vec<String>, Vec<i64>, Vec<String>);
    let rows: Vec<Credits> = sqlx::query_as(
        "SELECT t.id, \
           coalesce((SELECT array_agg(ta.artist_id ORDER BY ta.position) FROM track_artists ta WHERE ta.track_id = t.id), '{}'), \
           coalesce((SELECT array_agg(a.name ORDER BY ta.position) FROM track_artists ta JOIN artists a ON a.id = ta.artist_id \
             WHERE ta.track_id = t.id), '{}'), \
           coalesce((SELECT array_agg(aa.artist_id ORDER BY aa.position) FROM album_artists aa WHERE aa.album_id = t.album_id), '{}'), \
           coalesce((SELECT array_agg(a.name ORDER BY aa.position) FROM album_artists aa JOIN artists a ON a.id = aa.artist_id \
             WHERE aa.album_id = t.album_id), '{}') \
         FROM tracks t WHERE t.library_id = $1 AND t.missing_since IS NULL ORDER BY t.id",
    )
    .bind(library)
    .fetch_all(pool)
    .await?;
    let track_ids: Vec<i64> = rows.iter().map(|r| r.0).collect();
    let tagged = crate::changesets::tagged(pool, library, &track_ids).await?;
    let mut changes: Vec<(i64, Field, FieldEdit)> = Vec::new();
    let mut incomplete = 0;
    // The ids for these names, when the track's own list is exactly these names.
    let list = |names_here: &[String], artists: &[i64], names: &[String]| -> Option<Option<Vec<String>>> {
        if names_here.is_empty() || names_here.len() != names.len() {
            return None;
        }
        if names_here.iter().zip(names).any(|(a, b)| fold(a) != fold(b)) {
            return None;
        }
        Some(artists.iter().map(|a| ids.get(a).cloned()).collect::<Option<Vec<String>>>())
    };
    for (track, artists, names, album_artists, album_names) in rows {
        let Some(t) = tagged.get(&track) else { continue };
        let mut short = false;
        for (field, here, who, who_names) in [
            (Field::ArtistIds, &t.artists, &artists, &names),
            (Field::AlbumArtistIds, &t.album_artists, &album_artists, &album_names),
        ] {
            match list(here, who, who_names) {
                Some(Some(l)) => changes.push((track, field, FieldEdit::Set(Value::List(l)))),
                Some(None) => short = true,
                None => {}
            }
        }
        if short {
            incomplete += 1;
        }
    }
    let mut staged = Staged { incomplete, ..Default::default() };
    if !changes.is_empty() {
        let draft = crate::editor::open_draft(pool, user, library).await?;
        for chunk in changes.chunks(1000) {
            staged.changes += crate::changesets::stage(pool, user, draft, chunk).await?;
        }
        staged.draft = Some(draft);
    }
    sqlx::query(
        "UPDATE artist_matches SET staged = true WHERE library_id = $1 AND state IN ('files', 'certain', 'owner')",
    )
    .bind(library)
    .execute(pool)
    .await?;
    Ok(staged)
}

// ---------------------------------------------------------------------------
// What the Artists tab shows.

#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct Counts {
    pub artists: i64,
    pub files: i64,
    pub certain: i64,
    pub owner: i64,
    pub review: i64,
    pub none: i64,
    pub not_found: i64,
    pub waiting: i64,
    /// Matched since the last staging.
    pub unstaged: i64,
    /// Names or sort names that differ from MusicBrainz's (step 2).
    pub diffs: i64,
    /// The last failed lookup in the last quarter hour (MusicBrainz busy,
    /// or not reachable): the job keeps trying.
    pub last_error: Option<String>,
}

pub async fn counts(pool: &PgPool, library: i64) -> sqlx::Result<Counts> {
    sqlx::query_as(&format!(
        "SELECT count(*) AS artists, \
           count(*) FILTER (WHERE state = 'files') AS files, \
           count(*) FILTER (WHERE state = 'certain') AS certain, \
           count(*) FILTER (WHERE state = 'owner') AS owner, \
           count(*) FILTER (WHERE state = 'review') AS review, \
           count(*) FILTER (WHERE state = 'none') AS none, \
           count(*) FILTER (WHERE state = 'not_found') AS not_found, \
           count(*) FILTER (WHERE state = 'waiting') AS waiting, \
           count(*) FILTER (WHERE state IN ('certain', 'owner', 'files') AND NOT staged) AS unstaged, \
           count(*) FILTER (WHERE {DIFFERS}) AS diffs, \
           (SELECT e.error FROM artist_matches e WHERE e.library_id = $1 AND e.state = 'waiting' \
             AND e.error IS NOT NULL AND e.updated_at > now() - interval '15 minutes' \
             ORDER BY e.updated_at DESC LIMIT 1) AS last_error \
         FROM artist_matches m JOIN artists ar ON ar.id = m.artist_id WHERE m.library_id = $1",
    ))
    .bind(library)
    .fetch_one(pool)
    .await
}

/// Our name differs from MusicBrainz's (any difference: case and accents
/// are the usual fixes), and the owner has not kept ours for that name.
const NAME_DIFFERS: &str =
    "(m.mb_name IS NOT NULL AND ar.name <> m.mb_name AND m.kept_name IS DISTINCT FROM m.mb_name)";
/// Our sort name differs from MusicBrainz's; no sort name of ours is fine
/// when MusicBrainz sorts by the name itself.
const SORT_DIFFERS: &str = "(m.mb_sort IS NOT NULL AND coalesce(ar.sort_name, ar.name) <> m.mb_sort \
    AND NOT (ar.sort_name IS NULL AND m.mb_sort = m.mb_name) AND m.kept_sort IS DISTINCT FROM m.mb_sort)";
/// Either, for a matched artist.
const DIFFERS: &str = "(m.state IN ('files', 'certain', 'owner') AND ((m.mb_name IS NOT NULL \
    AND ar.name <> m.mb_name AND m.kept_name IS DISTINCT FROM m.mb_name) OR (m.mb_sort IS NOT NULL \
    AND coalesce(ar.sort_name, ar.name) <> m.mb_sort AND NOT (ar.sort_name IS NULL AND m.mb_sort = m.mb_name) \
    AND m.kept_sort IS DISTINCT FROM m.mb_sort)))";

/// One artist whose name or sort name differs from MusicBrainz's.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Diff {
    pub artist: i64,
    pub name: String,
    pub sort: Option<String>,
    pub mbid: String,
    pub mb_name: Option<String>,
    pub mb_sort: Option<String>,
    pub name_differs: bool,
    pub sort_differs: bool,
    /// MusicBrainz's name (or sort name) is staged in the owner's draft.
    pub name_staged: bool,
    pub sort_staged: bool,
}

/// The differences, by name, 25 a page; and how many.
pub async fn diffs(pool: &PgPool, library: i64, page: i64) -> sqlx::Result<(Vec<Diff>, i64)> {
    let total: i64 = sqlx::query_scalar(&format!(
        "SELECT count(*) FROM artist_matches m JOIN artists ar ON ar.id = m.artist_id \
         WHERE m.library_id = $1 AND {DIFFERS}"
    ))
    .bind(library)
    .fetch_one(pool)
    .await?;
    let rows = sqlx::query_as(&format!(
        "SELECT m.artist_id AS artist, ar.name, ar.sort_name AS sort, m.mbid, m.mb_name, m.mb_sort, \
           {NAME_DIFFERS} AS name_differs, {SORT_DIFFERS} AS sort_differs, \
           coalesce(m.staged_name = m.mb_name, false) AS name_staged, \
           coalesce(m.staged_sort = m.mb_sort, false) AS sort_staged \
         FROM artist_matches m JOIN artists ar ON ar.id = m.artist_id \
         WHERE m.library_id = $1 AND {DIFFERS} ORDER BY ar.sort_key, ar.name, m.artist_id LIMIT $2 OFFSET $3"
    ))
    .bind(library)
    .bind(PAGE)
    .bind((page.max(1) - 1) * PAGE)
    .fetch_all(pool)
    .await?;
    Ok((rows, total))
}

/// Which part of an artist's credit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Name,
    Sort,
}

/// "Keep ours": the suggestion goes until MusicBrainz says something else.
pub async fn keep(pool: &PgPool, user: i64, library: i64, artist: i64, part: Part) -> Result<(), MatchError> {
    owned(pool, user, library, artist).await?;
    let sql = match part {
        Part::Name => "UPDATE artist_matches SET kept_name = mb_name WHERE library_id = $1 AND artist_id = $2",
        Part::Sort => "UPDATE artist_matches SET kept_sort = mb_sort WHERE library_id = $1 AND artist_id = $2",
    };
    sqlx::query(sql).bind(library).bind(artist).execute(pool).await?;
    Ok(())
}

/// "Use MusicBrainz's": stage the name (in place of ours, at its position
/// in each track's artists and album artists) or the sort name (on tracks
/// where the artist is the only artist, or the only album artist) into the
/// owner's draft. Returns the draft and how many changes went in.
pub async fn use_theirs(
    pool: &PgPool,
    user: i64,
    library: i64,
    artist: i64,
    part: Part,
) -> Result<(Option<i64>, usize), MatchError> {
    owned(pool, user, library, artist).await?;
    let (ours, mb_name, mb_sort): (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT ar.name, m.mb_name, m.mb_sort FROM artist_matches m JOIN artists ar ON ar.id = m.artist_id \
         WHERE m.library_id = $1 AND m.artist_id = $2",
    )
    .bind(library)
    .bind(artist)
    .fetch_one(pool)
    .await?;
    let theirs = match part {
        Part::Name => mb_name,
        Part::Sort => mb_sort,
    };
    let Some(theirs) = theirs else { return Ok((None, 0)) };
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT t.id FROM tracks t WHERE t.library_id = $1 AND t.missing_since IS NULL AND ( \
           EXISTS (SELECT 1 FROM track_artists ta WHERE ta.track_id = t.id AND ta.artist_id = $2) \
           OR EXISTS (SELECT 1 FROM album_artists aa WHERE aa.album_id = t.album_id AND aa.artist_id = $2)) \
         ORDER BY t.id",
    )
    .bind(library)
    .bind(artist)
    .fetch_all(pool)
    .await?;
    let tagged = crate::changesets::tagged(pool, library, &ids).await?;
    let key = fold(&ours);
    let mut changes: Vec<(i64, Field, FieldEdit)> = Vec::new();
    for id in &ids {
        let Some(t) = tagged.get(id) else { continue };
        for (names, list_field, sort_field) in [
            (&t.artists, Field::Artists, Field::SortArtist),
            (&t.album_artists, Field::AlbumArtists, Field::SortAlbumArtist),
        ] {
            if !names.iter().any(|n| fold(n) == key) {
                continue;
            }
            match part {
                Part::Name => {
                    let renamed: Vec<String> =
                        names.iter().map(|n| if fold(n) == key { theirs.clone() } else { n.clone() }).collect();
                    changes.push((*id, list_field, FieldEdit::Set(Value::List(renamed))));
                }
                Part::Sort if names.len() == 1 => {
                    changes.push((*id, sort_field, FieldEdit::Set(Value::Text(theirs.clone()))));
                }
                Part::Sort => {}
            }
        }
    }
    let mut out = (None, 0);
    if !changes.is_empty() {
        let draft = crate::editor::open_draft(pool, user, library).await?;
        for chunk in changes.chunks(1000) {
            out.1 += crate::changesets::stage(pool, user, draft, chunk).await?;
        }
        out.0 = Some(draft);
    }
    let sql = match part {
        Part::Name => "UPDATE artist_matches SET staged_name = mb_name WHERE library_id = $1 AND artist_id = $2",
        Part::Sort => "UPDATE artist_matches SET staged_sort = mb_sort WHERE library_id = $1 AND artist_id = $2",
    };
    sqlx::query(sql).bind(library).bind(artist).execute(pool).await?;
    Ok(out)
}

/// One artist on the tab.
#[derive(Debug, Clone)]
pub struct Row {
    pub artist: i64,
    pub name: String,
    pub state: String,
    pub mbid: Option<String>,
    pub candidates: Vec<Candidate>,
    pub error: Option<String>,
    /// A few of our album titles.
    pub albums: Vec<String>,
}

/// Artists in some states, by name, 25 a page; and how many.
pub async fn rows(pool: &PgPool, library: i64, states: &[&str], page: i64) -> sqlx::Result<(Vec<Row>, i64)> {
    let states: Vec<String> = states.iter().map(|s| s.to_string()).collect();
    let total: i64 =
        sqlx::query_scalar("SELECT count(*) FROM artist_matches WHERE library_id = $1 AND state = ANY($2)")
            .bind(library)
            .bind(&states)
            .fetch_one(pool)
            .await?;
    type R = (i64, String, String, Option<String>, Option<sqlx::types::Json<Vec<Candidate>>>, Option<String>);
    let raw: Vec<R> = sqlx::query_as(
        "SELECT m.artist_id, ar.name, m.state, m.mbid, m.candidates, m.error FROM artist_matches m \
         JOIN artists ar ON ar.id = m.artist_id WHERE m.library_id = $1 AND m.state = ANY($2) \
         ORDER BY ar.sort_key, ar.name, m.artist_id LIMIT $3 OFFSET $4",
    )
    .bind(library)
    .bind(&states)
    .bind(PAGE)
    .bind((page.max(1) - 1) * PAGE)
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(raw.len());
    for (artist, name, state, mbid, candidates, error) in raw {
        let mut albums = our_titles(pool, library, artist).await?;
        albums.truncate(4);
        out.push(Row {
            artist,
            name,
            state,
            mbid,
            candidates: candidates.map(|c| c.0).unwrap_or_default(),
            error,
            albums,
        });
    }
    Ok((out, total))
}

/// Artists per page on the tab.
pub const PAGE: i64 = 25;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_and_ids() {
        assert_eq!(title_key("Rec (Remastered 2011)"), title_key("rec"));
        assert_eq!(title_key("Déjà Vu [Deluxe]"), title_key("Deja vu"));
        let id = "5b11f4ce-a62d-471e-81fc-a69a8278c7da";
        assert_eq!(parse_mbid(id).as_deref(), Some(id));
        assert_eq!(parse_mbid(&format!("https://musicbrainz.org/artist/{}/", id.to_uppercase())).as_deref(), Some(id));
        assert_eq!(parse_mbid("not an id"), None);
        assert_eq!(phrase("A \"B\""), "\"A \\\"B\\\"\"");
    }
}
