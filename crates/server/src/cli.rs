//! Operator commands. Libraries are declared here until the admin pages
//! (step 4) take over; roots are folders the operator mounted (decision 4).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use sqlx::PgPool;

use crate::scan::{self, Outcome, Settings};

pub const USAGE: &str = "\
commands:
  serve                              run the server (default)
  library add <name> <folder>...     declare a library and its folders
  library list                       libraries, folders, counts, last scan
  scan [<library>]                   scan one library (name or id) or all
  report <folder>                    structure-only report of a music folder (no database)";

pub async fn run(pool: &PgPool, settings: &Settings, args: &[&str]) -> Result<String> {
    match args {
        ["library", "add", name, folders @ ..] if !folders.is_empty() => {
            library_add(pool, &settings.cache_dir, name, folders).await
        }
        ["library", "list"] => library_list(pool).await,
        ["scan"] => {
            scan::scan_all(pool, settings).await?;
            library_list(pool).await
        }
        ["scan", which] => {
            let id = resolve(pool, which).await?;
            match scan::scan_library(pool, id, settings).await? {
                Outcome::Busy => Ok("another scan of this library is running; try again when it is done".into()),
                Outcome::Done(s) => Ok(format!(
                    "scanned: {} files, {} read, {} new, {} retagged, {} moved, {} back, {} missing, \
                     {} unreadable, {} albums",
                    s.files_seen,
                    s.identified,
                    s.new_tracks,
                    s.retagged,
                    s.moved,
                    s.returned,
                    s.went_missing,
                    s.unreadable,
                    s.albums
                )),
            }
        }
        _ => bail!("{USAGE}"),
    }
}

async fn resolve(pool: &PgPool, which: &str) -> Result<i64> {
    let id: Option<i64> = sqlx::query_scalar("SELECT id FROM libraries WHERE name = $1 OR id::text = $1")
        .bind(which)
        .fetch_optional(pool)
        .await?;
    id.with_context(|| format!("no library {which:?}; see `library list`"))
}

/// One path inside the other (or equal).
fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// A folder the operator declares: absolute, existing, readable, and
/// apart from the cache dir and every other library folder (no derived
/// file inside a library root; no file in two roots).
pub fn check_root(folder: &str, cache_dir: &Path, existing: &[PathBuf]) -> Result<PathBuf> {
    let p = Path::new(folder);
    if !p.is_absolute() {
        bail!("{folder}: give the absolute path inside the container (like /music)");
    }
    let real = p.canonicalize().with_context(|| format!("{folder}: not found"))?;
    if !real.is_dir() {
        bail!("{folder}: not a folder");
    }
    std::fs::read_dir(&real).with_context(|| format!("{folder}: not readable"))?;
    let cache = cache_dir.canonicalize().unwrap_or_else(|_| cache_dir.to_path_buf());
    if overlap(&real, &cache) {
        bail!("{folder}: overlaps the cache folder {}; keep them apart", cache.display());
    }
    if let Some(other) = existing.iter().find(|e| overlap(&real, e)) {
        bail!("{folder}: overlaps the library folder {}", other.display());
    }
    Ok(real)
}

async fn library_add(pool: &PgPool, cache_dir: &Path, name: &str, folders: &[&str]) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        bail!("a library needs a name");
    }
    let existing: Vec<String> = sqlx::query_scalar("SELECT path FROM library_roots").fetch_all(pool).await?;
    let mut taken: Vec<PathBuf> = existing.into_iter().map(PathBuf::from).collect();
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
            sqlx::Error::Database(d) if d.is_unique_violation() => anyhow::anyhow!("a library named {name:?} exists"),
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
    Ok(format!("library {id} {name:?} with {} folder(s); run `scan {id}` or wait for the scheduled scan", roots.len()))
}

async fn library_list(pool: &PgPool) -> Result<String> {
    type Row = (i64, String, String, i64, i64, i64, Option<String>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT l.id, l.name, \
           coalesce((SELECT string_agg(path, ', ' ORDER BY id) FROM library_roots r WHERE r.library_id = l.id), ''), \
           (SELECT count(*) FROM tracks t WHERE t.library_id = l.id AND t.missing_since IS NULL), \
           (SELECT count(*) FROM tracks t WHERE t.library_id = l.id AND t.missing_since IS NOT NULL), \
           (SELECT count(*) FROM albums a WHERE a.library_id = l.id), \
           (SELECT s.state || ' ' || to_char(s.started_at, 'YYYY-MM-DD HH24:MI') || \
                   coalesce(': ' || s.error, '') \
              FROM scans s WHERE s.library_id = l.id ORDER BY s.id DESC LIMIT 1) \
         FROM libraries l ORDER BY l.id",
    )
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Ok("no libraries yet; add one with `library add <name> <folder>`".into());
    }
    Ok(rows
        .into_iter()
        .map(|(id, name, roots, tracks, missing, albums, last)| {
            format!(
                "{id} {name}: {tracks} tracks ({missing} missing), {albums} albums\n   folders: {roots}\n   last scan: {}",
                last.unwrap_or_else(|| "never".into())
            )
        })
        .collect::<Vec<_>>()
        .join("\n"))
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
        assert!(
            check_root(music.join("flac").to_str().unwrap(), &cache, std::slice::from_ref(&real)).is_err(),
            "nested"
        );
        assert!(check_root(base.to_str().unwrap(), &cache, &[]).is_err(), "contains the cache");
        assert!(check_root(cache.to_str().unwrap(), &cache, &[]).is_err(), "is the cache");
        std::fs::remove_dir_all(&base).unwrap();
    }
}
