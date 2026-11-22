//! Likes (phase 3 step 2): a heart on tracks and albums, per account, for
//! what the account may read. Liking twice is liking once.

use std::collections::HashSet;

use sqlx::PgPool;

use crate::browse::{AlbumCard, TrackHit};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Track(i64),
    Album(i64),
}

/// Whether the account may read the track or album.
async fn readable(pool: &PgPool, libs: &[i64], t: Target) -> sqlx::Result<bool> {
    let sql = match t {
        Target::Track(_) => "SELECT EXISTS (SELECT 1 FROM tracks WHERE id = $1 AND library_id = ANY($2))",
        Target::Album(_) => "SELECT EXISTS (SELECT 1 FROM albums WHERE id = $1 AND library_id = ANY($2))",
    };
    let id = match t {
        Target::Track(i) | Target::Album(i) => i,
    };
    sqlx::query_scalar(sql).bind(id).bind(libs).fetch_one(pool).await
}

/// Like or unlike. `Ok(None)`: no such track or album the account may read.
pub async fn set(pool: &PgPool, user: i64, libs: &[i64], t: Target, liked: bool) -> sqlx::Result<Option<bool>> {
    if !readable(pool, libs, t).await? {
        return Ok(None);
    }
    match (t, liked) {
        (Target::Track(id), true) => {
            sqlx::query("INSERT INTO likes (user_id, track_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
                .bind(user)
                .bind(id)
                .execute(pool)
                .await?
        }
        (Target::Album(id), true) => {
            sqlx::query("INSERT INTO likes (user_id, album_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
                .bind(user)
                .bind(id)
                .execute(pool)
                .await?
        }
        (Target::Track(id), false) => {
            sqlx::query("DELETE FROM likes WHERE user_id = $1 AND track_id = $2")
                .bind(user)
                .bind(id)
                .execute(pool)
                .await?
        }
        (Target::Album(id), false) => {
            sqlx::query("DELETE FROM likes WHERE user_id = $1 AND album_id = $2")
                .bind(user)
                .bind(id)
                .execute(pool)
                .await?
        }
    };
    Ok(Some(liked))
}

/// Of these tracks, the ones the account likes.
pub async fn liked_tracks(pool: &PgPool, user: i64, ids: &[i64]) -> sqlx::Result<HashSet<i64>> {
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let rows: Vec<i64> = sqlx::query_scalar("SELECT track_id FROM likes WHERE user_id = $1 AND track_id = ANY($2)")
        .bind(user)
        .bind(ids)
        .fetch_all(pool)
        .await?;
    Ok(rows.into_iter().collect())
}

pub async fn likes_album(pool: &PgPool, user: i64, album: i64) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM likes WHERE user_id = $1 AND album_id = $2)")
        .bind(user)
        .bind(album)
        .fetch_one(pool)
        .await
}

/// The liked songs the account may read, newest like first.
pub async fn songs(pool: &PgPool, user: i64, libs: &[i64]) -> sqlx::Result<Vec<TrackHit>> {
    sqlx::query_as(
        "SELECT t.id, t.title, t.artist, t.album_id, a.title AS album, c.hash AS cover, c.accent, t.duration_ms \
         FROM likes l JOIN tracks t ON t.id = l.track_id \
         LEFT JOIN albums a ON a.id = t.album_id LEFT JOIN covers c ON c.id = a.cover_id \
         WHERE l.user_id = $1 AND t.library_id = ANY($2) AND t.missing_since IS NULL \
         ORDER BY l.created_at DESC, t.id LIMIT 1000",
    )
    .bind(user)
    .bind(libs)
    .fetch_all(pool)
    .await
}

/// The liked albums the account may read, newest like first.
pub async fn albums(pool: &PgPool, user: i64, libs: &[i64]) -> sqlx::Result<Vec<AlbumCard>> {
    sqlx::query_as(
        "SELECT a.id, a.title, a.artist_name AS artist, a.year, c.hash AS cover, c.accent \
         FROM likes l JOIN albums a ON a.id = l.album_id LEFT JOIN covers c ON c.id = a.cover_id \
         WHERE l.user_id = $1 AND a.library_id = ANY($2) ORDER BY l.created_at DESC LIMIT 500",
    )
    .bind(user)
    .bind(libs)
    .fetch_all(pool)
    .await
}
