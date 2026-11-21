//! What the owner fixes (phase 2 step 4): albums with issues, albums with
//! the same title and artist in several folders, the same audio at several
//! paths, and missing tracks, which can be relinked to a present file by
//! hand or purged. Everything checks that the user owns the library.
//!
//! Purge is the only delete of a track (decision 5); relink deletes the
//! present file's own, newer track after moving the file onto the missing
//! one, which keeps its id, history and edits.

use std::collections::BTreeMap;

use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use crate::libraries::describe_issues;
use crate::scan::{self, Edit, Locked, Settings};

#[derive(Debug, thiserror::Error)]
pub enum IssueError {
    #[error("No such library, album or track in a library you own.")]
    NotFound,
    #[error("{0}")]
    Refused(&'static str),
    #[error("A scan or another edit is running in this library. Try again in a moment.")]
    Busy,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

type Result<T> = std::result::Result<T, IssueError>;

/// The library's name, when the user owns it.
pub async fn owned(pool: &PgPool, user: i64, library: i64) -> Result<String> {
    sqlx::query_scalar("SELECT name FROM libraries WHERE id = $1 AND owner_id = $2")
        .bind(library)
        .bind(user)
        .fetch_optional(pool)
        .await?
        .ok_or(IssueError::NotFound)
}

#[derive(Debug, Clone)]
pub struct AlbumIssue {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub issues: String,
}

#[derive(Debug, Clone)]
pub struct AlbumRef {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub tracks: i32,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct TrackRef {
    pub id: i64,
    /// Relative to the library folder.
    pub path: String,
    pub title: Option<String>,
    pub album_id: Option<i64>,
    pub album: Option<String>,
    pub codec: Option<String>,
}

impl TrackRef {
    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or("Untitled")
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct MissingTrack {
    pub id: i64,
    pub path: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub since: String,
    /// Overlay fields set on it.
    pub edits: i64,
    /// Changes in changesets that name it.
    pub history: i64,
}

impl MissingTrack {
    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or("Untitled")
    }
}

#[derive(Debug, Clone)]
pub struct Issues {
    pub albums: Vec<AlbumIssue>,
    /// Albums with the same title and artist in several folders.
    pub same_title: Vec<Vec<AlbumRef>>,
    /// Present tracks with the same audio.
    pub same_audio: Vec<Vec<TrackRef>>,
    pub missing: Vec<MissingTrack>,
}

const LIMIT: i64 = 500;

pub async fn issues(pool: &PgPool, user: i64, library: i64) -> Result<Issues> {
    owned(pool, user, library).await?;
    let rows: Vec<(i64, Option<String>, Option<String>, serde_json::Value)> = sqlx::query_as(
        "SELECT id, title, artist_name, issues FROM albums WHERE library_id = $1 AND issues <> '[]'::jsonb \
         ORDER BY artist_name NULLS LAST, title NULLS LAST LIMIT $2",
    )
    .bind(library)
    .bind(LIMIT)
    .fetch_all(pool)
    .await?;
    let albums = rows
        .into_iter()
        .map(|(id, title, artist, v)| AlbumIssue {
            id,
            title: title.unwrap_or_else(|| "(no album tag)".into()),
            artist: artist.unwrap_or_else(|| "Various".into()),
            issues: describe_issues(&v),
        })
        .collect();

    type Group = (Vec<i64>, Vec<String>, Vec<String>, Vec<i32>);
    let groups: Vec<Group> = sqlx::query_as(
        "SELECT array_agg(id ORDER BY id), array_agg(title ORDER BY id), \
           array_agg(coalesce(artist_name, 'Various') ORDER BY id), array_agg(track_count ORDER BY id) \
         FROM albums WHERE library_id = $1 AND title IS NOT NULL \
         GROUP BY lower(title), lower(coalesce(artist_name, '')) HAVING count(*) > 1 \
         ORDER BY min(sort_title) LIMIT $2",
    )
    .bind(library)
    .bind(LIMIT)
    .fetch_all(pool)
    .await?;
    let same_title = groups
        .into_iter()
        .map(|(ids, titles, artists, counts)| {
            ids.into_iter()
                .zip(titles)
                .zip(artists)
                .zip(counts)
                .map(|(((id, title), artist), tracks)| AlbumRef { id, title, artist, tracks })
                .collect()
        })
        .collect();

    let audio: Vec<(String, TrackRef)> =
        sqlx::query_as::<_, (String, i64, String, Option<String>, Option<i64>, Option<String>, Option<String>)>(
            "SELECT t.identity, t.id, t.path, t.title, t.album_id, a.title, t.codec FROM tracks t \
         LEFT JOIN albums a ON a.id = t.album_id \
         WHERE t.library_id = $1 AND t.missing_since IS NULL AND t.identity IN ( \
           SELECT identity FROM tracks WHERE library_id = $1 AND missing_since IS NULL \
           GROUP BY identity HAVING count(*) > 1 LIMIT $2) \
         ORDER BY t.identity, t.path",
        )
        .bind(library)
        .bind(LIMIT)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|(identity, id, path, title, album_id, album, codec)| {
            (identity, TrackRef { id, path, title, album_id, album, codec })
        })
        .collect();
    let mut by_identity: BTreeMap<String, Vec<TrackRef>> = BTreeMap::new();
    for (identity, t) in audio {
        by_identity.entry(identity).or_default().push(t);
    }
    let same_audio = by_identity.into_values().collect();

    let missing = missing_tracks(pool, library, None).await?;
    Ok(Issues { albums, same_title, same_audio, missing })
}

async fn missing_tracks(pool: &PgPool, library: i64, only: Option<i64>) -> Result<Vec<MissingTrack>> {
    Ok(sqlx::query_as(
        "SELECT t.id, t.path, t.title, t.artist, a.title AS album, \
           to_char(t.missing_since, 'YYYY-MM-DD') AS since, \
           (SELECT count(*) FROM overlays o WHERE o.track_id = t.id) AS edits, \
           (SELECT count(*) FROM changes c WHERE c.track_id = t.id) AS history \
         FROM tracks t LEFT JOIN albums a ON a.id = t.album_id \
         WHERE t.library_id = $1 AND t.missing_since IS NOT NULL AND ($2::bigint IS NULL OR t.id = $2) \
         ORDER BY t.missing_since DESC, t.path LIMIT $3",
    )
    .bind(library)
    .bind(only)
    .bind(LIMIT)
    .fetch_all(pool)
    .await?)
}

/// One missing track of a library the user owns.
pub async fn missing_track(pool: &PgPool, user: i64, library: i64, track: i64) -> Result<MissingTrack> {
    owned(pool, user, library).await?;
    missing_tracks(pool, library, Some(track)).await?.into_iter().next().ok_or(IssueError::NotFound)
}

// ---------------------------------------------------------------------------
// Compare albums side by side.

#[derive(Debug, Clone)]
pub struct CompareDisc {
    pub number: i32,
    /// Track number, title, length, format, file name.
    pub tracks: Vec<(String, String, String, String, String)>,
}

#[derive(Debug, Clone)]
pub struct CompareAlbum {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub folder: String,
    pub discs: Vec<CompareDisc>,
    pub track_ids: Vec<i64>,
}

/// The folder all paths share.
fn common_folder(paths: &[String]) -> String {
    let mut parts: Option<Vec<&str>> = None;
    for p in paths {
        let dirs: Vec<&str> = p.rsplit_once('/').map_or(Vec::new(), |(d, _)| d.split('/').collect());
        parts = Some(match parts {
            None => dirs,
            Some(prev) => prev.iter().zip(&dirs).take_while(|(a, b)| a == b).map(|(a, _)| *a).collect(),
        });
    }
    let f = parts.unwrap_or_default().join("/");
    if f.is_empty() { "(the library folder)".into() } else { f }
}

pub async fn compare(pool: &PgPool, user: i64, library: i64, albums: &[i64]) -> Result<Vec<CompareAlbum>> {
    owned(pool, user, library).await?;
    let heads: Vec<(i64, Option<String>, Option<String>)> =
        sqlx::query_as("SELECT id, title, artist_name FROM albums WHERE library_id = $1 AND id = ANY($2) ORDER BY id")
            .bind(library)
            .bind(albums)
            .fetch_all(pool)
            .await?;
    if heads.is_empty() {
        return Err(IssueError::NotFound);
    }
    let mut out = Vec::with_capacity(heads.len());
    for (id, title, artist) in heads {
        type Row = (i64, Option<i32>, Option<i32>, Option<String>, Option<i64>, Option<String>, String);
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id, album_disc, track_number, title, duration_ms, codec, path FROM tracks \
             WHERE album_id = $1 AND missing_since IS NULL ORDER BY album_disc, album_position",
        )
        .bind(id)
        .fetch_all(pool)
        .await?;
        let paths: Vec<String> = rows.iter().map(|r| r.6.clone()).collect();
        let mut discs: Vec<CompareDisc> = Vec::new();
        for (_, disc, number, title, ms, codec, path) in &rows {
            let n = disc.unwrap_or(1);
            let row = (
                number.map(|x| x.to_string()).unwrap_or_default(),
                title.clone().unwrap_or_else(|| "Untitled".into()),
                ms.map(crate::browse::clock).unwrap_or_default(),
                codec.clone().unwrap_or_default().to_uppercase(),
                path.rsplit('/').next().unwrap_or(path).to_string(),
            );
            match discs.last_mut() {
                Some(d) if d.number == n => d.tracks.push(row),
                _ => discs.push(CompareDisc { number: n, tracks: vec![row] }),
            }
        }
        out.push(CompareAlbum {
            id,
            title: title.unwrap_or_else(|| "(no album tag)".into()),
            artist: artist.unwrap_or_else(|| "Various".into()),
            folder: common_folder(&paths),
            discs,
            track_ids: rows.iter().map(|r| r.0).collect(),
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Relink and purge.

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Candidate {
    pub id: i64,
    pub path: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub added: String,
    /// It has edits or history of its own: relinking would lose them.
    pub blocked: bool,
}

impl Candidate {
    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or("Untitled")
    }
}

fn like(q: &str) -> String {
    let mut out = String::from("%");
    for c in q.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

/// Present files the missing track could be relinked to: with a search,
/// tracks whose title or path holds it; without, files in the same folder
/// (where a re-rip usually lands), with the same file name, or with the
/// same title as the track shows or its file's tag said. Newest first.
pub async fn candidates(pool: &PgPool, user: i64, library: i64, missing: i64, q: &str) -> Result<Vec<Candidate>> {
    let m = missing_track(pool, user, library, missing).await?;
    let q = q.trim();
    let (folder, file_name) = m.path.rsplit_once('/').unwrap_or(("", &m.path));
    let tags: sqlx::types::Json<Vec<cdrack_core::tags::TagBag>> =
        sqlx::query_scalar("SELECT tags FROM tracks WHERE id = $1").bind(missing).fetch_one(pool).await?;
    let tag_title = cdrack_core::model::Track::from_tags(&tags.0).title.unwrap_or_default();
    Ok(sqlx::query_as(
        "SELECT t.id, t.path, t.title, t.artist, a.title AS album, to_char(t.created_at, 'YYYY-MM-DD') AS added, \
           (EXISTS (SELECT 1 FROM overlays o WHERE o.track_id = t.id) \
            OR EXISTS (SELECT 1 FROM changes c WHERE c.track_id = t.id)) AS blocked \
         FROM tracks t LEFT JOIN albums a ON a.id = t.album_id \
         WHERE t.library_id = $1 AND t.missing_since IS NULL AND ( \
           CASE WHEN $2 = '' THEN \
             regexp_replace(t.path, '^.*/', '') = $3 \
             OR (CASE WHEN position('/' in t.path) > 0 THEN regexp_replace(t.path, '/[^/]*$', '') ELSE '' END) = $4 \
             OR lower(t.title) IN (lower($5), lower($6)) \
           ELSE t.title ILIKE $7 OR t.path ILIKE $7 END) \
         ORDER BY t.created_at DESC, t.id DESC LIMIT 30",
    )
    .bind(library)
    .bind(q)
    .bind(file_name)
    .bind(folder)
    .bind(m.title.as_deref().unwrap_or(""))
    .bind(&tag_title)
    .bind(like(q))
    .fetch_all(pool)
    .await?)
}

enum Done {
    Ok,
    Refused(IssueError),
}

async fn owner_check(tx: &mut PgConnection, user: i64, library: i64) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM libraries WHERE id = $1 AND owner_id = $2)")
        .bind(library)
        .bind(user)
        .fetch_one(&mut *tx)
        .await
}

struct Relink {
    user: i64,
    library: i64,
    missing: i64,
    target: i64,
}

impl Edit for Relink {
    type Output = Done;

    async fn run(self, tx: &mut Transaction<'_, Postgres>) -> anyhow::Result<(Done, Option<Vec<i64>>)> {
        let refuse = |e| Ok((Done::Refused(e), None));
        if !owner_check(tx, self.user, self.library).await? {
            return refuse(IssueError::NotFound);
        }
        let state: Vec<(i64, bool, bool)> = sqlx::query_as(
            "SELECT t.id, t.missing_since IS NOT NULL, \
               (EXISTS (SELECT 1 FROM overlays o WHERE o.track_id = t.id) \
                OR EXISTS (SELECT 1 FROM changes c WHERE c.track_id = t.id)) \
             FROM tracks t WHERE t.library_id = $1 AND t.id IN ($2, $3) FOR UPDATE OF t",
        )
        .bind(self.library)
        .bind(self.missing)
        .bind(self.target)
        .fetch_all(&mut **tx)
        .await?;
        let get = |id| state.iter().find(|s| s.0 == id);
        match (get(self.missing), get(self.target)) {
            (Some((_, true, _)), Some((_, false, false))) => {}
            (Some((_, true, _)), Some((_, false, true))) => {
                return refuse(IssueError::Refused(
                    "That file's track has edits or history of its own; relinking would lose them. Revert them first.",
                ));
            }
            (Some((_, false, _)), _) => return refuse(IssueError::Refused("That track is not missing any more.")),
            _ => return refuse(IssueError::NotFound),
        }
        // Free the present path (the unique index covers present tracks
        // only), move the file's facts onto the missing track, then drop the
        // newer track: the missing one keeps its id, edits and history.
        sqlx::query("UPDATE tracks SET missing_since = now() WHERE id = $1")
            .bind(self.target)
            .execute(&mut **tx)
            .await?;
        let sets: Vec<String> = scan::file_columns().iter().map(|c| format!("{c} = p.{c}")).collect();
        sqlx::query(&format!(
            "UPDATE tracks m SET {}, missing_since = NULL FROM tracks p WHERE m.id = $1 AND p.id = $2",
            sets.join(", ")
        ))
        .bind(self.missing)
        .bind(self.target)
        .execute(&mut **tx)
        .await?;
        sqlx::query("DELETE FROM tracks WHERE id = $1").bind(self.target).execute(&mut **tx).await?;
        Ok((Done::Ok, Some(vec![self.missing])))
    }
}

/// Relink a missing track to the file a present track holds: the missing
/// track takes the file and keeps its id, edits and history; the present
/// track (which must have no edits or history) goes.
pub async fn relink(
    pool: &PgPool,
    settings: &Settings,
    user: i64,
    library: i64,
    missing: i64,
    target: i64,
) -> Result<()> {
    owned(pool, user, library).await?;
    finish(scan::edit_library(pool, library, settings, Relink { user, library, missing, target }).await?)
}

struct Purge {
    user: i64,
    library: i64,
    track: i64,
}

impl Edit for Purge {
    type Output = Done;

    async fn run(self, tx: &mut Transaction<'_, Postgres>) -> anyhow::Result<(Done, Option<Vec<i64>>)> {
        if !owner_check(tx, self.user, self.library).await? {
            return Ok((Done::Refused(IssueError::NotFound), None));
        }
        let gone = sqlx::query("DELETE FROM tracks WHERE id = $1 AND library_id = $2 AND missing_since IS NOT NULL")
            .bind(self.track)
            .bind(self.library)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        if gone == 0 {
            return Ok((Done::Refused(IssueError::Refused("Only a missing track can be purged.")), None));
        }
        Ok((Done::Ok, Some(Vec::new())))
    }
}

/// Purge a missing track: the track, its edits and its history go for
/// good. The only delete of a track (decision 5).
pub async fn purge(pool: &PgPool, settings: &Settings, user: i64, library: i64, track: i64) -> Result<()> {
    owned(pool, user, library).await?;
    finish(scan::edit_library(pool, library, settings, Purge { user, library, track }).await?)
}

fn finish(l: Locked<Done>) -> Result<()> {
    match l {
        Locked::Busy => Err(IssueError::Busy),
        Locked::Done(Done::Ok, _) => Ok(()),
        Locked::Done(Done::Refused(e), _) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_in_common() {
        let p = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(common_folder(&p(&["A/Rec/CD1/01.flac", "A/Rec/CD2/01.flac"])), "A/Rec");
        assert_eq!(common_folder(&p(&["A/Rec/01.flac"])), "A/Rec");
        assert_eq!(common_folder(&p(&["01.flac"])), "(the library folder)");
        assert_eq!(like("50%_off"), "%50\\%\\_off%");
    }
}
