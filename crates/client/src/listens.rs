//! Offline listens (decision 67): the phone applies the listen rule
//! (decision 44, `cdrack_core::listen`), queues what counts with its own
//! id, and sends batches of up to 500 when online. The server keeps a
//! listen once per id, so a batch sent twice (an answer lost on the way)
//! does no harm; whatever the server answered for leaves the queue.

use cdrack_core::api;
use rusqlite::{OptionalExtension as _, params};

use crate::{Client, ClientError, Result, json};

/// At most this many listens per request (the server's limit).
pub const BATCH: usize = 500;

/// What a send did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sent {
    pub accepted: u32,
    pub duplicates: u32,
    /// Refused by the server (too short for the catalog's length, a track
    /// no longer readable...): dropped, never sent again.
    pub refused: u32,
    /// Still queued (none unless the send stopped early).
    pub left: u32,
}

impl Client {
    /// The player heard `played_ms` of `track`, started at `started_at`
    /// (milliseconds since 1970). Queued when it counts as a listen by the
    /// track's length in the store; returns whether it was.
    pub fn record_listen(&self, track: i64, started_at: i64, played_ms: i64) -> Result<bool> {
        let db = self.db();
        let duration: Option<Option<i64>> =
            db.query_row("SELECT duration_ms FROM tracks WHERE id = ?1", [track], |r| r.get(0)).optional()?;
        let Some(Some(duration)) = duration else { return Ok(false) };
        if !cdrack_core::listen::counts(duration.max(0) as u64, played_ms.max(0) as u64) {
            return Ok(false);
        }
        db.execute(
            "INSERT INTO listens (id, track, started_at, played_ms) VALUES (?1, ?2, ?3, ?4)",
            params![uuid::Uuid::new_v4().to_string(), track, started_at, played_ms],
        )?;
        Ok(true)
    }

    pub fn queued_listens(&self) -> Result<u32> {
        Ok(self.db().query_row("SELECT count(*) FROM listens", [], |r| r.get(0))?)
    }

    /// Send every queued listen, oldest first, in batches. A network
    /// failure stops with the rest still queued (the error says why).
    pub async fn send_listens(&self) -> Result<Sent> {
        let mut sent = Sent::default();
        loop {
            let batch: Vec<api::Listen> = {
                let db = self.db();
                let mut st = db
                    .prepare("SELECT id, track, started_at, played_ms FROM listens ORDER BY started_at, id LIMIT ?1")?;
                st.query_map([BATCH as i64], |r| {
                    Ok(api::Listen { id: r.get(0)?, track: r.get(1)?, started_at: r.get(2)?, played_ms: r.get(3)? })
                })?
                .collect::<rusqlite::Result<_>>()?
            };
            if batch.is_empty() {
                return Ok(sent);
            }
            let answer: api::ListensAnswer =
                json(self.post("/listens").json(&api::Listens { listens: batch.clone() }).send().await?).await?;
            sent.accepted += answer.accepted as u32;
            sent.duplicates += answer.duplicates as u32;
            sent.refused += answer.refused.len() as u32;
            // The server answered for the whole batch: accepted, kept
            // before, or refused for good.
            {
                let mut db = self.db();
                let tx = db.transaction()?;
                for l in &batch {
                    tx.execute("DELETE FROM listens WHERE id = ?1", [&l.id])?;
                }
                tx.commit()?;
            }
            // The store's lock is released first: it is not reentrant.
            sent.left = self.queued_listens()?;
        }
    }

    /// Tell the server (and so Last.fm) what plays now. Best effort: only
    /// a revoked pairing is an error worth showing.
    pub async fn now_playing(&self, track: i64) -> Result<()> {
        let r = self.post("/now-playing").json(&serde_json::json!({ "track": track })).send().await;
        match r {
            Ok(r) if r.status() == reqwest::StatusCode::UNAUTHORIZED => Err(ClientError::Unauthorized),
            _ => Ok(()),
        }
    }
}
