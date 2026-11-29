//! Changing playlists from the phone (decisions 46 and 47, as on the web):
//! create, rename and delete for the owner; add, remove and move songs
//! where the server says the playlist is editable. Each change is the
//! server's first, so it needs the server; the store follows with a sync
//! right after (a failed sync leaves the change made, and the next sync
//! brings it). Also "Jump back in", kept for offline.

use cdrack_core::api;
use rusqlite::params;

use crate::{Client, Result, check, json, store};

/// "Because you play X" shelves (the artist, the store's albums) and the
/// artists outside the library.
pub type Recommended = (Vec<(String, Vec<crate::browse::AlbumItem>)>, Vec<api::OutsideArtist>);

#[derive(serde::Deserialize)]
struct Created {
    id: i64,
}

#[derive(serde::Deserialize)]
struct Added {
    added: usize,
}

impl Client {
    /// The store catches up with a change just made on the server.
    pub(crate) async fn follow(&self) {
        // The change is made; a failure here only delays the store.
        let _ = self.sync().await;
    }

    /// A new, empty, private manual playlist; its id.
    pub async fn create_playlist(&self, name: &str) -> Result<i64> {
        let c: Created = json(self.post("/playlists").json(&serde_json::json!({ "name": name })).send().await?).await?;
        self.follow().await;
        Ok(c.id)
    }

    pub async fn rename_playlist(&self, id: i64, name: &str, description: Option<&str>) -> Result<()> {
        let body = api::RenamePlaylist { name: name.to_string(), description: description.map(str::to_string) };
        check(self.post(&format!("/playlists/{id}/rename")).json(&body).send().await?).await?;
        self.follow().await;
        Ok(())
    }

    /// Delete a playlist (the owner's own); gone from the store at once.
    pub async fn delete_playlist(&self, id: i64) -> Result<()> {
        check(self.post(&format!("/playlists/{id}/delete")).send().await?).await?;
        {
            let mut db = self.db();
            let tx = db.transaction()?;
            tx.execute("DELETE FROM playlist_entries WHERE playlist = ?1", [id])?;
            tx.execute("DELETE FROM playlists WHERE id = ?1", [id])?;
            tx.execute("DELETE FROM download_targets WHERE kind = 'playlist' AND id = ?1", [id])?;
            tx.commit()?;
        }
        self.follow().await;
        Ok(())
    }

    /// Append songs; how many were added (only songs the account may
    /// read are).
    pub async fn add_to_playlist(&self, id: i64, tracks: &[i64]) -> Result<u32> {
        let a: Added = json(
            self.post(&format!("/playlists/{id}/tracks")).json(&serde_json::json!({ "tracks": tracks })).send().await?,
        )
        .await?;
        self.follow().await;
        Ok(u32::try_from(a.added).unwrap_or(u32::MAX))
    }

    pub async fn remove_entry(&self, id: i64, entry: i64) -> Result<()> {
        check(self.post(&format!("/playlists/{id}/entries/{entry}/remove")).send().await?).await?;
        self.follow().await;
        Ok(())
    }

    /// Move `entry` to the place `to` holds now (named, not an index, so
    /// a change by someone else in between cannot misplace it).
    pub async fn move_entry(&self, id: i64, entry: i64, to: i64) -> Result<()> {
        check(
            self.post(&format!("/playlists/{id}/entries/{entry}/move"))
                .json(&serde_json::json!({ "to": to }))
                .send()
                .await?,
        )
        .await?;
        self.follow().await;
        Ok(())
    }

    /// "Jump back in" as last fetched (offline too), newest first.
    pub fn recent_albums(&self) -> Result<Vec<crate::browse::AlbumItem>> {
        let ids: Vec<i64> = match store::get_meta(&self.db(), "recent_albums")? {
            Some(s) => serde_json::from_str(&s).unwrap_or_default(),
            None => Vec::new(),
        };
        self.albums_by_id(&ids)
    }

    /// Home's recommendations (decision 97) as last fetched: shelves with
    /// the albums the store has, and the artists outside the library.
    pub fn recommendations(&self) -> Result<Recommended> {
        let r: api::Recommendations = match store::get_meta(&self.db(), "recommendations")? {
            Some(s) => serde_json::from_str(&s).unwrap_or_default(),
            None => api::Recommendations::default(),
        };
        let mut shelves = Vec::new();
        for s in r.shelves {
            let albums = self.albums_by_id(&s.albums)?;
            if !albums.is_empty() {
                shelves.push((s.because, albums));
            }
        }
        Ok((shelves, r.outside))
    }

    /// Ask the server for recommendations; kept for offline. A failure
    /// keeps the last ones.
    pub async fn refresh_recommendations(&self) -> Result<()> {
        let r: api::Recommendations = json(self.get("/recommendations").send().await?).await?;
        self.db().execute(
            "INSERT INTO meta (key, value) VALUES ('recommendations', ?1) \
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![serde_json::to_string(&r)?],
        )?;
        Ok(())
    }

    /// Ask the server what was played last; kept for offline. A failure
    /// keeps the last list.
    pub async fn refresh_recent(&self) -> Result<()> {
        let r: api::Recent = json(self.get("/recent").send().await?).await?;
        let db = self.db();
        db.execute(
            "INSERT INTO meta (key, value) VALUES ('recent_albums', ?1) \
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![serde_json::to_string(&r.albums)?],
        )?;
        Ok(())
    }
}
