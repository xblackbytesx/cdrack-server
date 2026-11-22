//! The listen log (decisions 13, 44 and 45, phase 3 step 1). Clients report
//! what they played; the server keeps each listen once per account (by the
//! client's id), checks the rule against the catalog's length, keeps a
//! snapshot of what was played, and keeps play counts per track.

use std::collections::HashMap;

use cdrack_core::listen;
use sqlx::PgPool;
use uuid::Uuid;

use crate::browse::AlbumCard;

/// One report from a client.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Report {
    /// The client's id for this listen (a UUID): a report sent twice is
    /// kept once.
    pub id: String,
    pub track: i64,
    /// When playback of this listen started, milliseconds since 1970.
    pub started_at: i64,
    /// How long it was heard (seeks excluded).
    pub played_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Outcome {
    pub accepted: usize,
    pub duplicates: usize,
    /// The client id and why it was not kept.
    pub refused: Vec<(String, &'static str)>,
}

/// At most this many listens in one report.
pub const MAX_BATCH: usize = 500;

/// 2000-01-01: nothing older is a listen from this server's clients.
const EARLIEST_MS: i64 = 946_684_800_000;

#[derive(sqlx::FromRow)]
struct Facts {
    id: i64,
    duration_ms: Option<i64>,
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    album_artist: Option<String>,
    album_id: Option<i64>,
    track_number: Option<i32>,
}

/// Keep the listens a client reports. `now_ms` is the server's clock.
pub async fn record(pool: &PgPool, user: i64, source: &str, reports: &[Report], now_ms: i64) -> sqlx::Result<Outcome> {
    let libs = crate::libraries::readable(pool, user).await.map_err(|e| match e {
        crate::libraries::LibraryError::Db(e) => e,
        e => sqlx::Error::Protocol(e.to_string()),
    })?;
    let ids: Vec<i64> = reports.iter().map(|r| r.track).collect();
    let facts: Vec<Facts> = sqlx::query_as(
        "SELECT t.id, t.duration_ms, t.title, t.artist, t.album, t.album_artist, t.album_id, t.track_number FROM tracks t \
         WHERE t.id = ANY($1) AND t.library_id = ANY($2)",
    )
    .bind(&ids)
    .bind(&libs)
    .fetch_all(pool)
    .await?;
    let facts: HashMap<i64, Facts> = facts.into_iter().map(|f| (f.id, f)).collect();
    let mut out = Outcome::default();
    for r in reports.iter().take(MAX_BATCH) {
        let refuse = |why| (r.id.clone(), why);
        let Ok(client_id) = Uuid::parse_str(&r.id) else {
            out.refused.push(refuse("the id is not a UUID"));
            continue;
        };
        let Some(f) = facts.get(&r.track) else {
            out.refused.push(refuse("no such track in a library you can read"));
            continue;
        };
        if r.started_at < EARLIEST_MS || r.started_at > now_ms + 60_000 {
            out.refused.push(refuse("the time is not plausible"));
            continue;
        }
        let duration = f.duration_ms.unwrap_or(0).max(0) as u64;
        let heard = r.played_ms.max(0) as u64;
        if !listen::counts(duration, heard) {
            out.refused.push(refuse("not a listen: too short, or not heard long enough"));
            continue;
        }
        // Heard can exceed the length by a little (clock drift): clamp.
        let played = heard.min(duration + 5_000) as i32;
        let mut tx = pool.begin().await?;
        let inserted: Option<i64> = sqlx::query_scalar(
            "INSERT INTO listens (user_id, track_id, album_id, client_id, started_at, played_ms, source, \
               title, artist, album, album_artist, duration_ms, track_number, scrobble) \
             VALUES ($1, $2, $3, $4, to_timestamp($5::double precision / 1000), $6, $7, $8, $9, $10, $11, $12, $13, \
               CASE WHEN EXISTS (SELECT 1 FROM lastfm_accounts a WHERE a.user_id = $1) THEN 'pending' ELSE 'none' END) \
             ON CONFLICT (user_id, client_id) DO NOTHING RETURNING id",
        )
        .bind(user)
        .bind(f.id)
        .bind(f.album_id)
        .bind(client_id)
        .bind(r.started_at)
        .bind(played)
        .bind(source)
        .bind(&f.title)
        .bind(&f.artist)
        .bind(&f.album)
        .bind(&f.album_artist)
        .bind(i32::try_from(duration).unwrap_or(i32::MAX))
        .bind(f.track_number)
        .fetch_optional(&mut *tx)
        .await?;
        if inserted.is_none() {
            out.duplicates += 1;
            continue;
        }
        sqlx::query(
            "INSERT INTO plays (user_id, track_id, count, last_played) \
             VALUES ($1, $2, 1, to_timestamp($3::double precision / 1000)) \
             ON CONFLICT (user_id, track_id) DO UPDATE SET count = plays.count + 1, \
               last_played = greatest(plays.last_played, EXCLUDED.last_played)",
        )
        .bind(user)
        .bind(f.id)
        .bind(r.started_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        out.accepted += 1;
    }
    for r in reports.iter().skip(MAX_BATCH) {
        out.refused.push((r.id.clone(), "too many in one report"));
    }
    Ok(out)
}

/// The albums the user played last, newest first, among those they may
/// still read ("Jump back in").
pub async fn recently_played(pool: &PgPool, user: i64, libs: &[i64], limit: i64) -> sqlx::Result<Vec<AlbumCard>> {
    sqlx::query_as(
        // The newest 2,000 listens (an index range, not the whole log)
        // hold far more albums than a shelf shows.
        "WITH last AS MATERIALIZED ( \
           SELECT album_id, max(started_at) AS at FROM ( \
             SELECT album_id, started_at FROM listens WHERE user_id = $1 AND album_id IS NOT NULL \
             ORDER BY started_at DESC LIMIT 2000) r \
           GROUP BY album_id ORDER BY at DESC LIMIT 100) \
         SELECT a.id, a.title, a.artist_name AS artist, a.year, c.hash AS cover, c.accent \
         FROM last l JOIN albums a ON a.id = l.album_id AND a.library_id = ANY($2) \
         LEFT JOIN covers c ON c.id = a.cover_id ORDER BY l.at DESC LIMIT $3",
    )
    .bind(user)
    .bind(libs)
    .bind(limit)
    .fetch_all(pool)
    .await
}
