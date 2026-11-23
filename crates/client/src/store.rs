//! The phone's SQLite store: the mirrored catalog (decision 59), the
//! playlists and likes, the listen queue and the downloads. Migrations are
//! numbered by `user_version`; each runs once, in order, in a transaction.

use rusqlite::Connection;

use crate::Result;

const MIGRATIONS: &[&str] = &[
    // 1: everything of phase 4 step 3.
    "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
     CREATE TABLE libraries (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
     CREATE TABLE albums (
         id INTEGER PRIMARY KEY,
         library INTEGER NOT NULL,
         title TEXT,
         artist TEXT,
         sort_title TEXT NOT NULL DEFAULT '',
         sort_artist TEXT NOT NULL DEFAULT '',
         year INTEGER,
         added_ms INTEGER NOT NULL DEFAULT 0,
         cover TEXT,
         accent TEXT,
         track_count INTEGER NOT NULL DEFAULT 0,
         duration_ms INTEGER NOT NULL DEFAULT 0,
         search TEXT NOT NULL DEFAULT '',
         data TEXT NOT NULL);
     CREATE INDEX albums_library ON albums (library);
     CREATE INDEX albums_added ON albums (added_ms DESC);
     CREATE INDEX albums_title ON albums (sort_title);
     CREATE INDEX albums_artist ON albums (sort_artist, year);
     CREATE TABLE tracks (
         id INTEGER PRIMARY KEY,
         library INTEGER NOT NULL,
         album_id INTEGER,
         disc INTEGER,
         position INTEGER,
         title TEXT,
         artist TEXT,
         duration_ms INTEGER,
         size INTEGER NOT NULL DEFAULT 0,
         missing INTEGER NOT NULL DEFAULT 0,
         audio_id TEXT NOT NULL,
         search TEXT NOT NULL DEFAULT '',
         data TEXT NOT NULL);
     CREATE INDEX tracks_album ON tracks (album_id, disc, position);
     CREATE INDEX tracks_library ON tracks (library);
     CREATE TABLE artists (id INTEGER PRIMARY KEY, name TEXT NOT NULL, sort TEXT, search TEXT NOT NULL DEFAULT '');
     CREATE TABLE album_artists (album INTEGER NOT NULL, position INTEGER NOT NULL, artist INTEGER NOT NULL,
         PRIMARY KEY (album, position));
     CREATE INDEX album_artists_artist ON album_artists (artist);
     CREATE TABLE track_artists (track INTEGER NOT NULL, position INTEGER NOT NULL, artist INTEGER NOT NULL,
         PRIMARY KEY (track, position));
     CREATE INDEX track_artists_artist ON track_artists (artist);
     CREATE TABLE playlists (id INTEGER PRIMARY KEY, data TEXT NOT NULL, version TEXT NOT NULL,
         -- The version whose entries are stored (null: none yet).
         fetched TEXT);
     CREATE TABLE playlist_entries (playlist INTEGER NOT NULL, position INTEGER NOT NULL, entry INTEGER NOT NULL,
         track INTEGER NOT NULL, added_by TEXT, PRIMARY KEY (playlist, position));
     CREATE TABLE likes (kind TEXT NOT NULL CHECK (kind IN ('track', 'album')), id INTEGER NOT NULL,
         position INTEGER NOT NULL, PRIMARY KEY (kind, id));
     -- Listens waiting to be sent (decision 67).
     CREATE TABLE listens (id TEXT PRIMARY KEY, track INTEGER NOT NULL, started_at INTEGER NOT NULL,
         played_ms INTEGER NOT NULL);
     -- What the person asked to keep on the phone: an album, a playlist,
     -- or their liked songs (id 0), at a quality.
     CREATE TABLE download_targets (kind TEXT NOT NULL CHECK (kind IN ('album', 'playlist', 'liked')),
         id INTEGER NOT NULL, quality TEXT NOT NULL CHECK (quality IN ('original', 'opus', 'mp3')),
         PRIMARY KEY (kind, id));
     -- Files on the phone. `state`: partial (a .part file, `sha256` the
     -- server's at the start), done, or failed (`error`, `attempts`).
     CREATE TABLE downloads (track INTEGER NOT NULL, quality TEXT NOT NULL, state TEXT NOT NULL,
         path TEXT NOT NULL, bytes INTEGER NOT NULL DEFAULT 0, sha256 TEXT NOT NULL DEFAULT '',
         content_type TEXT NOT NULL DEFAULT '', opus_samples INTEGER, opus_padding INTEGER,
         audio_id TEXT NOT NULL DEFAULT '', attempts INTEGER NOT NULL DEFAULT 0, error TEXT,
         updated_ms INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (track, quality));",
];

/// Open (or create) the store and bring its schema up to date.
pub fn open(path: &std::path::Path) -> Result<Connection> {
    let mut conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    migrate(&mut conn)?;
    Ok(conn)
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let have: usize = conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? as usize;
    if have > MIGRATIONS.len() {
        return Err(crate::ClientError::Storage(format!(
            "the store is from a newer app (schema {have}, this app knows {})",
            MIGRATIONS.len()
        )));
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(have) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
    }
    Ok(())
}

pub fn get_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    use rusqlite::OptionalExtension as _;
    Ok(conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0)).optional()?)
}

pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        [key, value],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_once_and_refuses_a_newer_store() {
        let dir = std::env::temp_dir().join(format!("cdrack-store-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("s.db");
        let c = open(&p).unwrap();
        set_meta(&c, "k", "v").unwrap();
        drop(c);
        let c = open(&p).unwrap();
        assert_eq!(get_meta(&c, "k").unwrap().as_deref(), Some("v"), "a second open keeps the data");
        c.pragma_update(None, "user_version", 99).unwrap();
        drop(c);
        assert!(open(&p).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
