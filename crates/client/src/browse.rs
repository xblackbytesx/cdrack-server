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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistItem {
    pub id: i64,
    pub name: String,
    /// Albums credited to the artist.
    pub albums: i64,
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

/// `%`, `_` and `\` taken literally in a LIKE pattern.
fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

impl Client {
    pub fn albums(&self, sort: AlbumSort, offset: u32, limit: u32) -> Result<Vec<AlbumItem>> {
        let order = match sort {
            AlbumSort::Added => "added_ms DESC, id DESC",
            AlbumSort::Title => "sort_title, id",
            AlbumSort::Artist => "sort_artist, year, sort_title, id",
            AlbumSort::Year => "year DESC NULLS LAST, sort_artist, id",
        };
        let db = self.db();
        let mut st = db.prepare(&format!("{ALBUM} ORDER BY {order} LIMIT ?1 OFFSET ?2"))?;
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
        let mut st = db.prepare(&format!("{TRACK} WHERE t.album_id = ?1 ORDER BY t.disc, t.position, t.id"))?;
        Ok(st.query_map([id], track_item)?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn track(&self, id: i64) -> Result<Option<api::Track>> {
        let data: Option<String> =
            self.db().query_row("SELECT data FROM tracks WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        Ok(data.map(|d| serde_json::from_str(&d)).transpose()?)
    }

    /// Tracks by id, in the order given; unknown ids left out.
    pub fn tracks(&self, ids: &[i64]) -> Result<Vec<TrackItem>> {
        let db = self.db();
        let mut st = db.prepare(&format!("{TRACK} WHERE t.id = ?1"))?;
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
        let mut st = db.prepare(
            "SELECT ar.id, ar.name, count(aa.album) FROM artists ar JOIN album_artists aa ON aa.artist = ar.id \
             GROUP BY ar.id ORDER BY coalesce(ar.sort, ar.search), ar.id LIMIT ?1 OFFSET ?2",
        )?;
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
            "{ALBUM} WHERE id IN (SELECT album FROM album_artists WHERE artist = ?1) ORDER BY year DESC NULLS LAST, id"
        ))?;
        Ok(st.query_map([id], album_item)?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn playlists(&self) -> Result<Vec<api::PlaylistSummary>> {
        let db = self.db();
        let mut st = db.prepare("SELECT data FROM playlists ORDER BY id")?;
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
            "{ALBUM} WHERE id IN (SELECT id FROM likes WHERE kind = 'album') \
             ORDER BY (SELECT position FROM likes l WHERE l.kind = 'album' AND l.id = albums.id)"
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
