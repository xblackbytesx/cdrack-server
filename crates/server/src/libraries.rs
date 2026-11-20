//! Libraries, owners and read grants (decision 6), and the admin's
//! read-only views of a library: folders, scans, missing tracks, same-audio
//! pairs, albums with issues.
//!
//! Who reads what: a library's owner and the users with a grant. Admins
//! manage libraries in the admin pages (which show paths and missing files)
//! but browse like anyone else: an admin who wants to listen gives
//! themselves a grant or ownership.

use std::path::{Path, PathBuf};

use sqlx::PgPool;

#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error("A library needs a name (up to 64 characters).")]
    BadName,
    #[error("A library with that name exists.")]
    Exists,
    #[error("Give at least one folder.")]
    NoFolders,
    #[error("{0}")]
    Folder(String),
    #[error("No such library or account.")]
    NotFound,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// One path inside the other (or equal).
fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// A folder the operator declares: absolute, existing, readable, and apart
/// from the cache dir and every other library folder (no derived file
/// inside a library root; no file in two roots).
pub fn check_root(folder: &str, cache_dir: &Path, existing: &[PathBuf]) -> Result<PathBuf, LibraryError> {
    let bad = |m: String| Err(LibraryError::Folder(m));
    let p = Path::new(folder.trim());
    if !p.is_absolute() {
        return bad(format!("{folder}: give the absolute path inside the container (like /music)."));
    }
    let Ok(real) = p.canonicalize() else { return bad(format!("{folder}: not found.")) };
    if !real.is_dir() {
        return bad(format!("{folder}: not a folder."));
    }
    if std::fs::read_dir(&real).is_err() {
        return bad(format!("{folder}: not readable."));
    }
    let cache = cache_dir.canonicalize().unwrap_or_else(|_| cache_dir.to_path_buf());
    if overlap(&real, &cache) {
        return bad(format!("{folder}: overlaps the cache folder {}; keep them apart.", cache.display()));
    }
    if let Some(other) = existing.iter().find(|e| overlap(&real, e)) {
        return bad(format!("{folder}: overlaps the library folder {}.", other.display()));
    }
    Ok(real)
}

async fn taken_roots(pool: &PgPool) -> Result<Vec<PathBuf>, LibraryError> {
    let existing: Vec<String> = sqlx::query_scalar("SELECT path FROM library_roots").fetch_all(pool).await?;
    Ok(existing.into_iter().map(PathBuf::from).collect())
}

pub async fn create(pool: &PgPool, cache_dir: &Path, name: &str, folders: &[&str]) -> Result<i64, LibraryError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(LibraryError::BadName);
    }
    let folders: Vec<&str> = folders.iter().map(|f| f.trim()).filter(|f| !f.is_empty()).collect();
    if folders.is_empty() {
        return Err(LibraryError::NoFolders);
    }
    let mut taken = taken_roots(pool).await?;
    let mut roots = Vec::new();
    for f in folders {
        let real = check_root(f, cache_dir, &taken)?;
        taken.push(real.clone());
        roots.push(real);
    }
    let mut tx = pool.begin().await?;
    let id: i64 = sqlx::query_scalar("INSERT INTO libraries (name) VALUES ($1) RETURNING id")
        .bind(name)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(d) if d.is_unique_violation() => LibraryError::Exists,
            e => e.into(),
        })?;
    for r in &roots {
        sqlx::query("INSERT INTO library_roots (library_id, path) VALUES ($1, $2)")
            .bind(id)
            .bind(r.to_string_lossy().as_ref())
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(id)
}

/// Another folder for an existing library. Removing a folder is not
/// offered: its tracks carry history (decision 5); that comes with the
/// explicit purge.
pub async fn add_folder(pool: &PgPool, cache_dir: &Path, id: i64, folder: &str) -> Result<(), LibraryError> {
    let real = check_root(folder, cache_dir, &taken_roots(pool).await?)?;
    sqlx::query("INSERT INTO library_roots (library_id, path) VALUES ($1, $2)")
        .bind(id)
        .bind(real.to_string_lossy().as_ref())
        .execute(pool)
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(d) if d.is_foreign_key_violation() => LibraryError::NotFound,
            e => e.into(),
        })?;
    Ok(())
}

/// Set or clear the owner. The owner needs no grant; an existing grant for
/// them is dropped as redundant.
pub async fn set_owner(pool: &PgPool, id: i64, owner: Option<i64>) -> Result<(), LibraryError> {
    let mut tx = pool.begin().await?;
    let n = sqlx::query("UPDATE libraries SET owner_id = $2 WHERE id = $1")
        .bind(id)
        .bind(owner)
        .execute(&mut *tx)
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(d) if d.is_foreign_key_violation() => LibraryError::NotFound,
            e => e.into(),
        })?
        .rows_affected();
    if n == 0 {
        return Err(LibraryError::NotFound);
    }
    if let Some(o) = owner {
        sqlx::query("DELETE FROM library_grants WHERE library_id = $1 AND user_id = $2")
            .bind(id)
            .bind(o)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn grant(pool: &PgPool, id: i64, user: i64) -> Result<(), LibraryError> {
    sqlx::query(
        "INSERT INTO library_grants (library_id, user_id) SELECT $1, $2 \
         WHERE NOT EXISTS (SELECT 1 FROM libraries WHERE id = $1 AND owner_id = $2) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(user)
    .execute(pool)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(d) if d.is_foreign_key_violation() => LibraryError::NotFound,
        e => e.into(),
    })?;
    Ok(())
}

pub async fn revoke(pool: &PgPool, id: i64, user: i64) -> Result<(), LibraryError> {
    sqlx::query("DELETE FROM library_grants WHERE library_id = $1 AND user_id = $2")
        .bind(id)
        .bind(user)
        .execute(pool)
        .await?;
    Ok(())
}

/// The libraries a user may read: owned or granted. Browsing, search and
/// streaming (steps 6 and 7) filter through this.
pub async fn readable(pool: &PgPool, user: i64) -> Result<Vec<i64>, LibraryError> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM libraries WHERE owner_id = $1 \
         UNION SELECT library_id FROM library_grants WHERE user_id = $1 ORDER BY 1",
    )
    .bind(user)
    .fetch_all(pool)
    .await?)
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Summary {
    pub id: i64,
    pub name: String,
    pub owner_id: Option<i64>,
    pub owner: Option<String>,
    pub folders: Vec<String>,
    pub tracks: i64,
    pub missing: i64,
    pub albums: i64,
    pub last_scan: Option<String>,
    pub scanning: bool,
}

const SUMMARY: &str = "SELECT l.id, l.name, l.owner_id, u.display_name AS owner, \
    coalesce((SELECT array_agg(path ORDER BY id) FROM library_roots r WHERE r.library_id = l.id), '{}') AS folders, \
    (SELECT count(*) FROM tracks t WHERE t.library_id = l.id AND t.missing_since IS NULL) AS tracks, \
    (SELECT count(*) FROM tracks t WHERE t.library_id = l.id AND t.missing_since IS NOT NULL) AS missing, \
    (SELECT count(*) FROM albums a WHERE a.library_id = l.id) AS albums, \
    (SELECT s.state || ' ' || to_char(s.started_at, 'YYYY-MM-DD HH24:MI') FROM scans s \
       WHERE s.library_id = l.id ORDER BY s.id DESC LIMIT 1) AS last_scan, \
    EXISTS (SELECT 1 FROM scans s WHERE s.library_id = l.id AND s.state = 'running') AS scanning \
    FROM libraries l LEFT JOIN users u ON u.id = l.owner_id";

pub async fn list(pool: &PgPool) -> Result<Vec<Summary>, LibraryError> {
    Ok(sqlx::query_as(&format!("{SUMMARY} ORDER BY l.name")).fetch_all(pool).await?)
}

/// The libraries one user reads, for their home page.
pub async fn list_readable(pool: &PgPool, user: i64) -> Result<Vec<Summary>, LibraryError> {
    Ok(sqlx::query_as(&format!(
        "{SUMMARY} WHERE l.owner_id = $1 OR EXISTS \
         (SELECT 1 FROM library_grants g WHERE g.library_id = l.id AND g.user_id = $1) ORDER BY l.name"
    ))
    .bind(user)
    .fetch_all(pool)
    .await?)
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Grantee {
    pub id: i64,
    pub name: String,
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ScanRow {
    pub state: String,
    pub started: String,
    pub finished: Option<String>,
    pub files_seen: i32,
    pub identified: i32,
    pub new_tracks: i32,
    pub retagged: i32,
    pub moved: i32,
    pub returned: i32,
    pub went_missing: i32,
    pub unreadable: i32,
    pub albums: i32,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct MissingRow {
    pub path: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub since: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueRow {
    pub album: String,
    pub issues: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detail {
    pub summary: Summary,
    pub grantees: Vec<Grantee>,
    pub scans: Vec<ScanRow>,
    pub missing: Vec<MissingRow>,
    /// Paths per group of present tracks with the same audio.
    pub same_audio: Vec<Vec<String>>,
    pub issues: Vec<IssueRow>,
}

/// Album issues (core's `Issue`, as stored) in words.
pub fn describe_issues(v: &serde_json::Value) -> String {
    let Some(list) = v.as_array() else { return String::new() };
    let nums = |x: &serde_json::Value| {
        x.as_array().map(|a| a.iter().filter_map(|n| n.as_u64()).map(|n| n.to_string()).collect::<Vec<_>>().join(", "))
    };
    list.iter()
        .map(|i| match i {
            serde_json::Value::String(s) => match s.as_str() {
                "DiscTotalsDisagree" => "tracks disagree on the number of discs".to_string(),
                "DiscsFromFolders" => "disc numbers taken from folder names or titles".to_string(),
                "SameReleaseElsewhere" => "the same release is also in another folder".to_string(),
                other => other.to_string(),
            },
            serde_json::Value::Object(o) => match o.iter().next() {
                Some((k, val)) if k == "MissingDiscs" => format!("missing discs {}", nums(val).unwrap_or_default()),
                Some((k, val)) if k == "UnnumberedTracks" => format!("{} tracks without a number", val),
                Some((k, val)) if k == "MissingTracks" => {
                    format!("disc {} misses tracks {}", val["disc"], nums(&val["tracks"]).unwrap_or_default())
                }
                Some((k, val)) if k == "DuplicatePosition" => {
                    format!("two tracks at disc {} track {}", val["disc"], val["track"])
                }
                Some((k, _)) => k.clone(),
                None => String::new(),
            },
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

pub async fn detail(pool: &PgPool, id: i64) -> Result<Detail, LibraryError> {
    let summary: Summary = sqlx::query_as(&format!("{SUMMARY} WHERE l.id = $1"))
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(LibraryError::NotFound)?;
    let grantees = sqlx::query_as(
        "SELECT u.id, u.name, u.display_name FROM library_grants g JOIN users u ON u.id = g.user_id \
         WHERE g.library_id = $1 ORDER BY u.name",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    let scans = sqlx::query_as(
        "SELECT state, to_char(started_at, 'YYYY-MM-DD HH24:MI:SS') AS started, \
         to_char(finished_at, 'HH24:MI:SS') AS finished, files_seen, identified, new_tracks, retagged, moved, \
         returned, went_missing, unreadable, albums, error FROM scans WHERE library_id = $1 ORDER BY id DESC LIMIT 10",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    let missing = sqlx::query_as(
        "SELECT r.path || '/' || t.path AS path, t.title, t.artist, to_char(t.missing_since, 'YYYY-MM-DD') AS since \
         FROM tracks t JOIN library_roots r ON r.id = t.root_id \
         WHERE t.library_id = $1 AND t.missing_since IS NOT NULL ORDER BY t.missing_since DESC, path LIMIT 500",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    let same_audio: Vec<Vec<String>> = sqlx::query_scalar(
        "SELECT array_agg(r.path || '/' || t.path ORDER BY t.path) FROM tracks t JOIN library_roots r ON r.id = t.root_id \
         WHERE t.library_id = $1 AND t.missing_since IS NULL GROUP BY t.identity HAVING count(*) > 1 \
         ORDER BY 1 LIMIT 500",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    let rows: Vec<(Option<String>, Option<String>, serde_json::Value)> = sqlx::query_as(
        "SELECT title, artist_name, issues FROM albums WHERE library_id = $1 AND issues <> '[]'::jsonb \
         ORDER BY artist_name NULLS LAST, title NULLS LAST LIMIT 500",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    let issues = rows
        .into_iter()
        .map(|(title, artist, v)| IssueRow {
            album: format!(
                "{} - {}",
                artist.unwrap_or_else(|| "Various".into()),
                title.unwrap_or_else(|| "(no album tag)".into())
            ),
            issues: describe_issues(&v),
        })
        .collect();
    Ok(Detail { summary, grantees, scans, missing, same_audio, issues })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots_are_checked() {
        let base = std::env::temp_dir().join(format!("cdrack-roots-{}", uuid::Uuid::new_v4().simple()));
        let music = base.join("music");
        let cache = base.join("cache");
        std::fs::create_dir_all(music.join("flac")).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        let m = music.to_str().unwrap();
        assert!(check_root("music", &cache, &[]).is_err(), "relative");
        assert!(check_root(base.join("nope").to_str().unwrap(), &cache, &[]).is_err());
        let real = check_root(m, &cache, &[]).unwrap();
        assert!(check_root(music.join("flac").to_str().unwrap(), &cache, std::slice::from_ref(&real)).is_err());
        assert!(check_root(base.to_str().unwrap(), &cache, &[]).is_err(), "contains the cache");
        assert!(check_root(cache.to_str().unwrap(), &cache, &[]).is_err(), "is the cache");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn issues_in_words() {
        let v = serde_json::json!([
            {"MissingDiscs": [2, 3]},
            {"MissingTracks": {"disc": 1, "tracks": [4]}},
            {"DuplicatePosition": {"disc": 1, "track": 3}},
            "DiscTotalsDisagree",
            {"UnnumberedTracks": 2}
        ]);
        assert_eq!(
            describe_issues(&v),
            "missing discs 2, 3; disc 1 misses tracks 4; two tracks at disc 1 track 3; \
             tracks disagree on the number of discs; 2 tracks without a number"
        );
        assert_eq!(describe_issues(&serde_json::json!([])), "");
    }
}
