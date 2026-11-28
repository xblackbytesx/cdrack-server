//! The player's JSON (phase 1 step 8): queue items for an album or for
//! tracks by id. Session-authenticated like the pages; only readable,
//! present tracks. Each item carries what the engine needs for gapless
//! playback (the exact sample count, decision 24) and for ReplayGain.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use super::session::WebUser;
use crate::{AppState, libraries};

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct QueueItem {
    pub id: i64,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_id: Option<i64>,
    pub cover: Option<String>,
    pub accent: Option<String>,
    pub duration_ms: Option<i64>,
    /// Playable samples per channel, when the file states them.
    pub samples: Option<i64>,
    pub sample_rate: Option<i32>,
    pub codec: Option<String>,
    pub rg_track_gain: Option<f32>,
    pub rg_track_peak: Option<f32>,
    pub rg_album_gain: Option<f32>,
    pub rg_album_peak: Option<f32>,
}

/// ReplayGain as the player uses it (phase 2 step 6): the file's values,
/// or the computed ones where the file has none or the library prefers
/// them. Gain and peak always come from the same source; a computed album
/// gain only while the track is still on the album it was measured with.
const ITEM: &str = "SELECT t.id, t.title, t.artist, a.title AS album, t.album_id, c.hash AS cover, c.accent, \
     t.duration_ms, t.total_samples AS samples, t.sample_rate, t.codec, \
     CASE WHEN rt.use THEN rg.track_gain ELSE t.rg_track_gain END AS rg_track_gain, \
     CASE WHEN rt.use THEN rg.track_peak ELSE t.rg_track_peak END AS rg_track_peak, \
     CASE WHEN ra.use THEN rg.album_gain ELSE t.rg_album_gain END AS rg_album_gain, \
     CASE WHEN ra.use THEN rg.album_peak ELSE t.rg_album_peak END AS rg_album_peak \
     FROM tracks t JOIN libraries l ON l.id = t.library_id \
     LEFT JOIN albums a ON a.id = t.album_id LEFT JOIN covers c ON c.id = a.cover_id \
     LEFT JOIN replay_gain rg ON rg.track_id = t.id AND rg.identity = t.identity AND rg.error IS NULL \
     CROSS JOIN LATERAL (SELECT rg.track_gain IS NOT NULL \
       AND (t.rg_track_gain IS NULL OR l.replay_gain_source = 'computed') AS use) rt \
     CROSS JOIN LATERAL (SELECT rg.album_gain IS NOT NULL AND rg.album_id = t.album_id \
       AND (t.rg_album_gain IS NULL OR l.replay_gain_source = 'computed') AS use) ra";

fn fail(e: impl std::fmt::Display) -> Response {
    tracing::error!(error = %e, "api");
    (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": "Something went wrong." }))).into_response()
}

/// An album's tracks in play order (disc, then position).
pub async fn album(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>) -> Response {
    let libs = match libraries::readable(&st.pool, me.user.id).await {
        Ok(l) => l,
        Err(e) => return fail(e),
    };
    let items: Result<Vec<QueueItem>, _> = sqlx::query_as(&format!(
        "{ITEM} WHERE t.album_id = $2 AND t.library_id = ANY($1) AND t.missing_since IS NULL \
         ORDER BY t.album_disc, t.album_position"
    ))
    .bind(&libs)
    .bind(id)
    .fetch_all(&st.pool)
    .await;
    match items {
        Ok(items) if items.is_empty() => {
            (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "No such album." }))).into_response()
        }
        Ok(items) => Json(items).into_response(),
        Err(e) => fail(e),
    }
}

#[derive(Deserialize)]
pub struct Ids {
    /// Comma-separated track ids, in the order wanted (at most 1000).
    ids: String,
}

/// Tracks by id, in the order given; unreadable or missing ones are left
/// out (a restored queue may name tracks that have gone).
pub async fn tracks(State(st): State<AppState>, me: WebUser, Query(q): Query<Ids>) -> Response {
    let ids: Vec<i64> = q.ids.split(',').filter_map(|s| s.trim().parse().ok()).take(1000).collect();
    if ids.is_empty() {
        return Json(Vec::<QueueItem>::new()).into_response();
    }
    let libs = match libraries::readable(&st.pool, me.user.id).await {
        Ok(l) => l,
        Err(e) => return fail(e),
    };
    let found: Vec<QueueItem> = match sqlx::query_as(&format!(
        "{ITEM} WHERE t.id = ANY($2) AND t.library_id = ANY($1) AND t.missing_since IS NULL"
    ))
    .bind(&libs)
    .bind(&ids)
    .fetch_all(&st.pool)
    .await
    {
        Ok(f) => f,
        Err(e) => return fail(e),
    };
    let by_id: std::collections::HashMap<i64, QueueItem> = found.into_iter().map(|t| (t.id, t)).collect();
    Json(ids.iter().filter_map(|id| by_id.get(id).cloned()).collect::<Vec<_>>()).into_response()
}

/// A track's lyrics for the now-playing panel (phase 2 step 7): synced
/// lines with their start in milliseconds, or plain lines; `editable` when
/// the reader owns the track's library.
pub async fn lyrics(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>) -> Response {
    let libs = match libraries::readable(&st.pool, me.user.id).await {
        Ok(l) => l,
        Err(e) => return fail(e),
    };
    let owner: Option<Option<i64>> = match sqlx::query_scalar(
        "SELECT l.owner_id FROM tracks t JOIN libraries l ON l.id = t.library_id WHERE t.id = $1 AND t.library_id = ANY($2)",
    )
    .bind(id)
    .bind(&libs)
    .fetch_optional(&st.pool)
    .await
    {
        Ok(o) => o,
        Err(e) => return fail(e),
    };
    let Some(owner) = owner else {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "No such track." }))).into_response();
    };
    let editable = owner == Some(me.user.id);
    let lookup = st.lrclib.is_some() && (editable || me.user.is_admin);
    lyrics_json(&st, id, editable, lookup, None).await
}

/// What the panel gets: the lyrics, who may change them, and a lookup's
/// sentence when one ran.
async fn lyrics_json(st: &AppState, id: i64, editable: bool, lookup: bool, message: Option<&str>) -> Response {
    match crate::lyrics::shown(&st.pool, id).await {
        Ok(s) => {
            let (source, synced, lines) = match s {
                Some(s) => (Some(s.source), s.parsed.synced, s.parsed.lines),
                None => (None, false, Vec::new()),
            };
            Json(serde_json::json!({
                "source": source,
                "synced": synced,
                "lines": lines,
                "editable": editable,
                "lookup": lookup,
                "message": message,
            }))
            .into_response()
        }
        Err(e) => fail(e),
    }
}

/// Look the playing song's lyrics up at LRCLIB now (decision 89): the
/// library's owner or an admin, readers of the library only.
pub async fn lyrics_lookup(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>) -> Response {
    let libs = match libraries::readable(&st.pool, me.user.id).await {
        Ok(l) => l,
        Err(e) => return fail(e),
    };
    let readable: bool =
        match sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tracks WHERE id = $1 AND library_id = ANY($2))")
            .bind(id)
            .bind(&libs)
            .fetch_one(&st.pool)
            .await
        {
            Ok(r) => r,
            Err(e) => return fail(e),
        };
    let access = match crate::lyrics::access(&st.pool, &me.user, id).await {
        Ok(a) => a.filter(|_| readable),
        Err(e) => return fail(e),
    };
    let Some(access) = access else {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "No such track." }))).into_response();
    };
    let Some(lr) = st.lrclib.as_deref() else {
        return (StatusCode::CONFLICT, Json(serde_json::json!({ "error": "Lookups at LRCLIB are off." })))
            .into_response();
    };
    match crate::lyrics::lookup_track(&st.pool, lr, id).await {
        Ok(l) => {
            let shown = match crate::lyrics::shown(&st.pool, id).await {
                Ok(s) => s,
                Err(e) => return fail(e),
            };
            let line = crate::lyrics::outcome_line(Some(crate::lyrics::outcome(&l, shown.as_ref().map(|s| s.source))));
            lyrics_json(&st, id, access.owner, true, Some(line)).await
        }
        Err(crate::lyrics::LookupError::Db(e)) => fail(e),
        Err(crate::lyrics::LookupError::NotFound) => {
            (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "No such track." }))).into_response()
        }
        Err(crate::lyrics::LookupError::Untagged) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": crate::lyrics::LookupError::Untagged.to_string() })),
        )
            .into_response(),
        Err(crate::lyrics::LookupError::Lrclib(e)) => {
            (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": format!("LRCLIB could not be asked: {e:#}") })))
                .into_response()
        }
    }
}

#[derive(Deserialize)]
pub struct ListensBody {
    listens: Vec<crate::listens::Report>,
}

/// The player reports listens (phase 3 step 1): one or a batch, each kept
/// once by its client id; refused ones are named with the reason.
pub async fn listens(State(st): State<AppState>, me: WebUser, Json(body): Json<ListensBody>) -> Response {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    match crate::listens::record(&st.pool, me.user.id, "web", &body.listens, now_ms).await {
        Ok(o) => {
            if o.accepted > 0
                && let Some(lf) = &st.lastfm
            {
                lf.wake.notify_one();
            }
            Json(o).into_response()
        }
        Err(e) => fail(e),
    }
}

#[derive(Deserialize)]
pub struct NowPlayingBody {
    track: i64,
}

/// The player started a track: tell Last.fm, in the background (a
/// courtesy; the reply never waits for it).
pub async fn now_playing(State(st): State<AppState>, me: WebUser, Json(b): Json<NowPlayingBody>) -> Response {
    if let Some(lf) = st.lastfm.clone() {
        let pool = st.pool.clone();
        tokio::spawn(async move {
            if let Err(e) = crate::lastfm::now_playing(&pool, &lf, me.user.id, b.track).await {
                tracing::warn!(error = %format!("{e:#}"), "Last.fm now playing");
            }
        });
    }
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
pub struct LikeBody {
    track: Option<i64>,
    album: Option<i64>,
    liked: bool,
}

/// Like or unlike a track or an album (phase 3 step 2).
pub async fn like(State(st): State<AppState>, me: WebUser, Json(b): Json<LikeBody>) -> Response {
    let target = match (b.track, b.album) {
        (Some(t), None) => crate::likes::Target::Track(t),
        (None, Some(a)) => crate::likes::Target::Album(a),
        _ => {
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "A track or an album." })))
                .into_response();
        }
    };
    let libs = match libraries::readable(&st.pool, me.user.id).await {
        Ok(l) => l,
        Err(e) => return fail(e),
    };
    match crate::likes::set(&st.pool, me.user.id, &libs, target, b.liked).await {
        Ok(Some(liked)) => Json(serde_json::json!({ "liked": liked })).into_response(),
        Ok(None) => {
            (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "No such track or album." }))).into_response()
        }
        Err(e) => fail(e),
    }
}

/// Whether the account likes a track (the player bar's heart).
pub async fn liked_track(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>) -> Response {
    match crate::likes::liked_tracks(&st.pool, me.user.id, &[id]).await {
        Ok(set) => Json(serde_json::json!({ "liked": set.contains(&id) })).into_response(),
        Err(e) => fail(e),
    }
}
