//! The phone's catalog mirror (decision 59): change numbers per album and
//! track, tombstones, and pages of changes per library.
//!
//! A refresh recomputes a dirty library's payloads (migration 0025's
//! views) and numbers the rows whose payload changed. It runs in the
//! background every few seconds and before a sync request answers; a
//! library a long write holds (a scan's regroup) is skipped until the
//! write is done (`lock_timeout`), so the request still answers with
//! what is committed.
//!
//! A page walks the readable libraries in id order, each from its own
//! number in the cursor, so a library granted later arrives whole and a
//! revoked one simply leaves the cursor and the library list (the phone
//! drops it). Playlists and likes are small and change for reasons the
//! catalog does not see (friendships, sharing): each page carries the
//! current list of playlists with a version per playlist, and a version
//! of the likes; the phone fetches what changed.

use std::collections::BTreeMap;
use std::time::Duration;

use cdrack_core::api;
use sqlx::PgPool;

/// Changes per page.
pub const PAGE: i64 = 1000;

/// Recompute a library's payloads if it is dirty. Returns false when the
/// library was busy for longer than `wait` (a write in flight on an
/// already dirty library, or another refresh of it); it stays dirty.
///
/// The mark is cleared in a short transaction of its own, so writers
/// never wait for the computation (about 0.1 ms a row: 1 to 2 s for the
/// household's 12,000 tracks, 25 s at 200,000). A write committed after
/// the clear marks the library again; the computation runs under an
/// advisory lock, so two never overlap and numbers only grow.
pub async fn refresh(pool: &PgPool, library: i64, wait: Duration) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    sqlx::query(&format!("SET LOCAL lock_timeout = '{}ms'", wait.as_millis().max(1))).execute(&mut *tx).await?;
    let cleared = sqlx::query("UPDATE sync_state SET dirty = false WHERE library_id = $1 AND dirty")
        .bind(library)
        .execute(&mut *tx)
        .await;
    match cleared {
        Ok(r) if r.rows_affected() == 0 => return Ok(true),
        Ok(_) => tx.commit().await?,
        // 55P03: lock_not_available.
        Err(sqlx::Error::Database(d)) if d.code().as_deref() == Some("55P03") => return Ok(false),
        Err(e) => return Err(e),
    }
    match compute(pool, library).await {
        Ok(true) => Ok(true),
        other => {
            // Not done: leave it for the next round.
            sqlx::query("UPDATE sync_state SET dirty = true WHERE library_id = $1").bind(library).execute(pool).await?;
            other.map(|_| false)
        }
    }
}

/// Renumber what changed; false when another refresh holds the library.
async fn compute(pool: &PgPool, library: i64) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let mine: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtext('cdrack-sync'), $1::int)")
        .bind(i32::try_from(library).unwrap_or(i32::MAX))
        .fetch_one(&mut *tx)
        .await?;
    if !mine {
        return Ok(false);
    }
    for (kind, view, table) in [("album", "sync_albums_v", "albums"), ("track", "sync_tracks_v", "tracks")] {
        sqlx::query(&format!(
            "INSERT INTO sync_rows (kind, id, library_id, payload, hash, seq) \
             SELECT '{kind}', v.id, v.library_id, v.payload, md5(v.payload::text), nextval('sync_seq') FROM {view} v \
             WHERE v.library_id = $1 \
             ON CONFLICT (kind, id) DO UPDATE SET payload = EXCLUDED.payload, hash = EXCLUDED.hash, \
               seq = EXCLUDED.seq, library_id = EXCLUDED.library_id \
             WHERE sync_rows.hash IS DISTINCT FROM EXCLUDED.hash OR sync_rows.library_id <> EXCLUDED.library_id"
        ))
        .bind(library)
        .execute(&mut *tx)
        .await?;
        sqlx::query(&format!(
            "UPDATE sync_rows s SET payload = NULL, hash = NULL, seq = nextval('sync_seq') \
             WHERE s.kind = '{kind}' AND s.library_id = $1 AND s.hash IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM {table} x WHERE x.id = s.id AND x.library_id = $1)"
        ))
        .bind(library)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// Every dirty library, now.
pub async fn refresh_dirty(pool: &PgPool, wait: Duration) -> sqlx::Result<()> {
    let dirty: Vec<i64> =
        sqlx::query_scalar("SELECT library_id FROM sync_state WHERE dirty ORDER BY library_id").fetch_all(pool).await?;
    for l in dirty {
        refresh(pool, l, wait).await?;
    }
    Ok(())
}

/// Refresh dirty libraries every few seconds.
pub fn spawn(pool: PgPool) {
    tokio::spawn(async move {
        loop {
            if let Err(e) = refresh_dirty(&pool, Duration::from_secs(2)).await {
                tracing::warn!(error = %e, "sync refresh");
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

/// `1:345,3:0`: the last change number seen per library. Opaque to the
/// phone; anything unreadable counts as nothing seen.
pub fn parse_cursor(s: &str) -> BTreeMap<i64, i64> {
    s.split(',')
        .filter_map(|p| p.split_once(':'))
        .filter_map(|(l, n)| Some((l.trim().parse().ok()?, n.trim().parse().ok()?)))
        .collect()
}

pub fn format_cursor(c: &BTreeMap<i64, i64>) -> String {
    c.iter().map(|(l, n)| format!("{l}:{n}")).collect::<Vec<_>>().join(",")
}

/// One page as sent: `cdrack_core::api::SyncPage`, with each change's
/// payload passed through as stored (never parsed and written again).
#[derive(Debug, serde::Serialize)]
pub struct Page {
    pub cursor: String,
    pub more: bool,
    pub libraries: Vec<api::Library>,
    pub changes: Vec<RawChange>,
    pub playlists: Vec<api::PlaylistSummary>,
    pub likes_version: String,
}

#[derive(Debug, serde::Serialize)]
pub struct RawChange {
    pub kind: api::Kind,
    pub id: i64,
    pub library: i64,
    pub gone: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Box<serde_json::value::RawValue>>,
}

/// One page of changes for `user` after `cursor`.
pub async fn page(pool: &PgPool, user: i64, cursor: &str, limit: i64) -> anyhow::Result<Page> {
    let libs = crate::libraries::readable(pool, user).await?;
    // Fresh numbers for what the phone is about to read, unless a write
    // holds the library (then the next sync gets it).
    for &l in &libs {
        refresh(pool, l, Duration::from_millis(200)).await?;
    }
    let seen = parse_cursor(cursor);
    let mut next: BTreeMap<i64, i64> = libs.iter().map(|l| (*l, seen.get(l).copied().unwrap_or(0))).collect();
    let mut changes = Vec::new();
    let mut more = false;
    for &l in &libs {
        let room = limit - changes.len() as i64;
        if room <= 0 {
            more = true;
            break;
        }
        let rows: Vec<(String, i64, Option<String>, i64)> = sqlx::query_as(
            "SELECT kind, id, payload::text, seq FROM sync_rows WHERE library_id = $1 AND seq > $2 ORDER BY seq LIMIT $3",
        )
        .bind(l)
        .bind(next[&l])
        .bind(room)
        .fetch_all(pool)
        .await?;
        if rows.len() as i64 == room {
            more = true;
        }
        if let Some(last) = rows.last() {
            next.insert(l, last.3);
        }
        for (kind, id, payload, _) in rows {
            let data = payload.map(serde_json::value::RawValue::from_string).transpose()?;
            changes.push(RawChange {
                kind: if kind == "album" { api::Kind::Album } else { api::Kind::Track },
                id,
                library: l,
                gone: data.is_none(),
                data,
            });
        }
    }
    let libraries: Vec<(i64, String)> = sqlx::query_as("SELECT id, name FROM libraries WHERE id = ANY($1) ORDER BY id")
        .bind(&libs)
        .fetch_all(pool)
        .await?;
    Ok(Page {
        cursor: format_cursor(&next),
        more,
        libraries: libraries.into_iter().map(|(id, name)| api::Library { id, name }).collect(),
        changes,
        playlists: playlists(pool, user, &libs).await?,
        likes_version: likes_version(pool, user, &libs).await?,
    })
}

/// The playlists the user sees, each with a version that changes when
/// anything the phone shows of it changes (for this viewer: entries of
/// libraries they cannot read do not count, decision 46). A smart
/// playlist's version follows its rules and the day (its shuffle seed);
/// its songs also follow plays, so the phone refreshes them when shown.
async fn playlists(pool: &PgPool, user: i64, libs: &[i64]) -> anyhow::Result<Vec<api::PlaylistSummary>> {
    let mut cards = crate::playlists::mine(pool, user, libs).await?;
    cards.extend(crate::playlists::shared_with(pool, user, libs).await?);
    let ids: Vec<i64> = cards.iter().map(|c| c.id).collect();
    type Row = (i64, String, Option<String>, i64, String, String, String, bool, String, String, i64);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT p.id, p.name, p.description, p.owner_id, u.name, u.display_name, p.scope, p.collaborative, p.kind, \
           md5(concat_ws('|', p.name, p.description, p.scope, p.collaborative, p.rules::text, \
             CASE WHEN p.kind = 'smart' THEN current_date::text END, \
             (SELECT string_agg(e.id || ':' || e.track_id, ',' ORDER BY e.position) FROM playlist_tracks e \
              JOIN tracks t ON t.id = e.track_id WHERE e.playlist_id = p.id AND t.library_id = ANY($2)))) AS version, \
           (SELECT count(*) FROM playlist_tracks e JOIN tracks t ON t.id = e.track_id \
            WHERE e.playlist_id = p.id AND t.library_id = ANY($2)) AS entries \
         FROM playlists p JOIN users u ON u.id = p.owner_id WHERE p.id = ANY($1) ORDER BY p.id",
    )
    .bind(&ids)
    .bind(libs)
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, name, description, owner, oname, odisplay, scope, collaborative, kind, version, entries) in rows {
        let access = crate::playlists::access(pool, user, id).await?;
        out.push(api::PlaylistSummary {
            id,
            name,
            description,
            owner: api::Account { id: owner, name: oname, display_name: odisplay },
            scope,
            collaborative,
            mine: access.owner,
            // Nobody edits a smart playlist's songs (decision 54).
            editable: access.edit && kind == "manual",
            kind,
            entries,
            version,
        });
    }
    Ok(out)
}

/// Changes when a like is added or removed (only what the user may read).
async fn likes_version(pool: &PgPool, user: i64, libs: &[i64]) -> sqlx::Result<String> {
    sqlx::query_scalar(
        "SELECT md5(coalesce(string_agg(k, ',' ORDER BY k), '')) FROM ( \
           SELECT 't' || l.track_id AS k FROM likes l JOIN tracks t ON t.id = l.track_id \
             WHERE l.user_id = $1 AND t.library_id = ANY($2) \
           UNION ALL SELECT 'a' || l.album_id FROM likes l JOIN albums a ON a.id = l.album_id \
             WHERE l.user_id = $1 AND a.library_id = ANY($2)) x",
    )
    .bind(user)
    .bind(libs)
    .fetch_one(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors() {
        let c = parse_cursor("1:345, 3:0,junk,4:x,:5");
        assert_eq!(c.into_iter().collect::<Vec<_>>(), vec![(1, 345), (3, 0)]);
        assert!(parse_cursor("").is_empty());
        let m: BTreeMap<i64, i64> = [(2, 9), (1, 4)].into();
        assert_eq!(format_cursor(&m), "1:4,2:9");
    }
}
