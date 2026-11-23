//! Keeping the store in step with the server (decision 59, the server's
//! decision 72): pages of changes applied one transaction each, the cursor
//! saved with them (an interrupted sync resumes where it stopped);
//! libraries no longer listed leave the phone with their downloads;
//! playlists and likes fetched when their versions moved.

use cdrack_core::api::{self, Kind};
use cdrack_core::normalize::fold;
use rusqlite::{Transaction, params};

use crate::{Client, Result, json, store};

/// What one sync did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub pages: u32,
    pub albums: u32,
    pub tracks: u32,
    /// Albums and tracks removed (gone on the server or their library).
    pub removed: u32,
    /// Libraries no longer readable, dropped with everything in them.
    pub libraries_dropped: u32,
    pub playlists_fetched: u32,
    pub likes_fetched: bool,
    /// Downloaded files deleted because nothing wants them any more.
    pub files_deleted: u32,
}

impl Client {
    /// Bring the store up to date. Safe to interrupt: each page is applied
    /// with its cursor in one transaction.
    pub async fn sync(&self) -> Result<Report> {
        let mut report = Report::default();
        let mut libraries: Vec<api::Library>;
        let mut playlists: Vec<api::PlaylistSummary>;
        let mut likes_version: String;
        loop {
            let cursor = store::get_meta(&self.db(), "cursor")?.unwrap_or_default();
            let page: api::SyncPage = json(self.get("/sync").query(&[("cursor", &cursor)]).send().await?).await?;
            {
                let mut db = self.db();
                let tx = db.transaction()?;
                apply(&tx, &page, &mut report)?;
                tx.execute("INSERT INTO meta (key, value) VALUES ('cursor', ?1) ON CONFLICT (key) DO UPDATE SET value = excluded.value", [&page.cursor])?;
                tx.commit()?;
            }
            report.pages += 1;
            libraries = page.libraries;
            playlists = page.playlists;
            likes_version = page.likes_version;
            if !page.more {
                break;
            }
        }
        report.libraries_dropped = self.keep_libraries(&libraries, &mut report)?;
        self.sync_playlists(&playlists, &mut report).await?;
        if store::get_meta(&self.db(), "likes_version")?.as_deref() != Some(likes_version.as_str()) {
            let likes: api::Likes = json(self.get("/likes").send().await?).await?;
            let mut db = self.db();
            let tx = db.transaction()?;
            tx.execute("DELETE FROM likes", [])?;
            for (i, id) in likes.tracks.iter().enumerate() {
                tx.execute("INSERT INTO likes (kind, id, position) VALUES ('track', ?1, ?2)", params![id, i as i64])?;
            }
            for (i, id) in likes.albums.iter().enumerate() {
                tx.execute("INSERT INTO likes (kind, id, position) VALUES ('album', ?1, ?2)", params![id, i as i64])?;
            }
            tx.execute(
                "INSERT INTO meta (key, value) VALUES ('likes_version', ?1) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [&likes_version],
            )?;
            tx.commit()?;
            report.likes_fetched = true;
        }
        report.files_deleted = self.prune()?;
        Ok(report)
    }

    /// Drop libraries the account no longer reads (decision 59).
    fn keep_libraries(&self, libraries: &[api::Library], report: &mut Report) -> Result<u32> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let keep: Vec<i64> = libraries.iter().map(|l| l.id).collect();
        let had: Vec<i64> = {
            let mut st = tx.prepare("SELECT DISTINCT library FROM albums UNION SELECT DISTINCT library FROM tracks UNION SELECT id FROM libraries")?;
            st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        let mut dropped = 0;
        for l in had.into_iter().filter(|l| !keep.contains(l)) {
            tx.execute("DELETE FROM track_artists WHERE track IN (SELECT id FROM tracks WHERE library = ?1)", [l])?;
            tx.execute("DELETE FROM album_artists WHERE album IN (SELECT id FROM albums WHERE library = ?1)", [l])?;
            report.removed += tx.execute("DELETE FROM tracks WHERE library = ?1", [l])? as u32;
            report.removed += tx.execute("DELETE FROM albums WHERE library = ?1", [l])? as u32;
            dropped += 1;
        }
        tx.execute("DELETE FROM libraries", [])?;
        for l in libraries {
            tx.execute("INSERT INTO libraries (id, name) VALUES (?1, ?2)", params![l.id, l.name])?;
        }
        if dropped > 0 {
            tx.execute("DELETE FROM artists WHERE id NOT IN (SELECT artist FROM album_artists UNION SELECT artist FROM track_artists)", [])?;
        }
        tx.commit()?;
        Ok(dropped)
    }

    async fn sync_playlists(&self, list: &[api::PlaylistSummary], report: &mut Report) -> Result<()> {
        let stale: Vec<i64> = {
            let mut db = self.db();
            let tx = db.transaction()?;
            let ids: Vec<i64> = list.iter().map(|p| p.id).collect();
            let gone: Vec<i64> = {
                let mut st = tx.prepare("SELECT id FROM playlists")?;
                st.query_map([], |r| r.get::<_, i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for id in gone.into_iter().filter(|id| !ids.contains(id)) {
                tx.execute("DELETE FROM playlist_entries WHERE playlist = ?1", [id])?;
                tx.execute("DELETE FROM playlists WHERE id = ?1", [id])?;
                tx.execute("DELETE FROM download_targets WHERE kind = 'playlist' AND id = ?1", [id])?;
            }
            for p in list {
                tx.execute(
                    "INSERT INTO playlists (id, data, version) VALUES (?1, ?2, ?3) \
                     ON CONFLICT (id) DO UPDATE SET data = excluded.data, version = excluded.version",
                    params![p.id, serde_json::to_string(p)?, p.version],
                )?;
            }
            let mut st = tx.prepare("SELECT id FROM playlists WHERE fetched IS NOT version")?;
            let stale = st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
            drop(st);
            tx.commit()?;
            stale
        };
        for id in stale {
            self.fetch_playlist(id).await?;
            report.playlists_fetched += 1;
        }
        Ok(())
    }

    /// Fetch a playlist's songs now (a smart playlist's follow plays: the
    /// app calls this when one is shown).
    pub async fn fetch_playlist(&self, id: i64) -> Result<()> {
        let version: Option<String> = {
            use rusqlite::OptionalExtension as _;
            self.db().query_row("SELECT version FROM playlists WHERE id = ?1", [id], |r| r.get(0)).optional()?
        };
        let p: api::PlaylistEntries = match json(self.get(&format!("/playlists/{id}")).send().await?).await {
            Ok(p) => p,
            // Gone or no longer shared: the next sync's list drops it.
            Err(crate::ClientError::Server { status: 404, .. }) => return Ok(()),
            Err(e) => return Err(e),
        };
        let mut db = self.db();
        let tx = db.transaction()?;
        tx.execute("DELETE FROM playlist_entries WHERE playlist = ?1", [id])?;
        for (i, e) in p.entries.iter().enumerate() {
            tx.execute(
                "INSERT INTO playlist_entries (playlist, position, entry, track, added_by) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, i as i64, e.entry, e.track, e.added_by],
            )?;
        }
        tx.execute("UPDATE playlists SET fetched = ?2 WHERE id = ?1", params![id, version])?;
        tx.commit()?;
        Ok(())
    }
}

fn apply(tx: &Transaction<'_>, page: &api::SyncPage, report: &mut Report) -> Result<()> {
    for c in &page.changes {
        match (c.kind, &c.data) {
            (Kind::Album, Some(d)) => {
                let a: api::Album = serde_json::from_value(d.clone())?;
                tx.execute(
                    "INSERT OR REPLACE INTO albums (id, library, title, artist, sort_title, sort_artist, year, added_ms, \
                     cover, accent, track_count, duration_ms, search, data) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                    params![
                        a.id,
                        a.library,
                        a.title,
                        a.artist,
                        a.sort_title,
                        a.sort_artist,
                        a.year,
                        a.added_ms,
                        a.cover,
                        a.accent,
                        a.track_count,
                        a.duration_ms,
                        fold(&format!("{} {}", a.title.as_deref().unwrap_or(""), a.artist.as_deref().unwrap_or(""))),
                        d.to_string()
                    ],
                )?;
                tx.execute("DELETE FROM album_artists WHERE album = ?1", [a.id])?;
                for (i, ar) in a.artists.iter().enumerate() {
                    upsert_artist(tx, ar)?;
                    tx.execute(
                        "INSERT INTO album_artists (album, position, artist) VALUES (?1, ?2, ?3)",
                        params![a.id, i as i64, ar.id],
                    )?;
                }
                report.albums += 1;
            }
            (Kind::Track, Some(d)) => {
                let t: api::Track = serde_json::from_value(d.clone())?;
                tx.execute(
                    "INSERT OR REPLACE INTO tracks (id, library, album_id, disc, position, title, artist, duration_ms, \
                     size, missing, audio_id, search, data) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    params![
                        t.id,
                        t.library,
                        t.album_id,
                        t.album_disc,
                        t.album_position,
                        t.title,
                        t.artist,
                        t.duration_ms,
                        t.size,
                        t.missing,
                        t.audio_id,
                        fold(&format!(
                            "{} {} {}",
                            t.title.as_deref().unwrap_or(""),
                            t.artist.as_deref().unwrap_or(""),
                            t.album.as_deref().unwrap_or("")
                        )),
                        d.to_string()
                    ],
                )?;
                tx.execute("DELETE FROM track_artists WHERE track = ?1", [t.id])?;
                for (i, ar) in t.artists.iter().enumerate() {
                    upsert_artist(tx, ar)?;
                    tx.execute(
                        "INSERT INTO track_artists (track, position, artist) VALUES (?1, ?2, ?3)",
                        params![t.id, i as i64, ar.id],
                    )?;
                }
                report.tracks += 1;
            }
            (Kind::Album, None) => {
                tx.execute("DELETE FROM album_artists WHERE album = ?1", [c.id])?;
                report.removed += tx.execute("DELETE FROM albums WHERE id = ?1", [c.id])? as u32;
            }
            (Kind::Track, None) => {
                tx.execute("DELETE FROM track_artists WHERE track = ?1", [c.id])?;
                report.removed += tx.execute("DELETE FROM tracks WHERE id = ?1", [c.id])? as u32;
            }
        }
    }
    if page.changes.iter().any(|c| c.gone) {
        tx.execute("DELETE FROM artists WHERE id NOT IN (SELECT artist FROM album_artists UNION SELECT artist FROM track_artists)", [])?;
    }
    Ok(())
}

fn upsert_artist(tx: &Transaction<'_>, a: &api::ArtistRef) -> Result<()> {
    tx.execute(
        "INSERT INTO artists (id, name, sort, search) VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT (id) DO UPDATE SET name = excluded.name, sort = excluded.sort, search = excluded.search",
        params![a.id, a.name, a.sort, fold(&a.name)],
    )?;
    Ok(())
}
