//! Lyrics as `.lrc` files beside the music (decision 87): "Save lyrics as
//! .lrc files" on the write page writes the lyrics a song shows from
//! CDRack only (LRCLIB's, or the owner's own text) next to it, named as the
//! song (`01 Song.flac` gets `01 Song.lrc`, the name the scanner and other
//! players read). Synced lyrics keep their timings; plain ones are plain
//! lines, which read back as plain. Songs whose lyrics come from their
//! files (embedded, or an `.lrc` already there) are left alone, except
//! that the owner's own text replaces an `.lrc` holding something else, and
//! synced lyrics from LRCLIB shown over plain lyrics of the song's own
//! (decision 89) replace a plain `.lrc`.
//!
//! Journaled like the cover files (`write_files`): the bytes before (none:
//! no file) and a hash of what was written; Undo puts it back, refusing a
//! file changed since; a crash is settled at the next start. The catalog
//! follows at once (the song's sidecar row, as a scan would make it).

use std::fs;
use std::path::{Path, PathBuf};

use sqlx::PgPool;

use crate::write;

/// A song whose lyrics live only in CDRack.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Pending {
    pub track_id: i64,
    pub root_id: i64,
    pub root: String,
    pub path: String,
    pub title: String,
    /// `owner` or `lrclib`.
    pub source: String,
    pub text: String,
}

/// The library's songs to write an `.lrc` for, in path order.
pub async fn pending(pool: &PgPool, library: i64) -> sqlx::Result<Vec<Pending>> {
    sqlx::query_as(
        "SELECT t.id AS track_id, t.root_id, r.path AS root, t.path, coalesce(t.title, '') AS title, \
           CASE WHEN o.text IS NOT NULL THEN 'owner' ELSE 'lrclib' END AS source, \
           coalesce(o.text, lr.text) AS text \
         FROM tracks t JOIN library_roots r ON r.id = t.root_id \
         LEFT JOIN lyrics o ON o.track_id = t.id AND o.source = 'owner' \
         LEFT JOIN lyrics lr ON lr.track_id = t.id AND lr.source = 'lrclib' \
         LEFT JOIN lyrics sc ON sc.track_id = t.id AND sc.source = 'sidecar' \
         WHERE t.library_id = $1 AND t.missing_since IS NULL AND ( \
           (o.text IS NOT NULL AND trim(o.text) <> '' AND sc.text IS DISTINCT FROM o.text) \
           OR (o.track_id IS NULL AND lr.text IS NOT NULL AND trim(lr.text) <> '' AND ( \
               (sc.track_id IS NULL AND t.lyrics IS NULL) \
               OR (lr.text ~ '\\[\\d+:\\d+' AND t.lyrics IS DISTINCT FROM 'synced' \
                   AND coalesce(sc.text, '') !~ '\\[\\d+:\\d+')))) \
         ORDER BY t.path",
    )
    .bind(library)
    .fetch_all(pool)
    .await
}

/// What the file holds: the text, ending in a newline.
pub fn contents(text: &str) -> Vec<u8> {
    let mut t = text.replace("\r\n", "\n");
    if !t.ends_with('\n') {
        t.push('\n');
    }
    t.into_bytes()
}

/// The `.lrc` beside a song: its name with the extension replaced.
pub fn lrc_for(song: &Path) -> PathBuf {
    song.with_extension("lrc")
}

/// Write the library's pending `.lrc` files: how many were written, and
/// the songs skipped with why.
pub async fn write_all(pool: &PgPool, batch: i64, library: i64) -> anyhow::Result<(usize, Vec<(String, String)>)> {
    let (mut written, mut skipped) = (0, Vec::new());
    for p in pending(pool, library).await? {
        let who = format!("{} ({})", p.title, p.path);
        match write_one(pool, batch, &p).await {
            Ok(true) => written += 1,
            Ok(false) => {}
            Err(e) => skipped.push((who, format!("lyrics file: {e:#}"))),
        }
    }
    Ok((written, skipped))
}

/// One song. `Ok(false)`: the file already holds these lyrics.
async fn write_one(pool: &PgPool, batch: i64, p: &Pending) -> anyhow::Result<bool> {
    let root = PathBuf::from(&p.root);
    let song = crate::writeback::inside(&root, &p.path).map_err(anyhow::Error::msg)?;
    let at = lrc_for(&song);
    anyhow::ensure!(at != song, "the song itself is an .lrc file");
    let bytes = contents(&p.text);
    let before: Option<Vec<u8>> = match fs::symlink_metadata(&at) {
        Ok(m) if m.file_type().is_file() => Some(fs::read(&at)?),
        Ok(_) => anyhow::bail!("{} is not a plain file", at.display()),
        Err(_) => None,
    };
    if before.as_deref() == Some(bytes.as_slice()) {
        return Ok(false);
    }
    let rel = at.strip_prefix(root.canonicalize()?)?.to_string_lossy().to_string();
    let temp = write::temp_path(&at);
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO write_files (batch_id, root_id, path, action, temp_path, bytes_before, sha256_after) \
         VALUES ($1, $2, $3, 'write', $4, $5, $6) RETURNING id",
    )
    .bind(batch)
    .bind(p.root_id)
    .bind(&rel)
    .bind(temp.to_string_lossy().to_string())
    .bind(&before)
    .bind(write::sha256(&bytes))
    .fetch_one(pool)
    .await?;
    let perms = fs::metadata(&song)?.permissions();
    let (path, data) = (at.clone(), bytes.clone());
    let done = tokio::task::spawn_blocking(move || crate::cover_files::place(&path, &temp, &data, perms)).await?;
    let (state, error) = match &done {
        Ok(()) => ("done", None),
        Err(e) => ("failed", Some(format!("{e:#}"))),
    };
    sqlx::query("UPDATE write_files SET state = $2, error = $3, temp_path = NULL WHERE id = $1")
        .bind(id)
        .bind(state)
        .bind(error)
        .execute(pool)
        .await?;
    done?;
    // The catalog follows the file, as the next scan would.
    let meta = fs::metadata(&at)?;
    sqlx::query(
        "INSERT INTO lyrics (track_id, source, text, sidecar_size, sidecar_mtime) VALUES ($1, 'sidecar', $2, $3, $4) \
         ON CONFLICT (track_id, source) DO UPDATE SET text = EXCLUDED.text, sidecar_size = EXCLUDED.sidecar_size, \
           sidecar_mtime = EXCLUDED.sidecar_mtime, updated_at = now()",
    )
    .bind(p.track_id)
    .bind(&p.text)
    .bind(meta.len() as i64)
    .bind(crate::walk::mtime_ns(&meta))
    .execute(pool)
    .await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_as_the_song_ending_in_a_newline() {
        assert_eq!(lrc_for(Path::new("/m/A/01 Song.flac")), Path::new("/m/A/01 Song.lrc"));
        assert_eq!(lrc_for(Path::new("/m/A/Track.Name.mp3")), Path::new("/m/A/Track.Name.lrc"));
        assert_eq!(contents("[00:01.00]One\r\n[00:02.00]Two"), b"[00:01.00]One\n[00:02.00]Two\n");
        assert_eq!(contents("Plain\n"), b"Plain\n");
    }
}
