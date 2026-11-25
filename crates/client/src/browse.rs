//! What the app shows, read from the store (decision 59: browsing is
//! local, the same online and offline). Search here is the offline one:
//! every word of the query must appear in the folded text (accents and
//! case ignored); online, the app asks the server's typo-tolerant search
//! and shows the ids it gets from here.

use cdrack_core::api;
use cdrack_core::normalize::fold;
use rusqlite::{OptionalExtension as _, Row, params};

use crate::{Client, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumItem {
    pub id: i64,
    pub library: i64,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub year: Option<i32>,
    pub cover: Option<String>,
    pub accent: Option<String>,
    pub track_count: i64,
    pub duration_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackItem {
    pub id: i64,
    pub album_id: Option<i64>,
    pub disc: Option<i32>,
    pub position: Option<i32>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub duration_ms: Option<i64>,
    pub missing: bool,
    pub liked: bool,
    /// A downloaded file is on the phone.
    pub downloaded: bool,
}

/// One place in a playlist: `entry` names it for a move or a removal
/// (a song may appear twice in a manual playlist).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistRow {
    pub entry: i64,
    pub added_by: Option<String>,
    pub track: TrackItem,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistItem {
    pub id: i64,
    pub name: String,
    /// Albums credited to the artist.
    pub albums: i64,
}

/// How much the store holds (the first sync's progress).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub albums: i64,
    pub tracks: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlbumSort {
    /// Newest first.
    Added,
    Title,
    /// By artist, then year.
    Artist,
    /// Newest year first.
    Year,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hits {
    pub artists: Vec<i64>,
    pub albums: Vec<i64>,
    pub tracks: Vec<i64>,
}

const ALBUM: &str = "SELECT id, library, title, artist, year, cover, accent, track_count, duration_ms FROM albums";

fn album_item(r: &Row<'_>) -> rusqlite::Result<AlbumItem> {
    Ok(AlbumItem {
        id: r.get(0)?,
        library: r.get(1)?,
        title: r.get(2)?,
        artist: r.get(3)?,
        year: r.get(4)?,
        cover: r.get(5)?,
        accent: r.get(6)?,
        track_count: r.get(7)?,
        duration_ms: r.get(8)?,
    })
}

const TRACK: &str = "SELECT t.id, t.album_id, t.disc, t.position, t.title, t.artist, t.duration_ms, t.missing, \
     EXISTS (SELECT 1 FROM likes l WHERE l.kind = 'track' AND l.id = t.id), \
     EXISTS (SELECT 1 FROM downloads d WHERE d.track = t.id AND d.state = 'done') FROM tracks t";

fn track_item(r: &Row<'_>) -> rusqlite::Result<TrackItem> {
    Ok(TrackItem {
        id: r.get(0)?,
        album_id: r.get(1)?,
        disc: r.get(2)?,
        position: r.get(3)?,
        title: r.get(4)?,
        artist: r.get(5)?,
        duration_ms: r.get(6)?,
        missing: r.get(7)?,
        liked: r.get(8)?,
        downloaded: r.get(9)?,
    })
}

/// Albums with at least one song on the phone.
const DL_ALBUMS: &str = "SELECT t.album_id FROM tracks t JOIN downloads d ON d.track = t.id AND d.state = 'done' \
     WHERE t.album_id IS NOT NULL";

/// A song (as `t`) on the phone.
const DL_TRACK: &str = "EXISTS (SELECT 1 FROM downloads d WHERE d.track = t.id AND d.state = 'done')";

/// `%`, `_` and `\` taken literally in a LIKE pattern.
fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// What now playing links to (app decision A28): the song's album and its
/// own artists in order (features and compilation tracks included).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credits {
    pub album_id: Option<i64>,
    /// Artist id and name.
    pub artists: Vec<(i64, String)>,
}

impl Client {
    /// A song's album and artists from the store, offline mode or not;
    /// `None` when the store does not have the song.
    pub fn credits(&self, track: i64) -> Result<Option<Credits>> {
        let db = self.db();
        let Some(album_id) = db
            .query_row("SELECT album_id FROM tracks WHERE id = ?1", [track], |r| r.get::<_, Option<i64>>(0))
            .optional()?
        else {
            return Ok(None);
        };
        let mut st = db.prepare(
            "SELECT a.id, a.name FROM track_artists ta JOIN artists a ON a.id = ta.artist \
             WHERE ta.track = ?1 ORDER BY ta.position",
        )?;
        let artists = st.query_map([track], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Some(Credits { album_id, artists }))
    }

    /// Offline mode: every list shows only what is on the phone (albums
    /// and artists with a downloaded song, the downloaded songs of an
    /// album or playlist). Counts stay the library's.
    pub fn set_downloaded_only(&self, on: bool) {
        self.downloaded_only.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn downloaded_only(&self) -> bool {
        self.downloaded_only.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// `AND <a condition>` when offline mode is on, else nothing.
    fn only(&self, cond: &str) -> String {
        if self.downloaded_only() { format!(" AND {cond}") } else { String::new() }
    }

    fn album_filter(&self, col: &str) -> String {
        self.only(&format!("{col} IN ({DL_ALBUMS})"))
    }

    pub fn counts(&self) -> Result<Counts> {
        let db = self.db();
        Ok(db.query_row("SELECT (SELECT count(*) FROM albums), (SELECT count(*) FROM tracks)", [], |r| {
            Ok(Counts { albums: r.get(0)?, tracks: r.get(1)? })
        })?)
    }

    pub fn albums(&self, sort: AlbumSort, offset: u32, limit: u32) -> Result<Vec<AlbumItem>> {
        let order = match sort {
            AlbumSort::Added => "added_ms DESC, id DESC",
            AlbumSort::Title => "sort_title, id",
            AlbumSort::Artist => "sort_artist, year, sort_title, id",
            AlbumSort::Year => "year DESC NULLS LAST, sort_artist, id",
        };
        let db = self.db();
        let mut st =
            db.prepare(&format!("{ALBUM} WHERE 1 = 1{} ORDER BY {order} LIMIT ?1 OFFSET ?2", self.album_filter("id")))?;
        Ok(st.query_map(params![limit, offset], album_item)?.collect::<rusqlite::Result<_>>()?)
    }

    /// The album as the server sent it (discs, artists, genres...).
    pub fn album(&self, id: i64) -> Result<Option<api::Album>> {
        let data: Option<String> =
            self.db().query_row("SELECT data FROM albums WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        Ok(data.map(|d| serde_json::from_str(&d)).transpose()?)
    }

    pub fn album_tracks(&self, id: i64) -> Result<Vec<TrackItem>> {
        let db = self.db();
        let mut st = db.prepare(&format!(
            "{TRACK} WHERE t.album_id = ?1{} ORDER BY t.disc, t.position, t.id",
            self.only(DL_TRACK)
        ))?;
        Ok(st.query_map([id], track_item)?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn track(&self, id: i64) -> Result<Option<api::Track>> {
        let data: Option<String> =
            self.db().query_row("SELECT data FROM tracks WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        Ok(data.map(|d| serde_json::from_str(&d)).transpose()?)
    }

    /// Tracks by id, in the order given; unknown ids left out (and, in
    /// offline mode, those not on the phone).
    pub fn tracks(&self, ids: &[i64]) -> Result<Vec<TrackItem>> {
        let db = self.db();
        let mut st = db.prepare(&format!("{TRACK} WHERE t.id = ?1{}", self.only(DL_TRACK)))?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(t) = st.query_row([id], track_item).optional()? {
                out.push(t);
            }
        }
        Ok(out)
    }

    pub fn artists(&self, offset: u32, limit: u32) -> Result<Vec<ArtistItem>> {
        let db = self.db();
        let mut st = db.prepare(&format!(
            "SELECT ar.id, ar.name, count(aa.album) FROM artists ar JOIN album_artists aa ON aa.artist = ar.id \
                 WHERE 1 = 1{} GROUP BY ar.id ORDER BY coalesce(ar.sort, ar.search), ar.id LIMIT ?1 OFFSET ?2",
            self.album_filter("aa.album")
        ))?;
        Ok(st
            .query_map(params![limit, offset], |r| {
                Ok(ArtistItem { id: r.get(0)?, name: r.get(1)?, albums: r.get(2)? })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// An artist's albums (credited), newest first.
    pub fn artist_albums(&self, id: i64) -> Result<Vec<AlbumItem>> {
        let db = self.db();
        let mut st = db.prepare(&format!(
            "{ALBUM} WHERE id IN (SELECT album FROM album_artists WHERE artist = ?1){} ORDER BY year DESC NULLS LAST, id",
            self.album_filter("id")
        ))?;
        Ok(st.query_map([id], album_item)?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn playlists(&self) -> Result<Vec<api::PlaylistSummary>> {
        let db = self.db();
        let mut st = db.prepare(&format!(
            "SELECT data FROM playlists WHERE 1 = 1{} ORDER BY id",
            self.only(
                "id IN (SELECT e.playlist FROM playlist_entries e JOIN downloads d ON d.track = e.track AND d.state = 'done')"
            )
        ))?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        rows.iter().map(|d| Ok(serde_json::from_str(d)?)).collect()
    }

    /// A playlist's songs as last fetched, in order (a song may repeat).
    pub fn playlist_tracks(&self, id: i64) -> Result<Vec<TrackItem>> {
        let ids: Vec<i64> = {
            let db = self.db();
            let mut st = db.prepare("SELECT track FROM playlist_entries WHERE playlist = ?1 ORDER BY position")?;
            st.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        self.tracks(&ids)
    }

    /// A playlist's places in order, with the entries to edit them by;
    /// songs the store does not hold are left out.
    pub fn playlist_rows(&self, id: i64) -> Result<Vec<PlaylistRow>> {
        let db = self.db();
        let mut entries =
            db.prepare("SELECT entry, added_by, track FROM playlist_entries WHERE playlist = ?1 ORDER BY position")?;
        let mut track = db.prepare(&format!("{TRACK} WHERE t.id = ?1{}", self.only(DL_TRACK)))?;
        let rows = entries
            .query_map([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut out = Vec::with_capacity(rows.len());
        for (entry, added_by, t) in rows {
            if let Some(track) = track.query_row([t], track_item).optional()? {
                out.push(PlaylistRow { entry, added_by, track });
            }
        }
        Ok(out)
    }

    /// One playlist of the list, as last synced.
    pub fn playlist(&self, id: i64) -> Result<Option<api::PlaylistSummary>> {
        let data: Option<String> =
            self.db().query_row("SELECT data FROM playlists WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        Ok(data.map(|d| serde_json::from_str(&d)).transpose()?)
    }

    /// Albums by id, in the order given (search hits, jump back in);
    /// unknown ids left out.
    pub fn albums_by_id(&self, ids: &[i64]) -> Result<Vec<AlbumItem>> {
        let db = self.db();
        let mut st = db.prepare(&format!("{ALBUM} WHERE id = ?1{}", self.album_filter("id")))?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(a) = st.query_row([id], album_item).optional()? {
                out.push(a);
            }
        }
        Ok(out)
    }

    /// Artists by id, in the order given (`albums` may be 0: credited on
    /// songs only); unknown ids left out.
    pub fn artists_by_id(&self, ids: &[i64]) -> Result<Vec<ArtistItem>> {
        let db = self.db();
        let mut st = db.prepare(&format!(
            "SELECT ar.id, ar.name, count(aa.album) FROM artists ar LEFT JOIN album_artists aa ON aa.artist = ar.id \
             WHERE ar.id = ?1{} GROUP BY ar.id",
            self.only(&format!(
                "(ar.id IN (SELECT x.artist FROM album_artists x WHERE x.album IN ({DL_ALBUMS})) \
                 OR ar.id IN (SELECT ta.artist FROM track_artists ta JOIN downloads d ON d.track = ta.track AND d.state = 'done'))"
            ))
        ))?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let a = st
                .query_row([id], |r| Ok(ArtistItem { id: r.get(0)?, name: r.get(1)?, albums: r.get(2)? }))
                .optional()?;
            out.extend(a);
        }
        Ok(out)
    }

    /// Songs credited to an artist that are not on an album credited to
    /// them (guest appearances, compilations), by album.
    pub fn artist_appearances(&self, id: i64) -> Result<Vec<TrackItem>> {
        let db = self.db();
        let mut st = db.prepare(&format!(
            "{TRACK} WHERE t.id IN (SELECT track FROM track_artists WHERE artist = ?1) \
             AND (t.album_id IS NULL OR t.album_id NOT IN (SELECT album FROM album_artists WHERE artist = ?1)){} \
             ORDER BY t.album_id, t.disc, t.position, t.id LIMIT 500",
            self.only(DL_TRACK)
        ))?;
        Ok(st.query_map([id], track_item)?.collect::<rusqlite::Result<_>>()?)
    }

    /// Liked songs, last liked first.
    pub fn liked_tracks(&self) -> Result<Vec<TrackItem>> {
        let ids: Vec<i64> = {
            let db = self.db();
            let mut st = db.prepare("SELECT id FROM likes WHERE kind = 'track' ORDER BY position")?;
            st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        self.tracks(&ids)
    }

    pub fn liked_albums(&self) -> Result<Vec<AlbumItem>> {
        let db = self.db();
        let mut st = db.prepare(&format!(
            "{ALBUM} WHERE id IN (SELECT id FROM likes WHERE kind = 'album'){} \
             ORDER BY (SELECT position FROM likes l WHERE l.kind = 'album' AND l.id = albums.id)",
            self.album_filter("id")
        ))?;
        Ok(st.query_map([], album_item)?.collect::<rusqlite::Result<_>>()?)
    }

    /// Like or unlike on the server, then in the store at once (the next
    /// sync confirms). Offline it fails: likes are the server's.
    pub async fn set_liked(&self, track: Option<i64>, album: Option<i64>, liked: bool) -> Result<()> {
        let body = api::Like { track, album, liked };
        crate::check(self.post("/likes").json(&body).send().await?).await?;
        let (kind, id) = match (track, album) {
            (Some(t), _) => ("track", t),
            (None, Some(a)) => ("album", a),
            _ => return Ok(()),
        };
        let db = self.db();
        if liked {
            db.execute(
                "INSERT OR IGNORE INTO likes (kind, id, position) \
                 VALUES (?1, ?2, (SELECT coalesce(min(position), 0) - 1 FROM likes))",
                params![kind, id],
            )?;
        } else {
            db.execute("DELETE FROM likes WHERE kind = ?1 AND id = ?2", params![kind, id])?;
        }
        Ok(())
    }

    /// Offline search: every word must appear (accents and case ignored);
    /// titles that start with the query first.
    pub fn search_local(&self, query: &str, limit: u32) -> Result<Hits> {
        let q = fold(query);
        let words: Vec<String> = q.split_whitespace().take(8).map(|w| format!("%{}%", like_escape(w))).collect();
        if words.is_empty() {
            return Ok(Hits::default());
        }
        let prefix = format!("{}%", like_escape(&q));
        let db = self.db();
        let run = |table: &str| -> Result<Vec<i64>> {
            let mut sql = format!("SELECT id FROM {table} WHERE 1 = 1");
            for i in 0..words.len() {
                sql.push_str(&format!(" AND search LIKE ?{} ESCAPE '\\'", i + 3));
            }
            sql.push_str(" ORDER BY search NOT LIKE ?2 ESCAPE '\\', length(search), id LIMIT ?1");
            let mut st = db.prepare(&sql)?;
            let mut args: Vec<&dyn rusqlite::ToSql> = vec![&limit, &prefix];
            for w in &words {
                args.push(w);
            }
            Ok(st.query_map(args.as_slice(), |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
        };
        Ok(Hits { artists: run("artists")?, albums: run("albums")?, tracks: run("tracks")? })
    }

    /// The server's search (typo tolerant), as ids the store can show.
    pub async fn search_online(&self, query: &str) -> Result<Hits> {
        let r: api::SearchResults = crate::json(self.get("/search").query(&[("q", query)]).send().await?).await?;
        Ok(Hits { artists: r.artists, albums: r.albums, tracks: r.tracks })
    }
}
