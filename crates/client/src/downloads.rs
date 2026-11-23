//! Downloads (decision 63): the person keeps albums, playlists or their
//! liked songs on the phone at a quality; the plan is every track those
//! need; files are fetched one at a time, resumed with a range after an
//! interruption, and kept only when their length and SHA-256 match what
//! the server said. Files nothing wants any more are deleted, and so are
//! those of libraries the account no longer reads (the sync drops their
//! tracks). A cap on the total bytes stops new downloads, never deletes.

use std::path::{Path, PathBuf};

use cdrack_core::api;
use futures_util::StreamExt as _;
use rusqlite::{OptionalExtension as _, params};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt as _;

use crate::{Client, ClientError, Result, json, now_ms};

pub const QUALITIES: &[&str] = &["original", "opus", "mp3"];

/// A failed track is tried again after this many attempts only when the
/// person asks (`retry_failed`).
pub const MAX_ATTEMPTS: i64 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Album(i64),
    Playlist(i64),
    Liked,
}

impl Target {
    fn key(self) -> (&'static str, i64) {
        match self {
            Target::Album(id) => ("album", id),
            Target::Playlist(id) => ("playlist", id),
            Target::Liked => ("liked", 0),
        }
    }
}

/// What the targets need, against what the phone has.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Tracks wanted (each once, at its best wanted quality).
    pub wanted: u32,
    pub done: u32,
    pub failed: u32,
    /// Bytes on the phone for wanted tracks.
    pub done_bytes: u64,
    /// Bytes still to fetch: exact for originals, estimated for
    /// transcodes (160 or 320 kbit/s over the length).
    pub missing_bytes: u64,
}

/// Downloads on the phone, all targets together.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Storage {
    pub files: u32,
    pub bytes: u64,
    /// The cap set (0: none).
    pub cap: u64,
}

/// What one `download_next` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Nothing left to fetch.
    Idle,
    /// A track is on the phone now.
    Done { track: i64, bytes: u64 },
    /// It did not work this time (tried again on the next call, up to
    /// [`MAX_ATTEMPTS`]).
    Failed { track: i64, reason: String },
    /// The next file would pass the cap.
    CapReached { track: i64 },
}

/// A downloaded file the player can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFile {
    pub path: String,
    pub quality: String,
    pub content_type: String,
    pub opus_samples: Option<u64>,
    pub opus_padding: Option<u64>,
}

fn rank(q: &str) -> i32 {
    match q {
        "original" => 0,
        "opus" => 1,
        _ => 2,
    }
}

fn ext(content_type: &str) -> &'static str {
    match content_type.split(';').next().unwrap_or("").trim() {
        "audio/flac" => "flac",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        "audio/mp4" => "m4a",
        _ => "bin",
    }
}

fn hex(d: impl AsRef<[u8]>) -> String {
    d.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

impl Client {
    /// Keep a target on the phone at a quality (or change its quality).
    pub fn keep(&self, target: Target, quality: &str) -> Result<()> {
        if !QUALITIES.contains(&quality) {
            return Err(ClientError::Storage(format!("no such quality: {quality}")));
        }
        let (kind, id) = target.key();
        self.db().execute(
            "INSERT INTO download_targets (kind, id, quality) VALUES (?1, ?2, ?3) \
             ON CONFLICT (kind, id) DO UPDATE SET quality = excluded.quality",
            params![kind, id, quality],
        )?;
        Ok(())
    }

    /// Stop keeping a target; its files go unless another target wants
    /// them. Returns the files deleted.
    pub fn forget(&self, target: Target) -> Result<u32> {
        let (kind, id) = target.key();
        self.db().execute("DELETE FROM download_targets WHERE kind = ?1 AND id = ?2", params![kind, id])?;
        self.prune()
    }

    /// The quality a target is kept at, if it is.
    pub fn kept(&self, target: Target) -> Result<Option<String>> {
        let (kind, id) = target.key();
        Ok(self
            .db()
            .query_row("SELECT quality FROM download_targets WHERE kind = ?1 AND id = ?2", params![kind, id], |r| {
                r.get(0)
            })
            .optional()?)
    }

    /// Every track the targets want, each at its best wanted quality,
    /// present on the server (not missing), in a stable order.
    fn wanted(&self) -> Result<Vec<(i64, String)>> {
        let db = self.db();
        let mut st = db.prepare(
            "SELECT t.id, w.quality FROM ( \
               SELECT tr.id AS track, d.quality FROM download_targets d JOIN tracks tr ON tr.album_id = d.id \
                 WHERE d.kind = 'album' \
               UNION ALL SELECT e.track, d.quality FROM download_targets d JOIN playlist_entries e ON e.playlist = d.id \
                 WHERE d.kind = 'playlist' \
               UNION ALL SELECT l.id, d.quality FROM download_targets d JOIN likes l ON l.kind = 'track' \
                 WHERE d.kind = 'liked' \
               UNION ALL SELECT tr.id, d.quality FROM download_targets d JOIN likes l ON l.kind = 'album' \
                 JOIN tracks tr ON tr.album_id = l.id WHERE d.kind = 'liked') w \
             JOIN tracks t ON t.id = w.track AND NOT t.missing \
             ORDER BY t.album_id, t.disc, t.position, t.id",
        )?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut best: Vec<(i64, String)> = Vec::new();
        for (t, q) in rows {
            match best.iter_mut().find(|(id, _)| *id == t) {
                Some(b) if rank(&q) < rank(&b.1) => b.1 = q,
                Some(_) => {}
                None => best.push((t, q)),
            }
        }
        Ok(best)
    }

    pub fn plan(&self) -> Result<Plan> {
        let wanted = self.wanted()?;
        let db = self.db();
        let mut p = Plan { wanted: wanted.len() as u32, ..Plan::default() };
        for (t, q) in &wanted {
            let row: Option<(String, i64, i64)> = db
                .query_row(
                    "SELECT state, bytes, attempts FROM downloads WHERE track = ?1 AND quality = ?2",
                    params![t, q],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            match row {
                Some((s, bytes, _)) if s == "done" => {
                    p.done += 1;
                    p.done_bytes += bytes as u64;
                }
                Some((s, _, attempts)) if s == "failed" && attempts >= MAX_ATTEMPTS => p.failed += 1,
                _ => {
                    let (size, ms): (i64, Option<i64>) =
                        db.query_row("SELECT size, duration_ms FROM tracks WHERE id = ?1", [t], |r| {
                            Ok((r.get(0)?, r.get(1)?))
                        })?;
                    let kbps = if q == "opus" { 160 } else { 320 };
                    p.missing_bytes +=
                        if q == "original" { size as u64 } else { (ms.unwrap_or(0).max(0) as u64) * kbps / 8 };
                }
            }
        }
        Ok(p)
    }

    pub fn storage(&self) -> Result<Storage> {
        let db = self.db();
        let (files, bytes): (i64, i64) =
            db.query_row("SELECT count(*), coalesce(sum(bytes), 0) FROM downloads WHERE state = 'done'", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        let cap = crate::store::get_meta(&db, "download_cap")?.and_then(|v| v.parse().ok()).unwrap_or(0);
        Ok(Storage { files: files as u32, bytes: bytes as u64, cap })
    }

    /// The most the downloads may take (0: no cap).
    pub fn set_cap(&self, bytes: u64) -> Result<()> {
        crate::store::set_meta(&self.db(), "download_cap", &bytes.to_string())
    }

    /// Let failed tracks be tried again.
    pub fn retry_failed(&self) -> Result<()> {
        self.db().execute("UPDATE downloads SET attempts = 0 WHERE state = 'failed'", [])?;
        Ok(())
    }

    /// The downloaded file for a track, if any (the best quality held).
    pub fn local_file(&self, track: i64) -> Result<Option<LocalFile>> {
        let db = self.db();
        let mut st = db.prepare(
            "SELECT path, quality, content_type, opus_samples, opus_padding FROM downloads \
             WHERE track = ?1 AND state = 'done'",
        )?;
        let mut rows = st
            .query_map([track], |r| {
                Ok(LocalFile {
                    path: r.get(0)?,
                    quality: r.get(1)?,
                    content_type: r.get(2)?,
                    opus_samples: r.get::<_, Option<i64>>(3)?.map(|v| v as u64),
                    opus_padding: r.get::<_, Option<i64>>(4)?.map(|v| v as u64),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.sort_by_key(|f| rank(&f.quality));
        Ok(rows.into_iter().find(|f| Path::new(&f.path).is_file()))
    }

    /// Fetch the next wanted file. Call repeatedly (WorkManager) until
    /// [`Step::Idle`]; each call does one file.
    pub async fn download_next(&self) -> Result<Step> {
        let next = {
            let wanted = self.wanted()?;
            let db = self.db();
            let mut found = None;
            for (t, q) in wanted {
                let row: Option<(String, i64)> = db
                    .query_row(
                        "SELECT state, attempts FROM downloads WHERE track = ?1 AND quality = ?2",
                        params![t, q],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                match row {
                    Some((s, _)) if s == "done" => continue,
                    Some((s, a)) if s == "failed" && a >= MAX_ATTEMPTS => continue,
                    _ => {
                        found = Some((t, q));
                        break;
                    }
                }
            }
            found
        };
        let Some((track, quality)) = next else { return Ok(Step::Idle) };
        match self.fetch(track, &quality).await {
            Ok(Some(bytes)) => Ok(Step::Done { track, bytes }),
            Ok(None) => Ok(Step::CapReached { track }),
            Err(ClientError::Unauthorized) => Err(ClientError::Unauthorized),
            Err(e @ ClientError::Offline(_)) => {
                // Not the file's fault: no attempt counted.
                Ok(Step::Failed { track, reason: e.to_string() })
            }
            Err(e) => {
                let reason = e.to_string();
                self.db().execute(
                    "INSERT INTO downloads (track, quality, state, path, attempts, error, updated_ms) \
                     VALUES (?1, ?2, 'failed', '', 1, ?3, ?4) \
                     ON CONFLICT (track, quality) DO UPDATE SET state = 'failed', attempts = downloads.attempts + 1, \
                       error = excluded.error, updated_ms = excluded.updated_ms",
                    params![track, quality, reason, now_ms()],
                )?;
                Ok(Step::Failed { track, reason })
            }
        }
    }

    fn part_path(&self, track: i64, quality: &str) -> PathBuf {
        self.files.join(format!("{track}-{quality}.part"))
    }

    /// One file: its facts, the bytes (resumed when a part is there and
    /// still the same file), the check, the rename. None: the cap.
    async fn fetch(&self, track: i64, quality: &str) -> Result<Option<u64>> {
        let info: api::FileInfo = json(self.get(&format!("/tracks/{track}/file/{quality}")).send().await?).await?;
        let storage = self.storage()?;
        if storage.cap > 0 && storage.bytes + info.bytes > storage.cap {
            return Ok(None);
        }
        let part = self.part_path(track, quality);
        // A part of another encode (the server's cache made it again) or
        // of a changed original cannot be continued.
        let started: Option<String> = self
            .db()
            .query_row(
                "SELECT sha256 FROM downloads WHERE track = ?1 AND quality = ?2 AND state = 'partial'",
                params![track, quality],
                |r| r.get(0),
            )
            .optional()?;
        if started.as_deref() != Some(info.sha256.as_str()) {
            let _ = std::fs::remove_file(&part);
        }
        let audio_id: String =
            self.db().query_row("SELECT audio_id FROM tracks WHERE id = ?1", [track], |r| r.get(0))?;
        self.db().execute(
            "INSERT INTO downloads (track, quality, state, path, bytes, sha256, content_type, audio_id, updated_ms) \
             VALUES (?1, ?2, 'partial', ?3, ?4, ?5, ?6, ?7, ?8) \
             ON CONFLICT (track, quality) DO UPDATE SET state = 'partial', path = excluded.path, bytes = excluded.bytes, \
               sha256 = excluded.sha256, content_type = excluded.content_type, audio_id = excluded.audio_id, \
               updated_ms = excluded.updated_ms",
            params![track, quality, part.to_string_lossy(), info.bytes as i64, info.sha256, info.content_type, audio_id, now_ms()],
        )?;
        let have = std::fs::metadata(&part).map_or(0, |m| m.len());
        if have < info.bytes {
            let mut req = self.get(&format!("/tracks/{track}/stream/{quality}"));
            if have > 0 {
                req = req.header("range", format!("bytes={have}-"));
            }
            let r = crate::check(req.send().await?).await?;
            let resumed = have > 0 && r.status() == reqwest::StatusCode::PARTIAL_CONTENT;
            let mut file = if resumed {
                tokio::fs::OpenOptions::new().append(true).open(&part).await?
            } else {
                tokio::fs::File::create(&part).await?
            };
            let mut body = r.bytes_stream();
            let mut written = if resumed { have } else { 0 };
            while let Some(chunk) = body.next().await {
                let chunk = chunk?;
                written += chunk.len() as u64;
                if written > info.bytes {
                    break;
                }
                file.write_all(&chunk).await?;
            }
            file.flush().await?;
            file.sync_all().await?;
        }
        // The check: length and hash of the whole file.
        let path = part.clone();
        let (len, sha) = tokio::task::spawn_blocking(move || -> std::io::Result<(u64, String)> {
            use std::io::Read as _;
            let mut f = std::fs::File::open(&path)?;
            let mut h = Sha256::new();
            let mut buf = vec![0u8; 1 << 20];
            let mut n = 0u64;
            loop {
                let k = f.read(&mut buf)?;
                if k == 0 {
                    break;
                }
                h.update(&buf[..k]);
                n += k as u64;
            }
            Ok((n, hex(h.finalize())))
        })
        .await
        .map_err(|e| ClientError::Storage(e.to_string()))??;
        if len != info.bytes || sha != info.sha256 {
            let _ = std::fs::remove_file(&part);
            return Err(ClientError::Check(format!("{len} bytes, expected {}", info.bytes)));
        }
        let fin = self.files.join(format!("{track}-{quality}.{}", ext(&info.content_type)));
        std::fs::rename(&part, &fin)?;
        self.db().execute(
            "UPDATE downloads SET state = 'done', path = ?3, opus_samples = ?4, opus_padding = ?5, attempts = 0, \
             error = NULL, updated_ms = ?6 WHERE track = ?1 AND quality = ?2",
            params![
                track,
                quality,
                fin.to_string_lossy(),
                info.opus_samples.map(|v| v as i64),
                info.opus_padding.map(|v| v as i64),
                now_ms()
            ],
        )?;
        Ok(Some(info.bytes))
    }

    /// Delete files nothing wants: forgotten targets, tracks the sync
    /// removed (their library included), a quality no longer the best
    /// wanted. Returns how many files went.
    pub fn prune(&self) -> Result<u32> {
        let wanted = self.wanted()?;
        let have: Vec<(i64, String, String)> = {
            let db = self.db();
            let mut st = db.prepare("SELECT track, quality, path FROM downloads")?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?
        };
        let mut deleted = 0;
        for (t, q, path) in have {
            if wanted.iter().any(|(wt, wq)| *wt == t && *wq == q) {
                continue;
            }
            if !path.is_empty() && std::fs::remove_file(&path).is_ok() {
                deleted += 1;
            }
            let _ = std::fs::remove_file(self.part_path(t, &q));
            self.db().execute("DELETE FROM downloads WHERE track = ?1 AND quality = ?2", params![t, q])?;
        }
        Ok(deleted)
    }
}
