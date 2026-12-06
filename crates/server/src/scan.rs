//! Scanning a library: walk the roots, run the ladder (decision 5 and 28),
//! write the catalog, regroup albums (decision 27), link artists, pick
//! covers. Scans are polled, never watched (decision 20). One scan per
//! library at a time (a Postgres advisory lock).
//!
//! Library files are only ever opened for reading.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use cdrack_core::album::{self, AlbumArtist, Placed};
use cdrack_core::identity::{self, Change, Found, Identity, Known};
use cdrack_core::model::Track;
use cdrack_core::normalize::{DEFAULT_ARTICLES, fold, sort_key};
use cdrack_core::overlay::{Overlay, effective};
use cdrack_core::tags::TagBag;
use sqlx::types::Json;
use sqlx::{PgPool, Postgres, Transaction};

use crate::art;
use crate::probe::{self, Probe};
use crate::walk::{self, FileEntry, Walked};

#[derive(Debug, Clone)]
pub struct Settings {
    pub cache_dir: PathBuf,
    /// Files read in parallel (NFS latency hides behind a few readers).
    pub workers: usize,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Summary {
    pub files_seen: usize,
    pub identified: usize,
    pub new_tracks: usize,
    pub retagged: usize,
    pub moved: usize,
    pub returned: usize,
    pub went_missing: usize,
    pub unreadable: usize,
    pub albums: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Done(Summary),
    /// Another scan of this library is running.
    Busy,
}

const LOCK_BASE: i64 = 0x6364_7261_636b_0000;

/// Run `f` over `items` on `workers` threads; results in input order.
pub fn parallel_map<T: Sync, R: Send>(items: &[T], workers: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let slots: Vec<std::sync::Mutex<Option<R>>> = (0..items.len()).map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..workers.max(1) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= items.len() {
                        break;
                    }
                    let r = f(&items[i]);
                    *slots[i].lock().expect("slot") = Some(r);
                }
            });
        }
    });
    slots.into_iter().map(|m| m.into_inner().expect("slot").expect("every item processed")).collect()
}

/// Scan every library, one after the other.
pub async fn scan_all(pool: &PgPool, settings: &Settings) -> Result<()> {
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM libraries ORDER BY id").fetch_all(pool).await?;
    for id in ids {
        match scan_library(pool, id, settings).await {
            Ok(Outcome::Done(s)) => tracing::info!(library = id, ?s, "scan done"),
            Ok(Outcome::Busy) => tracing::info!(library = id, "scan skipped: another scan of this library is running"),
            Err(e) => tracing::warn!(library = id, error = %format!("{e:#}"), "scan failed"),
        }
    }
    Ok(())
}

/// Scans left `running` by a previous process.
pub async fn mark_interrupted(pool: &PgPool) -> Result<u64> {
    Ok(sqlx::query("UPDATE scans SET state = 'interrupted', finished_at = now() WHERE state = 'running'")
        .execute(pool)
        .await?
        .rows_affected())
}

pub async fn scan_library(pool: &PgPool, library_id: i64, settings: &Settings) -> Result<Outcome> {
    // The lock lives on its own connection, released on every outcome
    // (`release`).
    let mut lock = pool.acquire().await?;
    let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(LOCK_BASE + library_id)
        .fetch_one(&mut *lock)
        .await?;
    if !got {
        return Ok(Outcome::Busy);
    }
    let scan_id: i64 = sqlx::query_scalar("INSERT INTO scans (library_id) VALUES ($1) RETURNING id")
        .bind(library_id)
        .fetch_one(pool)
        .await?;
    let result = run(pool, library_id, scan_id, settings).await;
    let finished = match &result {
        Ok(s) => {
            sqlx::query(
                "UPDATE scans SET state = 'done', finished_at = now(), files_seen = $2, identified = $3, \
                 new_tracks = $4, retagged = $5, moved = $6, returned = $7, went_missing = $8, \
                 unreadable = $9, albums = $10 WHERE id = $1",
            )
            .bind(scan_id)
            .bind(s.files_seen as i32)
            .bind(s.identified as i32)
            .bind(s.new_tracks as i32)
            .bind(s.retagged as i32)
            .bind(s.moved as i32)
            .bind(s.returned as i32)
            .bind(s.went_missing as i32)
            .bind(s.unreadable as i32)
            .bind(s.albums as i32)
            .execute(pool)
            .await
        }
        Err(e) => {
            sqlx::query("UPDATE scans SET state = 'failed', finished_at = now(), error = $2 WHERE id = $1")
                .bind(scan_id)
                .bind(format!("{e:#}"))
                .execute(pool)
                .await
        }
    };
    release(lock, library_id).await;
    finished?;
    let summary = result?;
    // New or changed audio gets its ReplayGain measured (phase 2 step 6).
    if let Err(e) = crate::jobs::enqueue_replay_gain(pool, library_id).await {
        tracing::warn!(library = library_id, error = %e, "queueing ReplayGain failed");
    }
    Ok(Outcome::Done(summary))
}

struct Root {
    id: i64,
    path: PathBuf,
    walked: Walked,
}

struct KnownRow {
    id: i64,
    root_id: i64,
}

/// The library's folders, walked (names, sizes and dates; nothing is read).
async fn walk_roots(pool: &PgPool, library_id: i64) -> Result<Vec<Root>> {
    let roots: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, path FROM library_roots WHERE library_id = $1 ORDER BY id")
            .bind(library_id)
            .fetch_all(pool)
            .await?;
    if roots.is_empty() {
        bail!("library {library_id} has no folders");
    }
    tokio::task::spawn_blocking(move || {
        roots
            .into_iter()
            .map(|(id, p)| {
                let path = PathBuf::from(&p);
                let walked = walk::walk(&path).with_context(|| format!("reading folder {p}"))?;
                Ok(Root { id, path, walked })
            })
            .collect::<Result<Vec<_>>>()
    })
    .await?
}

/// Regroup a library without scanning it: after the owner's edits change
/// effective tags. `refresh` names tracks whose overlay rows were removed,
/// so their columns go back to the file's values (tracks that still have an
/// overlay are always rewritten). Busy when a scan holds the library.
pub async fn regroup_library(pool: &PgPool, library_id: i64, settings: &Settings, refresh: &[i64]) -> Result<Outcome> {
    struct Regroup(Vec<i64>);
    impl Edit for Regroup {
        type Output = ();
        async fn run(self, _tx: &mut Transaction<'_, Postgres>) -> Result<((), Option<Vec<i64>>)> {
            Ok(((), Some(self.0)))
        }
    }
    Ok(match edit_library(pool, library_id, settings, Regroup(refresh.to_vec())).await? {
        Locked::Done((), albums) => Outcome::Done(Summary { albums, ..Summary::default() }),
        Locked::Busy => Outcome::Busy,
    })
}

/// Writes to the catalog that change effective tags (the owner's edits),
/// run by `edit_library` under the library's lock.
pub trait Edit: Send {
    type Output: Send;
    /// The edit's writes, and the tracks whose tag columns must follow
    /// (tracks with an overlay always do). `None` rolls the transaction
    /// back and skips the regroup: a refusal the output explains.
    fn run(
        self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> impl Future<Output = Result<(Self::Output, Option<Vec<i64>>)>> + Send;
}

#[derive(Debug)]
pub enum Locked<T> {
    /// The edit's output and, when it committed, the number of albums.
    Done(T, usize),
    /// A scan or another edit holds the library.
    Busy,
}

/// Run `edit` and the regroup it causes in one transaction, under the
/// library's lock (so no scan or other edit runs in between), then make
/// the covers. The lock connection is closed on every outcome.
pub async fn edit_library<E: Edit>(
    pool: &PgPool,
    library_id: i64,
    settings: &Settings,
    edit: E,
) -> Result<Locked<E::Output>> {
    let mut lock = pool.acquire().await?;
    let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(LOCK_BASE + library_id)
        .fetch_one(&mut *lock)
        .await?;
    if !got {
        return Ok(Locked::Busy);
    }
    let result = async {
        let roots = walk_roots(pool, library_id).await?;
        let mut tx = pool.begin().await?;
        let (out, refresh) = edit.run(&mut tx).await?;
        let Some(refresh) = refresh else {
            tx.rollback().await?;
            return Ok(Locked::Done(out, 0));
        };
        let jobs = regroup(&mut tx, library_id, &roots, &refresh).await?;
        let albums = jobs.len();
        tx.commit().await?;
        // The edit is in; a cover that fails is made again by the next scan.
        if let Err(e) = covers(pool, jobs, &roots, settings).await {
            tracing::warn!(library = library_id, "covers after an edit: {e:#}");
        }
        Ok(Locked::Done(out, albums))
    }
    .await;
    release(lock, library_id).await;
    result
}

/// A library held for a long edit committed in parts (decision 99: a write
/// run). The lock stays for the whole run; each part is its own
/// transaction, and the albums of its songs follow when it commits, so a
/// stop, a crash or a restart keeps every part before it. Dropped without
/// `release` (a panic), the lock's connection closes, which frees the
/// library: it is never handed back to the pool still locked.
pub struct Held {
    pool: PgPool,
    library_id: i64,
    settings: Settings,
    lock: Option<sqlx::PgConnection>,
    roots: Vec<Root>,
}

/// Take a library for a run, or `None` when a scan or another edit has it.
pub async fn hold_library(pool: &PgPool, library_id: i64, settings: &Settings) -> Result<Option<Held>> {
    let mut lock = pool.acquire().await?.detach();
    let got: bool =
        sqlx::query_scalar("SELECT pg_try_advisory_lock($1)").bind(LOCK_BASE + library_id).fetch_one(&mut lock).await?;
    if !got {
        sqlx::Connection::close(lock).await.ok();
        return Ok(None);
    }
    let held = Held { pool: pool.clone(), library_id, settings: settings.clone(), lock: Some(lock), roots: Vec::new() };
    match walk_roots(pool, library_id).await {
        Ok(roots) => Ok(Some(Held { roots, ..held })),
        Err(e) => {
            held.release().await;
            Err(e)
        }
    }
}

impl Held {
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// A part's transaction.
    pub async fn begin(&self) -> Result<Transaction<'static, Postgres>> {
        Ok(self.pool.begin().await?)
    }

    /// Commit a part: the albums of `refresh` regrouped in it first, their
    /// covers made after (a cover that fails is made again by the next
    /// scan).
    pub async fn commit(&self, mut tx: Transaction<'static, Postgres>, refresh: &[i64]) -> Result<()> {
        if refresh.is_empty() {
            tx.commit().await?;
            return Ok(());
        }
        let jobs = regroup(&mut tx, self.library_id, &self.roots, refresh).await?;
        tx.commit().await?;
        if let Err(e) = covers(&self.pool, jobs, &self.roots, &self.settings).await {
            tracing::warn!(library = self.library_id, "covers after a write: {e:#}");
        }
        Ok(())
    }

    pub async fn release(mut self) {
        if let Some(mut lock) = self.lock.take() {
            let _ =
                sqlx::query("SELECT pg_advisory_unlock($1)").bind(LOCK_BASE + self.library_id).execute(&mut lock).await;
            sqlx::Connection::close(lock).await.ok();
        }
    }
}

/// Release a library's lock: unlocked on its connection (done before
/// this returns, so a scan right after finds the library free), then
/// the connection closed, which releases it anyway if the unlock failed
/// (a pooled connection would keep it). Closing alone left a moment in
/// which the server still held the lock: a scan right after a failed
/// one was turned away as busy.
async fn release(mut lock: sqlx::pool::PoolConnection<sqlx::Postgres>, library_id: i64) {
    let _ = sqlx::query("SELECT pg_advisory_unlock($1)").bind(LOCK_BASE + library_id).execute(&mut *lock).await;
    lock.close().await.ok();
}

async fn run(pool: &PgPool, library_id: i64, scan_id: i64, settings: &Settings) -> Result<Summary> {
    let mut summary = Summary::default();

    // 1. Walk.
    let roots = walk_roots(pool, library_id).await?;
    let mut found: Vec<Found> = Vec::new();
    let mut located: Vec<(i64, PathBuf, String)> = Vec::new(); // root id, absolute path, relative path
    for r in &roots {
        for f in &r.walked.audio {
            found.push(Found { path: format!("{}/{}", r.id, f.rel), size: f.size, mtime: f.mtime_ns, identity: None });
            located.push((r.id, r.path.join(&f.rel), f.rel.clone()));
        }
    }
    summary.files_seen = found.len();

    // 2. What the catalog knows.
    let rows: Vec<(i64, i64, String, i64, i64, String, bool)> = sqlx::query_as(
        "SELECT id, root_id, path, size, mtime_ns, identity, missing_since IS NOT NULL \
         FROM tracks WHERE library_id = $1 ORDER BY id",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await?;
    let mut known_rows = Vec::with_capacity(rows.len());
    let mut known = Vec::with_capacity(rows.len());
    for (id, root_id, path, size, mtime, ident, missing) in rows {
        known.push(Known {
            path: format!("{root_id}/{path}"),
            size: size as u64,
            mtime,
            identity: ident.parse::<Identity>().with_context(|| format!("track {id} has a bad identity"))?,
            missing,
        });
        known_rows.push(KnownRow { id, root_id });
    }

    // A root that comes back empty while the catalog has tracks there is a
    // missing mount, not a deleted library.
    for r in &roots {
        let present = known_rows.iter().zip(&known).filter(|(k, kk)| k.root_id == r.id && !kk.missing).count();
        if r.walked.audio.is_empty() && present > 0 {
            bail!(
                "folder {} has no audio files but the catalog has {present} tracks there; \
                 not marking them missing (is the folder mounted?)",
                r.path.display()
            );
        }
    }
    sqlx::query("UPDATE scans SET files_seen = $2 WHERE id = $1")
        .bind(scan_id)
        .bind(summary.files_seen as i32)
        .execute(pool)
        .await?;

    // 3. Read what changed, in parallel, with progress in the scan row.
    let need = identity::needs_identity(&known, &found);
    let paths: Vec<PathBuf> = need.iter().map(|&i| located[i].1.clone()).collect();
    let done = Arc::new(AtomicUsize::new(0));
    let workers = settings.workers;
    let job = {
        let done = done.clone();
        tokio::task::spawn_blocking(move || {
            parallel_map(&paths, workers, |p| {
                let r = probe::probe(p);
                done.fetch_add(1, Ordering::Relaxed);
                r
            })
        })
    };
    tokio::pin!(job);
    let results = loop {
        tokio::select! {
            r = &mut job => break r?,
            _ = tokio::time::sleep(Duration::from_secs(2)) => {
                sqlx::query("UPDATE scans SET identified = $2 WHERE id = $1")
                    .bind(scan_id)
                    .bind(done.load(Ordering::Relaxed) as i32)
                    .execute(pool)
                    .await?;
            }
        }
    };
    let mut probes: HashMap<usize, Probe> = HashMap::new();
    let mut unreadable: HashSet<usize> = HashSet::new();
    for (&fi, r) in need.iter().zip(results) {
        match r {
            Ok(p) => {
                found[fi].identity = Some(p.identity);
                probes.insert(fi, p);
            }
            Err(e) => {
                tracing::warn!(path = %located[fi].1.display(), error = %e, "unreadable file; its track is left as it was");
                unreadable.insert(fi);
            }
        }
    }
    summary.identified = probes.len();
    summary.unreadable = unreadable.len();

    // 4. The ladder, without unreadable files and the tracks at their paths
    // (an unreadable file is not a deleted one).
    let bad_paths: HashSet<&str> = unreadable.iter().map(|&i| found[i].path.as_str()).collect();
    let fidx: Vec<usize> = (0..found.len()).filter(|i| !unreadable.contains(i)).collect();
    let kidx: Vec<usize> = (0..known.len()).filter(|&k| !bad_paths.contains(known[k].path.as_str())).collect();
    let f2: Vec<Found> = fidx.iter().map(|&i| found[i].clone()).collect();
    let k2: Vec<Known> = kidx.iter().map(|&k| known[k].clone()).collect();
    let plan = identity::reconcile(&k2, &f2)?;

    // 5. Write. Moved tracks first get a placeholder path so a swap never
    // trips the one-present-track-per-path index.
    let mut tx = pool.begin().await?;
    for p in plan.present.iter().filter(|p| p.change == Change::Moved) {
        sqlx::query("UPDATE tracks SET path = E'\\x01' || id::text WHERE id = $1")
            .bind(known_rows[kidx[p.known]].id)
            .execute(&mut *tx)
            .await?;
    }
    for &m in &plan.missing {
        sqlx::query("UPDATE tracks SET missing_since = now() WHERE id = $1")
            .bind(known_rows[kidx[m]].id)
            .execute(&mut *tx)
            .await?;
        summary.went_missing += 1;
    }
    for p in &plan.present {
        let fi = fidx[p.found];
        let id = known_rows[kidx[p.known]].id;
        match probes.get(&fi) {
            Some(pr) => update_track(&mut tx, id, &located[fi], &found[fi], pr).await?,
            None if p.was_missing => {
                sqlx::query("UPDATE tracks SET missing_since = NULL, updated_at = now() WHERE id = $1")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            None => {}
        }
        if p.was_missing {
            summary.returned += 1;
        } else {
            match p.change {
                Change::Retagged => summary.retagged += 1,
                Change::Moved => summary.moved += 1,
                Change::Unchanged => {}
            }
        }
    }
    for n in &plan.new {
        let fi = fidx[n.found];
        let pr = probes.get(&fi).context("a new file without a probe")?;
        insert_track(&mut tx, library_id, &located[fi], &found[fi], pr).await?;
        summary.new_tracks += 1;
    }

    // 6. Albums, discs and artists for the whole library.
    let jobs = regroup(&mut tx, library_id, &roots, &[]).await?;
    summary.albums = jobs.len();
    tx.commit().await?;

    // 7. Covers (outside the transaction: slow, and safe to redo).
    covers(pool, jobs, &roots, settings).await?;

    // 8. Lyrics files next to the audio (phase 2 step 7).
    sidecars(pool, library_id, &roots).await?;
    Ok(summary)
}

/// The largest lyrics file read; longer ones are skipped.
const MAX_LYRICS_BYTES: u64 = 256 * 1024;

/// Keep the `lyrics` rows of source `sidecar` in step with the `.lrc` files
/// beside the library's present tracks: read new or changed ones, drop the
/// rows of files that went.
async fn sidecars(pool: &PgPool, library_id: i64, roots: &[Root]) -> Result<()> {
    type Row = (i64, i64, String, Option<i64>, Option<i64>);
    let tracks: Vec<Row> = sqlx::query_as(
        "SELECT t.id, t.root_id, t.path, l.sidecar_size, l.sidecar_mtime FROM tracks t \
         LEFT JOIN lyrics l ON l.track_id = t.id AND l.source = 'sidecar' \
         WHERE t.library_id = $1 AND t.missing_since IS NULL",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await?;
    let by_root: HashMap<i64, &Root> = roots.iter().map(|r| (r.id, r)).collect();
    let mut gone = Vec::new();
    let mut read: Vec<(i64, PathBuf, i64, i64)> = Vec::new();
    for (id, root_id, path, size, mtime) in tracks {
        let Some(root) = by_root.get(&root_id) else { continue };
        match root.walked.lyrics.get(walk::stem(&path)) {
            Some(f) if f.size <= MAX_LYRICS_BYTES => {
                if size != Some(f.size as i64) || mtime != Some(f.mtime_ns) {
                    read.push((id, root.path.join(&f.rel), f.size as i64, f.mtime_ns));
                }
            }
            _ if size.is_some() => gone.push(id),
            _ => {}
        }
    }
    if !gone.is_empty() {
        sqlx::query("DELETE FROM lyrics WHERE source = 'sidecar' AND track_id = ANY($1)")
            .bind(&gone)
            .execute(pool)
            .await?;
    }
    if read.is_empty() {
        return Ok(());
    }
    let texts = tokio::task::spawn_blocking(move || {
        read.into_iter()
            .filter_map(|(id, p, size, mtime)| {
                let bytes = std::fs::read(&p).ok()?;
                Some((id, String::from_utf8_lossy(&bytes).replace('\0', ""), size, mtime))
            })
            .collect::<Vec<_>>()
    })
    .await?;
    for (id, text, size, mtime) in texts {
        sqlx::query(
            "INSERT INTO lyrics (track_id, source, text, sidecar_size, sidecar_mtime) VALUES ($1, 'sidecar', $2, $3, $4) \
             ON CONFLICT (track_id, source) DO UPDATE SET text = EXCLUDED.text, sidecar_size = EXCLUDED.sidecar_size, \
               sidecar_mtime = EXCLUDED.sidecar_mtime, updated_at = now()",
        )
        .bind(id)
        .bind(text)
        .bind(size)
        .bind(mtime)
        .execute(pool)
        .await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Track rows.

const FIELDS: &[&str] = &[
    "title",
    "artist",
    "album",
    "album_artist",
    "track_number",
    "track_total",
    "disc_number",
    "disc_total",
    "disc_subtitle",
    "date",
    "year",
    "original_year",
    "genres",
    "compilation",
    "sort_title",
    "sort_artist",
    "sort_album",
    "sort_album_artist",
    "mb_recording",
    "mb_release",
    "mb_release_group",
    "rg_track_gain",
    "rg_track_peak",
    "rg_album_gain",
    "rg_album_peak",
    "lyrics",
    "has_picture",
    "codec",
    "sample_rate",
    "channels",
    "bits_per_sample",
    "bitrate_kbps",
    "duration_ms",
    "total_samples",
    "encoder_delay",
    "encoder_padding",
];

/// Every column a track takes from its file (where it is, what it is, its
/// tags and the fields derived from them), for moving a file's facts onto
/// another track (a relink).
pub fn file_columns() -> Vec<&'static str> {
    let mut c = vec!["root_id", "path", "size", "mtime_ns", "identity", "container", "tags"];
    c.extend(FIELDS);
    c
}

/// The columns every write sets, after the id or library id: root, path,
/// size, mtime, identity, container, tags, then `FIELDS`.
const FIXED: usize = 7;

static INSERT_SQL: LazyLock<String> = LazyLock::new(|| {
    let cols = FIELDS.join(", ");
    let n = 1 + FIXED + FIELDS.len();
    let params: Vec<String> = (1..=n).map(|i| format!("${i}")).collect();
    format!(
        "INSERT INTO tracks (library_id, root_id, path, size, mtime_ns, identity, container, tags, {cols}) \
         VALUES ({})",
        params.join(", ")
    )
});

static UPDATE_SQL: LazyLock<String> = LazyLock::new(|| {
    let mut sets = vec![
        "root_id = $2".to_string(),
        "path = $3".into(),
        "size = $4".into(),
        "mtime_ns = $5".into(),
        "identity = $6".into(),
        "container = $7".into(),
        "tags = $8".into(),
    ];
    for (i, f) in FIELDS.iter().enumerate() {
        sets.push(format!("{f} = ${}", i + 2 + FIXED));
    }
    format!("UPDATE tracks SET {}, missing_since = NULL, updated_at = now() WHERE id = $1", sets.join(", "))
});

type Q<'q> = sqlx::query::Query<'q, Postgres, sqlx::postgres::PgArguments>;

/// The columns an overlay can change (a subset of `FIELDS`).
const TAG_FIELDS: &[&str] = &[
    "title",
    "artist",
    "album",
    "album_artist",
    "track_number",
    "track_total",
    "disc_number",
    "disc_total",
    "disc_subtitle",
    "date",
    "year",
    "original_year",
    "genres",
    "compilation",
    "sort_title",
    "sort_artist",
    "sort_album",
    "sort_album_artist",
];

static TAG_UPDATE_SQL: LazyLock<String> = LazyLock::new(|| {
    let sets: Vec<String> = TAG_FIELDS.iter().enumerate().map(|(i, f)| format!("{f} = ${}", i + 2)).collect();
    format!("UPDATE tracks SET {} WHERE id = $1", sets.join(", "))
});

fn bind_tag_fields<'q>(q: Q<'q>, t: &'q Track) -> Q<'q> {
    q.bind(&t.title)
        .bind(&t.artist)
        .bind(&t.album)
        .bind(&t.album_artist)
        .bind(n32(t.track_number))
        .bind(n32(t.track_total))
        .bind(n32(t.disc_number))
        .bind(n32(t.disc_total))
        .bind(&t.disc_subtitle)
        .bind(&t.date)
        .bind(t.year)
        .bind(t.original_year)
        .bind(&t.genres)
        .bind(t.compilation)
        .bind(&t.sort.title)
        .bind(&t.sort.artist)
        .bind(&t.sort.album)
        .bind(&t.sort.album_artist)
}

/// The overlays of a library's tracks. A row that no longer parses (a field
/// renamed in a later version) is skipped with a warning, never fatal.
async fn load_overlays(tx: &mut Transaction<'_, Postgres>, library_id: i64) -> Result<HashMap<i64, Overlay>> {
    let rows: Vec<(i64, String, Option<serde_json::Value>)> = sqlx::query_as(
        "SELECT o.track_id, o.field, o.value FROM overlays o JOIN tracks t ON t.id = o.track_id \
         WHERE t.library_id = $1 ORDER BY o.track_id",
    )
    .bind(library_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut by_track: HashMap<i64, Vec<(String, Option<serde_json::Value>)>> = HashMap::new();
    for (id, field, value) in rows {
        by_track.entry(id).or_default().push((field, value));
    }
    Ok(by_track
        .into_iter()
        .map(|(id, rows)| {
            let (o, skipped) = Overlay::from_rows(rows.iter().map(|(f, v)| (f.as_str(), v.as_ref())));
            if !skipped.is_empty() {
                tracing::warn!(track = id, ?skipped, "overlay fields skipped");
            }
            (id, o)
        })
        .collect())
}

fn n32(v: Option<u32>) -> Option<i32> {
    v.map(|x| i32::try_from(x).unwrap_or(i32::MAX))
}

fn n64(v: Option<u64>) -> Option<i64> {
    v.map(|x| i64::try_from(x).unwrap_or(i64::MAX))
}

fn bind_row<'q>(q: Q<'q>, located: &'q (i64, PathBuf, String), f: &'q Found, p: &'q Probe) -> Q<'q> {
    // The file's values; regroup lays the owner's overlay over them.
    let t = effective(&p.bags, &Overlay::default(), &located.2);
    let s = &p.stream;
    q.bind(located.0)
        .bind(&located.2)
        .bind(f.size as i64)
        .bind(f.mtime)
        .bind(p.identity.to_string())
        .bind(format!("{:?}", p.container).to_ascii_lowercase())
        .bind(Json(&p.bags))
        .bind(t.title)
        .bind(t.artist)
        .bind(t.album)
        .bind(t.album_artist)
        .bind(n32(t.track_number))
        .bind(n32(t.track_total))
        .bind(n32(t.disc_number))
        .bind(n32(t.disc_total))
        .bind(t.disc_subtitle)
        .bind(t.date)
        .bind(t.year)
        .bind(t.original_year)
        .bind(t.genres)
        .bind(t.compilation)
        .bind(t.sort.title)
        .bind(t.sort.artist)
        .bind(t.sort.album)
        .bind(t.sort.album_artist)
        .bind(t.mbid.recording)
        .bind(t.mbid.release)
        .bind(t.mbid.release_group)
        .bind(t.replay_gain.track_gain)
        .bind(t.replay_gain.track_peak)
        .bind(t.replay_gain.album_gain)
        .bind(t.replay_gain.album_peak)
        .bind(t.lyrics.map(|l| if l.synced { "synced" } else { "plain" }))
        .bind(t.has_picture)
        .bind(&s.codec)
        .bind(n32(s.sample_rate))
        .bind(s.channels.map(i16::from))
        .bind(s.bits_per_sample.map(i16::from))
        .bind(n32(s.bitrate_kbps))
        .bind(n64(s.duration_ms))
        .bind(n64(s.total_samples))
        .bind(n32(s.encoder_delay))
        .bind(n32(s.encoder_padding))
}

async fn insert_track(
    tx: &mut Transaction<'_, Postgres>,
    library_id: i64,
    located: &(i64, PathBuf, String),
    f: &Found,
    p: &Probe,
) -> Result<()> {
    bind_row(sqlx::query(&INSERT_SQL).bind(library_id), located, f, p).execute(&mut **tx).await?;
    Ok(())
}

/// After a write to a file: its row takes the new size, mtime and tags,
/// so the next scan sees nothing to do. The regroup lays the overlay on.
#[allow(clippy::too_many_arguments)]
pub async fn rewrite_track_file(
    tx: &mut Transaction<'_, Postgres>,
    id: i64,
    root_id: i64,
    abs: PathBuf,
    rel: String,
    size: u64,
    mtime: i64,
    p: &Probe,
) -> Result<()> {
    let f = Found { path: format!("{root_id}/{rel}"), size, mtime, identity: Some(p.identity) };
    update_track(tx, id, &(root_id, abs, rel), &f, p).await
}

async fn update_track(
    tx: &mut Transaction<'_, Postgres>,
    id: i64,
    located: &(i64, PathBuf, String),
    f: &Found,
    p: &Probe,
) -> Result<()> {
    bind_row(sqlx::query(&UPDATE_SQL).bind(id), located, f, p).execute(&mut **tx).await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Albums and artists.

/// What the cover step needs about one album.
pub struct CoverJob {
    album_id: i64,
    current_source: Option<String>,
    /// The cover in use, if any: its thumbnails must exist.
    current_hash: Option<String>,
    /// Folders to look in for a cover image, best first (`<root id>/<dir>`).
    dirs: Vec<String>,
    /// The owner's uploaded cover (overlay `cover`), which wins over the
    /// files: the one most of the album's tracks carry, the first on a tie.
    upload: Option<String>,
    /// Tracks in play order: id, absolute path, size, mtime, front cover,
    /// any picture.
    tracks: Vec<(i64, PathBuf, i64, i64, bool, bool)>,
}

/// One artist credit: the folded name is the key (decision 29).
fn credits(
    names: &[String],
    mbids: &[String],
    sort: Option<&String>,
) -> Vec<(String, String, Option<String>, Option<String>)> {
    names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let mbid = (mbids.len() == names.len()).then(|| mbids[i].clone());
            let sort = (names.len() == 1).then(|| sort.cloned()).flatten();
            (format!("name:{}", fold(n)), n.clone(), sort, mbid)
        })
        .filter(|(k, ..)| k != "name:")
        .collect()
}

/// The library's album artists with their album counts (the artists page).
pub async fn rebuild_library_artists(conn: &mut sqlx::PgConnection, library_id: i64) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM library_artists WHERE library_id = $1").bind(library_id).execute(&mut *conn).await?;
    sqlx::query(
        "INSERT INTO library_artists (library_id, artist_id, albums) \
         SELECT $1, aa.artist_id, count(*) FROM album_artists aa JOIN albums a ON a.id = aa.album_id \
         WHERE a.library_id = $1 GROUP BY aa.artist_id",
    )
    .bind(library_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// A present track as regroup reads it: id, root id, path, tag bags, size,
/// mtime, search text, duration, codec.
type GroupRow = (i64, i64, String, Json<Vec<TagBag>>, i64, i64, String, Option<i64>, Option<String>);

/// What search matches a track by: title, artist, album, album artist,
/// folded like core compares names.
pub fn track_search_text(t: &Track) -> String {
    let parts = [&t.title, &t.artist, &t.album, &t.album_artist];
    fold(&parts.iter().filter_map(|p| p.as_deref()).collect::<Vec<_>>().join(" "))
}

/// Per-album facts the browse pages read without touching tracks.
struct AlbumFacts {
    search_text: String,
    sort_title: String,
    sort_artist: String,
    duration_ms: i64,
    formats: Vec<String>,
    genres: Vec<String>,
}

impl AlbumFacts {
    fn of(a: &album::Album, artist: Option<&str>, members: &[usize], tracks: &[Track], rows: &[GroupRow]) -> Self {
        let title = a.title.as_deref().unwrap_or("");
        let first = members.first().map(|&i| &tracks[i]);
        let artist_display = artist.unwrap_or("Various Artists");
        let mut formats: Vec<String> = Vec::new();
        let mut genres: Vec<String> = Vec::new();
        let mut duration_ms = 0;
        for &i in members {
            duration_ms += rows[i].7.unwrap_or(0);
            if let Some(c) = &rows[i].8
                && !formats.contains(c)
            {
                formats.push(c.clone());
            }
            for g in &tracks[i].genres {
                if !genres.iter().any(|x| x.eq_ignore_ascii_case(g)) {
                    genres.push(g.clone());
                }
            }
        }
        AlbumFacts {
            search_text: fold(&format!("{title} {}", artist.unwrap_or(""))),
            sort_title: sort_key(title, first.and_then(|t| t.sort.album.as_deref()), DEFAULT_ARTICLES),
            sort_artist: sort_key(
                artist_display,
                first.and_then(|t| t.sort.album_artist.as_deref()).filter(|_| artist.is_some()),
                DEFAULT_ARTICLES,
            ),
            duration_ms,
            formats,
            genres,
        }
    }
}

fn dir_of(p: &str) -> &str {
    p.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

async fn regroup(
    tx: &mut Transaction<'_, Postgres>,
    library_id: i64,
    roots: &[Root],
    refresh: &[i64],
) -> Result<Vec<CoverJob>> {
    let rows: Vec<GroupRow> = sqlx::query_as(
        "SELECT id, root_id, path, tags, size, mtime_ns, search_text, duration_ms, codec FROM tracks \
         WHERE library_id = $1 AND missing_since IS NULL ORDER BY id",
    )
    .bind(library_id)
    .fetch_all(&mut **tx)
    .await?;
    let overlays = load_overlays(tx, library_id).await?;
    let none = Overlay::default();
    let tracks: Vec<Track> =
        rows.iter().map(|r| effective(&r.3.0, overlays.get(&r.0).unwrap_or(&none), &r.2)).collect();
    // Columns follow the effective tags: every track with an overlay, and
    // those whose overlay just went (back to the file's values).
    let mut rewrite: Vec<usize> = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        if overlays.contains_key(&r.0) || refresh.contains(&r.0) {
            rewrite.push(i);
        }
    }
    for &i in &rewrite {
        bind_tag_fields(sqlx::query(&TAG_UPDATE_SQL).bind(rows[i].0), &tracks[i]).execute(&mut **tx).await?;
    }
    let keys: Vec<String> = rows.iter().map(|r| format!("{}/{}", r.1, r.2)).collect();
    let placed: Vec<Placed> = keys.iter().zip(&tracks).map(|(path, track)| Placed { path, track }).collect();
    let albums = album::group(&placed);
    let root_paths: HashMap<i64, &Path> = roots.iter().map(|r| (r.id, r.path.as_path())).collect();

    let (mut t_ids, mut t_albums, mut t_discs, mut t_pos) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut kept = Vec::with_capacity(albums.len());
    let mut jobs = Vec::with_capacity(albums.len());
    let mut artists: HashMap<String, (String, Option<String>, Option<String>)> = HashMap::new();
    let (mut ta_track, mut ta_pos, mut ta_key) = (Vec::new(), Vec::new(), Vec::new());
    let (mut aa_album, mut aa_pos, mut aa_key) = (Vec::new(), Vec::new(), Vec::new());

    // Search text per track, written only when it changed.
    let (mut st_ids, mut st_texts) = (Vec::new(), Vec::new());
    for (i, t) in tracks.iter().enumerate() {
        let text = track_search_text(t);
        if text != rows[i].6 {
            st_ids.push(rows[i].0);
            st_texts.push(text);
        }
    }
    sqlx::query(
        "UPDATE tracks t SET search_text = u.s FROM UNNEST($1::bigint[], $2::text[]) AS u(id, s) WHERE t.id = u.id",
    )
    .bind(&st_ids)
    .bind(&st_texts)
    .execute(&mut **tx)
    .await?;
    // The library's vocabulary, for forgiving typos (browse::search).
    let mut vocabulary: Vec<String> =
        tracks.iter().flat_map(|t| crate::browse::words(&track_search_text(t)).collect::<Vec<_>>()).collect();
    vocabulary.sort_unstable();
    vocabulary.dedup();
    sqlx::query("DELETE FROM search_words WHERE library_id = $1").bind(library_id).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO search_words (library_id, word) SELECT $1, w FROM UNNEST($2::text[]) AS w")
        .bind(library_id)
        .bind(&vocabulary)
        .execute(&mut **tx)
        .await?;

    for (i, t) in tracks.iter().enumerate() {
        for (pos, (key, name, sort, mbid)) in
            credits(&t.artists, &t.mbid.artists, t.sort.artist.as_ref()).into_iter().enumerate()
        {
            artists.entry(key.clone()).or_insert((name, sort, mbid));
            ta_track.push(rows[i].0);
            ta_pos.push(pos as i32);
            ta_key.push(key);
        }
    }

    // An album keeps its id when its grouping key changes (an edited title
    // or album artist): a key never seen before takes over the album, no
    // longer keyed, whose tracks it holds the most of.
    let old: Vec<(i64, String)> = sqlx::query_as("SELECT id, grouping_key FROM albums WHERE library_id = $1")
        .bind(library_id)
        .fetch_all(&mut **tx)
        .await?;
    let old_keys: HashSet<&str> = old.iter().map(|(_, k)| k.as_str()).collect();
    let new_keys: HashSet<&str> = albums.iter().map(|a| a.key.as_str()).collect();
    let mut orphans: HashSet<i64> =
        old.iter().filter(|(_, k)| !new_keys.contains(k.as_str())).map(|(id, _)| *id).collect();
    if !orphans.is_empty() {
        let previous: HashMap<i64, i64> = sqlx::query_as::<_, (i64, i64)>(
            "SELECT id, album_id FROM tracks WHERE library_id = $1 AND album_id IS NOT NULL",
        )
        .bind(library_id)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .collect();
        for a in albums.iter().filter(|a| !old_keys.contains(a.key.as_str())) {
            let mut counts: HashMap<i64, usize> = HashMap::new();
            for ti in a.discs.iter().flat_map(|d| d.tracks.iter()) {
                if let Some(old_id) = previous.get(&rows[*ti].0).filter(|id| orphans.contains(id)) {
                    *counts.entry(*old_id).or_default() += 1;
                }
            }
            if let Some((&old_id, _)) = counts.iter().max_by(|x, y| x.1.cmp(y.1).then(y.0.cmp(x.0))) {
                sqlx::query("UPDATE albums SET grouping_key = $2 WHERE id = $1")
                    .bind(old_id)
                    .bind(&a.key)
                    .execute(&mut **tx)
                    .await?;
                orphans.remove(&old_id);
            }
        }
    }

    for a in &albums {
        let (kind, name) = match &a.artist {
            AlbumArtist::Tagged(n) => ("tagged", Some(n.clone())),
            AlbumArtist::TrackArtist(n) => ("track", Some(n.clone())),
            AlbumArtist::Various => ("various", None),
        };
        let members: Vec<usize> = a.discs.iter().flat_map(|d| d.tracks.iter().copied()).collect();
        let facts = AlbumFacts::of(a, name.as_deref(), &members, &tracks, &rows);
        let (id, current_source, current_hash): (i64, Option<String>, Option<String>) = sqlx::query_as(
            "INSERT INTO albums (library_id, grouping_key, family, title, artist_name, artist_kind, mb_release, \
             compilation, year, disc_total, issues, added_at, search_text, sort_title, sort_artist, track_count, \
             duration_ms, formats, genres) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, now(), $12, $13, $14, $15, $16, $17, $18) \
             ON CONFLICT (library_id, grouping_key) DO UPDATE SET family = EXCLUDED.family, title = EXCLUDED.title, \
             artist_name = EXCLUDED.artist_name, artist_kind = EXCLUDED.artist_kind, mb_release = EXCLUDED.mb_release, \
             compilation = EXCLUDED.compilation, year = EXCLUDED.year, disc_total = EXCLUDED.disc_total, \
             issues = EXCLUDED.issues, search_text = EXCLUDED.search_text, sort_title = EXCLUDED.sort_title, \
             sort_artist = EXCLUDED.sort_artist, track_count = EXCLUDED.track_count, \
             duration_ms = EXCLUDED.duration_ms, formats = EXCLUDED.formats, genres = EXCLUDED.genres, \
             updated_at = now() \
             RETURNING id, cover_source, (SELECT hash FROM covers WHERE covers.id = albums.cover_id)",
        )
        .bind(library_id)
        .bind(&a.key)
        .bind(&a.family)
        .bind(&a.title)
        .bind(name)
        .bind(kind)
        .bind(&a.release)
        .bind(a.compilation)
        .bind(a.year)
        .bind(a.disc_total as i32)
        .bind(Json(&a.issues))
        .bind(&facts.search_text)
        .bind(&facts.sort_title)
        .bind(&facts.sort_artist)
        .bind(members.len() as i32)
        .bind(facts.duration_ms)
        .bind(&facts.formats)
        .bind(&facts.genres)
        .fetch_one(&mut **tx)
        .await?;
        kept.push(id);

        sqlx::query("DELETE FROM discs WHERE album_id = $1").bind(id).execute(&mut **tx).await?;
        let mut order: Vec<usize> = Vec::new();
        for d in &a.discs {
            sqlx::query("INSERT INTO discs (album_id, number, subtitle) VALUES ($1, $2, $3)")
                .bind(id)
                .bind(d.number as i32)
                .bind(&d.subtitle)
                .execute(&mut **tx)
                .await?;
            for (pos, &ti) in d.tracks.iter().enumerate() {
                t_ids.push(rows[ti].0);
                t_albums.push(id);
                t_discs.push(d.number as i32);
                t_pos.push(pos as i32 + 1);
                order.push(ti);
            }
        }

        // Album artists: the tagged album artists, or the shared track artists.
        let first = order.first().map(|&ti| &tracks[ti]);
        let album_credits = match (&a.artist, first) {
            (AlbumArtist::Tagged(n), _) => order
                .iter()
                .map(|&ti| &tracks[ti])
                .find(|t| t.album_artist.as_ref() == Some(n))
                .map(|t| credits(&t.album_artists, &t.mbid.album_artists, t.sort.album_artist.as_ref()))
                .unwrap_or_default(),
            (AlbumArtist::TrackArtist(_), Some(t)) => credits(&t.artists, &t.mbid.artists, t.sort.artist.as_ref()),
            _ => Vec::new(),
        };
        for (pos, (key, name, sort, mbid)) in album_credits.into_iter().enumerate() {
            artists.entry(key.clone()).or_insert((name, sort, mbid));
            aa_album.push(id);
            aa_pos.push(pos as i32);
            aa_key.push(key);
        }

        let mut dirs = vec![a.family.clone()];
        for &ti in &order {
            let d = dir_of(&keys[ti]).to_string();
            if !dirs.contains(&d) {
                dirs.push(d);
            }
        }
        let mut uploads: Vec<(&String, usize)> = Vec::new();
        for &ti in &order {
            if let Some(h) = &tracks[ti].cover {
                match uploads.iter_mut().find(|(x, _)| *x == h) {
                    Some(e) => e.1 += 1,
                    None => uploads.push((h, 1)),
                }
            }
        }
        // max_by_key keeps the last of equals: reverse so the first wins.
        let upload = uploads.iter().rev().max_by_key(|(_, n)| *n).map(|(h, _)| (*h).clone());
        jobs.push(CoverJob {
            album_id: id,
            current_source,
            current_hash,
            dirs,
            upload,
            tracks: order
                .iter()
                .map(|&ti| {
                    let r = &rows[ti];
                    let pics = r.3.0.iter().flat_map(|b| &b.pictures);
                    let front = pics.clone().any(|p| p.kind == 3);
                    let any = pics.count() > 0;
                    let abs = root_paths.get(&r.1).map(|p| p.join(&r.2)).unwrap_or_default();
                    (r.0, abs, r.4, r.5, front, any)
                })
                .collect(),
        });
    }

    sqlx::query(
        "UPDATE tracks t SET album_id = u.a, album_disc = u.d, album_position = u.p \
         FROM UNNEST($1::bigint[], $2::bigint[], $3::int[], $4::int[]) AS u(id, a, d, p) WHERE t.id = u.id",
    )
    .bind(&t_ids)
    .bind(&t_albums)
    .bind(&t_discs)
    .bind(&t_pos)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM albums WHERE library_id = $1 AND NOT (id = ANY($2))")
        .bind(library_id)
        .bind(&kept)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "UPDATE albums a SET added_at = m.first FROM \
         (SELECT album_id, min(created_at) AS first FROM tracks \
          WHERE library_id = $1 AND album_id IS NOT NULL AND missing_since IS NULL GROUP BY album_id) m \
         WHERE a.id = m.album_id AND a.added_at IS DISTINCT FROM m.first",
    )
    .bind(library_id)
    .execute(&mut **tx)
    .await?;

    // Artists: upsert every credited name, then rebuild this library's links.
    let (mut ak, mut an, mut asort, mut ambid) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut asearch, mut akey) = (Vec::new(), Vec::new());
    for (k, (n, s, m)) in &artists {
        ak.push(k.clone());
        an.push(n.clone());
        asort.push(s.clone());
        ambid.push(m.clone());
        asearch.push(fold(n));
        akey.push(sort_key(n, s.as_deref(), DEFAULT_ARTICLES));
    }
    sqlx::query(
        "INSERT INTO artists (key, name, sort_name, mbid, search_text, sort_key) \
         SELECT * FROM UNNEST($1::text[], $2::text[], $3::text[], $4::text[], $5::text[], $6::text[]) \
         ON CONFLICT (key) DO UPDATE SET name = EXCLUDED.name, \
         sort_name = COALESCE(EXCLUDED.sort_name, artists.sort_name), mbid = COALESCE(EXCLUDED.mbid, artists.mbid), \
         search_text = EXCLUDED.search_text, \
         sort_key = CASE WHEN EXCLUDED.sort_name IS NULL AND artists.sort_name IS NOT NULL \
                         THEN artists.sort_key ELSE EXCLUDED.sort_key END",
    )
    .bind(&ak)
    .bind(&an)
    .bind(&asort)
    .bind(&ambid)
    .bind(&asearch)
    .bind(&akey)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM track_artists WHERE track_id IN (SELECT id FROM tracks WHERE library_id = $1)")
        .bind(library_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO track_artists (track_id, position, artist_id) \
         SELECT u.t, u.p, a.id FROM UNNEST($1::bigint[], $2::int[], $3::text[]) AS u(t, p, k) \
         JOIN artists a ON a.key = u.k",
    )
    .bind(&ta_track)
    .bind(&ta_pos)
    .bind(&ta_key)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM album_artists WHERE album_id IN (SELECT id FROM albums WHERE library_id = $1)")
        .bind(library_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO album_artists (album_id, position, artist_id) \
         SELECT u.al, u.p, a.id FROM UNNEST($1::bigint[], $2::int[], $3::text[]) AS u(al, p, k) \
         JOIN artists a ON a.key = u.k",
    )
    .bind(&aa_album)
    .bind(&aa_pos)
    .bind(&aa_key)
    .execute(&mut **tx)
    .await?;
    rebuild_library_artists(tx, library_id).await?;
    sqlx::query(
        "DELETE FROM artists a WHERE NOT EXISTS (SELECT 1 FROM track_artists t WHERE t.artist_id = a.id) \
         AND NOT EXISTS (SELECT 1 FROM album_artists b WHERE b.artist_id = a.id)",
    )
    .execute(&mut **tx)
    .await?;
    Ok(jobs)
}

// ---------------------------------------------------------------------------
// Covers.

enum CoverSource {
    File(PathBuf),
    Embedded(PathBuf),
    /// An uploaded cover, by hash; the bytes come from the database.
    Upload(String),
}

/// The cover to use: a cover image in the album's folders (`cover` before
/// `folder` before `front` before `album`, the album folder before disc
/// folders), else the first embedded front cover, else any embedded
/// picture. The signature changes when the source does.
fn pick(job: &CoverJob, images: &HashMap<String, (PathBuf, Vec<FileEntry>)>) -> (String, Option<CoverSource>) {
    if let Some(h) = &job.upload {
        return (format!("upload:{h}"), Some(CoverSource::Upload(h.clone())));
    }
    for d in &job.dirs {
        if let Some((root, files)) = images.get(d)
            && let Some(f) = files
                .iter()
                .filter_map(|f| Some((walk::cover_rank(f.rel.rsplit('/').next()?)?, f)))
                .min_by_key(|x| x.0)
                .map(|x| x.1)
        {
            return (
                format!("file:{d}:{}:{}:{}", f.rel, f.size, f.mtime_ns),
                Some(CoverSource::File(root.join(&f.rel))),
            );
        }
    }
    let embedded = job.tracks.iter().find(|t| t.4).or_else(|| job.tracks.iter().find(|t| t.5));
    match embedded {
        Some((id, abs, size, mtime, ..)) => {
            (format!("embedded:{id}:{size}:{mtime}"), Some(CoverSource::Embedded(abs.clone())))
        }
        None => ("none".into(), None),
    }
}

async fn covers(pool: &PgPool, jobs: Vec<CoverJob>, roots: &[Root], settings: &Settings) -> Result<()> {
    let mut images: HashMap<String, (PathBuf, Vec<FileEntry>)> = HashMap::new();
    for r in roots {
        for (dir, files) in &r.walked.images {
            let key = if dir.is_empty() { r.id.to_string() } else { format!("{}/{dir}", r.id) };
            images.insert(key, (r.path.clone(), files.clone()));
        }
    }
    let todo: Vec<(i64, String, Option<CoverSource>)> = jobs
        .iter()
        .filter_map(|j| {
            let (sig, src) = pick(j, &images);
            // Redo when the source changed, or when the cache lost the
            // thumbnails (the cache may be deleted at any time).
            let thumbs_gone = j
                .current_hash
                .as_deref()
                .is_some_and(|h| art::SIZES.iter().any(|&s| !art::thumb_path(&settings.cache_dir, h, s).exists()));
            (j.current_source.as_deref() != Some(sig.as_str()) || thumbs_gone).then_some((j.album_id, sig, src))
        })
        .collect();
    if todo.is_empty() {
        return Ok(());
    }
    let wanted: Vec<String> = todo
        .iter()
        .filter_map(|(_, _, s)| match s {
            Some(CoverSource::Upload(h)) => Some(h.clone()),
            _ => None,
        })
        .collect();
    let uploads: HashMap<String, Vec<u8>> = if wanted.is_empty() {
        HashMap::new()
    } else {
        sqlx::query_as::<_, (String, Vec<u8>)>("SELECT hash, bytes FROM uploaded_covers WHERE hash = ANY($1)")
            .bind(&wanted)
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect()
    };
    let cache = settings.cache_dir.clone();
    let workers = settings.workers;
    let made = tokio::task::spawn_blocking(move || {
        let out = parallel_map(&todo, workers, |(_, _, src)| -> Option<Result<art::Cover>> {
            let bytes = match src.as_ref()? {
                CoverSource::Upload(h) => uploads.get(h).cloned().context("the uploaded cover is gone"),
                CoverSource::File(p) => read_capped(p),
                CoverSource::Embedded(p) => probe::embedded_picture(p)
                    .map_err(anyhow::Error::from)
                    .and_then(|b| b.context("the embedded picture is gone")),
            };
            Some(bytes.and_then(|b| art::make(&cache, &b)))
        });
        todo.into_iter().zip(out).map(|((id, sig, _), r)| (id, sig, r)).collect::<Vec<_>>()
    })
    .await?;
    for (album_id, sig, result) in made {
        let cover_id: Option<i64> = match result {
            None => None,
            Some(Ok(c)) => Some(
                sqlx::query_scalar(
                    "INSERT INTO covers (hash, width, height, accent) VALUES ($1, $2, $3, $4) \
                     ON CONFLICT (hash) DO UPDATE SET hash = EXCLUDED.hash RETURNING id",
                )
                .bind(&c.hash)
                .bind(c.width as i32)
                .bind(c.height as i32)
                .bind(&c.accent)
                .fetch_one(pool)
                .await?,
            ),
            Some(Err(e)) => {
                tracing::warn!(album = album_id, error = %format!("{e:#}"), "cover could not be used");
                None
            }
        };
        sqlx::query("UPDATE albums SET cover_id = $2, cover_source = $3 WHERE id = $1")
            .bind(album_id)
            .bind(cover_id)
            .bind(&sig)
            .execute(pool)
            .await?;
    }
    Ok(())
}

fn read_capped(p: &Path) -> Result<Vec<u8>> {
    let len = std::fs::metadata(p)?.len();
    anyhow::ensure!(len as usize <= art::MAX_SOURCE_BYTES, "cover image too large");
    Ok(std::fs::read(p)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_map_keeps_order() {
        let v: Vec<u32> = (0..1000).collect();
        assert_eq!(parallel_map(&v, 7, |x| x * 2), v.iter().map(|x| x * 2).collect::<Vec<_>>());
        assert!(parallel_map(&Vec::<u32>::new(), 3, |x| *x).is_empty());
    }

    #[test]
    fn sql_lines_up_with_the_fields() {
        assert_eq!(INSERT_SQL.matches('$').count(), 1 + FIXED + FIELDS.len());
        assert_eq!(UPDATE_SQL.matches('$').count(), 1 + FIXED + FIELDS.len());
    }
}
