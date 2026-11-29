//! Recommendations (phase 6 step 4, decision 97).
//!
//! Similar artists come from ListenBrainz (its labs similar-artists data,
//! no key), by MusicBrainz artist id: the ids step 1 matched or the files
//! carry. A background job fetches each id's list once every 30 days, one
//! request a second; a failed refresh keeps the last good list.
//!
//! What a person sees: seeds are the artists they played most in the last
//! 90 days. "Because you play X" shows albums we own (in libraries they may
//! read) by artists similar to X, the ones they have not played lately
//! first. "Not in your library", only for those who turned it on, lists
//! similar artists no readable library has, never playable.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Serialize;
use sqlx::PgPool;

use crate::browse::AlbumCard;

/// ListenBrainz's similarity algorithm (the labs viewer's choices; this one
/// covers the most years of listening). One place to change it.
pub const ALGORITHM: &str =
    "session_based_days_7500_session_300_contribution_5_threshold_10_limit_100_filter_True_skip_30";

/// At most one request a second.
pub const SPACING: Duration = Duration::from_secs(1);

/// How many similar artists are kept per id.
const KEEP: usize = 50;

/// Matched states (decision 93).
const MATCHED: &str = "('files', 'certain', 'owner')";

pub struct ListenBrainz {
    client: reqwest::Client,
    base: String,
    spacing: Duration,
    last: tokio::sync::Mutex<Option<Instant>>,
}

impl ListenBrainz {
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
        }))
    }

    async fn similar(&self, mbid: &str) -> Result<Vec<Similar>> {
        let url = reqwest::Url::parse_with_params(
            &format!("{}/similar-artists/json", self.base),
            &[("artist_mbids", mbid), ("algorithm", ALGORITHM)],
        )
        .context("the ListenBrainz address")?;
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
            let resp = sent.context("asking ListenBrainz")?;
            tries += 1;
            match crate::musicbrainz::busy_wait(&resp, tries, self.spacing) {
                Some(wait) => tokio::time::sleep(wait).await,
                None => break resp,
            }
        };
        drop(last);
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        anyhow::ensure!(status.is_success(), "ListenBrainz answered {status}");
        resp.json().await.context("ListenBrainz's answer")
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
struct Similar {
    artist_mbid: String,
    name: String,
    #[serde(default)]
    comment: Option<String>,
    #[serde(default)]
    score: i64,
}

/// Fetch the next id whose list is missing or older than 30 days (a failed
/// one is tried again after a day). `Ok(false)`: nothing to do.
pub async fn fetch_next(pool: &PgPool, lb: &ListenBrainz) -> Result<bool> {
    let next: Option<String> = sqlx::query_scalar(&format!(
        "SELECT DISTINCT m.mbid FROM artist_matches m WHERE m.state IN {MATCHED} AND m.mbid IS NOT NULL \
         AND NOT EXISTS (SELECT 1 FROM similar_fetched f WHERE f.mbid = m.mbid AND ( \
           (f.error IS NULL AND f.fetched_at > now() - interval '30 days') \
           OR (f.error IS NOT NULL AND f.fetched_at > now() - interval '1 day'))) \
         ORDER BY m.mbid LIMIT 1"
    ))
    .fetch_optional(pool)
    .await?;
    let Some(mbid) = next else { return Ok(false) };
    match lb.similar(&mbid).await {
        Ok(found) => {
            let mut tx = pool.begin().await?;
            sqlx::query("DELETE FROM similar_artists WHERE mbid = $1").bind(&mbid).execute(&mut *tx).await?;
            let mut kept = 0;
            for s in found.iter().filter(|s| s.artist_mbid != mbid && !s.name.trim().is_empty()) {
                if kept == KEEP {
                    break;
                }
                sqlx::query(
                    "INSERT INTO similar_artists (mbid, similar_mbid, name, comment, score) VALUES ($1, $2, $3, $4, $5) \
                     ON CONFLICT DO NOTHING",
                )
                .bind(&mbid)
                .bind(s.artist_mbid.to_ascii_lowercase())
                .bind(s.name.trim())
                .bind(s.comment.as_deref().map(str::trim).filter(|c| !c.is_empty()))
                .bind(s.score)
                .execute(&mut *tx)
                .await?;
                kept += 1;
            }
            sqlx::query(
                "INSERT INTO similar_fetched (mbid, fetched_at, error) VALUES ($1, now(), NULL) \
                 ON CONFLICT (mbid) DO UPDATE SET fetched_at = now(), error = NULL",
            )
            .bind(&mbid)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            tracing::info!(similar = kept, "ListenBrainz answered");
            Ok(true)
        }
        Err(e) => {
            // The last good list stays; tried again after a day.
            sqlx::query(
                "INSERT INTO similar_fetched (mbid, fetched_at, error) VALUES ($1, now(), $2) \
                 ON CONFLICT (mbid) DO UPDATE SET fetched_at = now(), error = EXCLUDED.error",
            )
            .bind(&mbid)
            .bind(format!("{e:#}"))
            .execute(pool)
            .await?;
            Err(e)
        }
    }
}

/// The job: one id at a time while there is work, a look every ten minutes
/// after, a minute's pause after an error.
pub fn spawn(pool: PgPool, lb: Arc<ListenBrainz>) {
    tokio::spawn(async move {
        loop {
            let wait = match fetch_next(&pool, &lb).await {
                Ok(true) => Duration::ZERO,
                Ok(false) => Duration::from_secs(600),
                Err(e) => {
                    tracing::warn!(error = %format!("{e:#}"), "ListenBrainz lookup");
                    Duration::from_secs(60)
                }
            };
            tokio::time::sleep(wait).await;
        }
    });
}

// ---------------------------------------------------------------------------
// What a person sees.

/// One "Because you play X" shelf.
#[derive(Debug, Clone)]
pub struct Shelf {
    /// The artist played (our name).
    pub because: String,
    pub albums: Vec<AlbumCard>,
}

/// One artist we do not have.
#[derive(Debug, Clone, Serialize)]
pub struct Outside {
    pub mbid: String,
    pub name: String,
    pub comment: Option<String>,
    /// Which of the person's artists it is like (our names).
    pub because: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Recommendations {
    pub shelves: Vec<Shelf>,
    pub outside: Vec<Outside>,
}

/// How many shelves, albums per shelf, outside artists.
const SHELVES: usize = 2;
const PER_SHELF: i64 = 10;
const OUTSIDE: i64 = 12;
/// A shelf needs this many albums to show.
const MIN_SHELF: usize = 3;

/// The person's seeds: their most played matched artists of the last 90
/// days in libraries they may read, with our name.
async fn seeds(pool: &PgPool, user: i64, libs: &[i64]) -> sqlx::Result<Vec<(String, String)>> {
    sqlx::query_as(&format!(
        "WITH mine AS (SELECT ta.artist_id, count(*) AS n FROM listens l \
           JOIN track_artists ta ON ta.track_id = l.track_id \
           WHERE l.user_id = $1 AND l.started_at > now() - interval '90 days' GROUP BY ta.artist_id), \
         s AS (SELECT DISTINCT ON (m.mbid) m.mbid, ar.name, mine.n FROM mine \
           JOIN artist_matches m ON m.artist_id = mine.artist_id AND m.library_id = ANY($2) \
             AND m.state IN {MATCHED} AND m.mbid IS NOT NULL \
           JOIN artists ar ON ar.id = mine.artist_id \
           WHERE EXISTS (SELECT 1 FROM similar_artists x WHERE x.mbid = m.mbid) \
           ORDER BY m.mbid, mine.n DESC) \
         SELECT mbid, name FROM s ORDER BY n DESC, name LIMIT 6"
    ))
    .bind(user)
    .bind(libs)
    .fetch_all(pool)
    .await
}

/// Albums we own by artists similar to `seed`: one album per artist (a
/// different one each day), artists the person has not played in 30 days
/// first, then by similarity.
async fn shelf(pool: &PgPool, user: i64, libs: &[i64], seed: &str) -> sqlx::Result<Vec<AlbumCard>> {
    sqlx::query_as(&format!(
        "WITH sim AS (SELECT DISTINCT ON (m.artist_id) m.artist_id, s.score FROM similar_artists s \
           JOIN artist_matches m ON m.mbid = s.similar_mbid AND m.library_id = ANY($2) AND m.state IN {MATCHED} \
           WHERE s.mbid = $3 ORDER BY m.artist_id, s.score DESC), \
         played AS (SELECT DISTINCT ta.artist_id FROM listens l JOIN track_artists ta ON ta.track_id = l.track_id \
           WHERE l.user_id = $1 AND l.started_at > now() - interval '30 days'), \
         pick AS (SELECT DISTINCT ON (sim.artist_id) sim.artist_id, sim.score, a.id AS album_id, \
             (p.artist_id IS NOT NULL) AS was_played \
           FROM sim JOIN album_artists aa ON aa.artist_id = sim.artist_id \
           JOIN albums a ON a.id = aa.album_id AND a.library_id = ANY($2) \
           LEFT JOIN played p ON p.artist_id = sim.artist_id \
           ORDER BY sim.artist_id, md5(a.id::text || current_date::text)) \
         SELECT a.id, a.title, a.artist_name AS artist, a.year, c.hash AS cover, c.accent \
         FROM albums a LEFT JOIN covers c ON c.id = a.cover_id JOIN pick ON pick.album_id = a.id \
         ORDER BY pick.was_played, pick.score DESC, a.id LIMIT $4"
    ))
    .bind(user)
    .bind(libs)
    .bind(seed)
    .bind(PER_SHELF)
    .fetch_all(pool)
    .await
}

/// Similar artists no readable library has (by id, or by name for artists
/// not matched yet), by how much they are like the seeds together.
async fn outside(pool: &PgPool, libs: &[i64], seeds: &[(String, String)]) -> sqlx::Result<Vec<Outside>> {
    let ids: Vec<String> = seeds.iter().map(|s| s.0.clone()).collect();
    let names: Vec<String> = seeds.iter().map(|s| s.1.clone()).collect();
    let rows: Vec<(String, String, Option<String>, Vec<String>)> = sqlx::query_as(
        "WITH seed AS (SELECT * FROM UNNEST($2::text[], $3::text[]) AS t(mbid, name)) \
         SELECT s.similar_mbid, max(s.name), max(s.comment), array_agg(DISTINCT seed.name) \
         FROM similar_artists s JOIN seed ON seed.mbid = s.mbid \
         WHERE NOT EXISTS (SELECT 1 FROM artist_matches m WHERE m.mbid = s.similar_mbid AND m.library_id = ANY($1)) \
           AND NOT EXISTS (SELECT 1 FROM artist_matches m JOIN artists ar ON ar.id = m.artist_id \
             WHERE m.library_id = ANY($1) AND lower(ar.name) = lower(s.name)) \
           AND s.similar_mbid <> ALL($2) \
         GROUP BY s.similar_mbid ORDER BY sum(s.score) DESC, max(s.name) LIMIT $4",
    )
    .bind(libs)
    .bind(&ids)
    .bind(&names)
    .bind(OUTSIDE)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(mbid, name, comment, because)| Outside { mbid, name, comment, because }).collect())
}

/// Everything a person's home shows.
pub async fn for_person(
    pool: &PgPool,
    user: i64,
    libs: &[i64],
    include_outside: bool,
) -> sqlx::Result<Recommendations> {
    if libs.is_empty() {
        return Ok(Recommendations::default());
    }
    let seeds = seeds(pool, user, libs).await?;
    let mut out = Recommendations::default();
    for (mbid, name) in &seeds {
        if out.shelves.len() == SHELVES {
            break;
        }
        let albums = shelf(pool, user, libs, mbid).await?;
        if albums.len() >= MIN_SHELF {
            out.shelves.push(Shelf { because: name.clone(), albums });
        }
    }
    if include_outside {
        out.outside = outside(pool, libs, &seeds).await?;
    }
    Ok(out)
}

/// A person's opt-in for artists outside their libraries.
pub async fn set_outside(pool: &PgPool, user: i64, on: bool) -> sqlx::Result<()> {
    sqlx::query("UPDATE users SET recommend_outside = $2 WHERE id = $1").bind(user).bind(on).execute(pool).await?;
    Ok(())
}
