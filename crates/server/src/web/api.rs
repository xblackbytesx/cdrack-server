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

const ITEM: &str = "SELECT t.id, t.title, t.artist, a.title AS album, t.album_id, c.hash AS cover, c.accent, \
     t.duration_ms, t.total_samples AS samples, t.sample_rate, t.codec, t.rg_track_gain, t.rg_track_peak, \
     t.rg_album_gain, t.rg_album_peak \
     FROM tracks t LEFT JOIN albums a ON a.id = t.album_id LEFT JOIN covers c ON c.id = a.cover_id";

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
