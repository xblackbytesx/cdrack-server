//! Background jobs (phase 2 step 6): computing ReplayGain, one album per
//! job. Albums are queued after every scan (those with a track not yet
//! measured, measured from other audio, with another algorithm, or whose
//! album changed) and on demand. At most `CDRACK_JOB_WORKERS` albums are
//! measured at a time, each on its own thread at the lowest CPU priority,
//! so playback and scans come first. A restart puts running jobs back in
//! the queue.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use sqlx::PgPool;
use tokio::sync::Notify;

use crate::loudness::{self, ALGORITHM, Measured};

/// Queue every album of the library that needs measuring. Returns how many
/// were queued.
pub async fn enqueue_replay_gain(pool: &PgPool, library: i64) -> sqlx::Result<u64> {
    Ok(sqlx::query(
        "INSERT INTO jobs (kind, library_id, album_id) \
         SELECT 'replaygain', a.library_id, a.id FROM albums a WHERE a.library_id = $1 AND EXISTS ( \
           SELECT 1 FROM tracks t LEFT JOIN replay_gain r ON r.track_id = t.id \
           WHERE t.album_id = a.id AND t.missing_since IS NULL AND ( \
             r.track_id IS NULL OR r.identity <> t.identity OR r.algorithm <> $2 \
             OR r.album_id IS DISTINCT FROM a.id \
             OR r.album_tracks <> (SELECT array_agg(x.id ORDER BY x.id) FROM tracks x \
                                   WHERE x.album_id = a.id AND x.missing_since IS NULL))) \
         ORDER BY a.id \
         ON CONFLICT (kind, album_id) WHERE state IN ('queued', 'running') DO NOTHING",
    )
    .bind(library)
    .bind(ALGORITHM)
    .execute(pool)
    .await?
    .rows_affected())
}

/// Forget the library's computed values and queue every album again.
pub async fn remeasure(pool: &PgPool, library: i64) -> sqlx::Result<u64> {
    sqlx::query("DELETE FROM replay_gain r USING tracks t WHERE t.id = r.track_id AND t.library_id = $1")
        .bind(library)
        .execute(pool)
        .await?;
    enqueue_replay_gain(pool, library).await
}

/// At start: jobs a shutdown cut short go back in the queue.
pub async fn requeue_interrupted(pool: &PgPool) -> sqlx::Result<u64> {
    Ok(sqlx::query("UPDATE jobs SET state = 'queued', started_at = NULL WHERE state = 'running'")
        .execute(pool)
        .await?
        .rows_affected())
}

/// How far a library's measuring is.
#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct Progress {
    pub tracks: i64,
    pub measured: i64,
    pub failed: i64,
    pub queued: i64,
    pub running: i64,
}

pub async fn progress(pool: &PgPool, library: i64) -> sqlx::Result<Progress> {
    sqlx::query_as(
        "SELECT \
           (SELECT count(*) FROM tracks WHERE library_id = $1 AND missing_since IS NULL) AS tracks, \
           (SELECT count(*) FROM replay_gain r JOIN tracks t ON t.id = r.track_id \
              WHERE t.library_id = $1 AND t.missing_since IS NULL AND r.error IS NULL AND r.identity = t.identity) AS measured, \
           (SELECT count(*) FROM replay_gain r JOIN tracks t ON t.id = r.track_id \
              WHERE t.library_id = $1 AND t.missing_since IS NULL AND r.error IS NOT NULL) AS failed, \
           (SELECT count(*) FROM jobs WHERE library_id = $1 AND state = 'queued') AS queued, \
           (SELECT count(*) FROM jobs WHERE library_id = $1 AND state = 'running') AS running",
    )
    .bind(library)
    .fetch_one(pool)
    .await
}

/// Which ReplayGain the player uses where a file has its own.
pub async fn set_source(pool: &PgPool, user: i64, library: i64, computed: bool) -> sqlx::Result<bool> {
    Ok(sqlx::query("UPDATE libraries SET replay_gain_source = $3 WHERE id = $1 AND owner_id = $2")
        .bind(library)
        .bind(user)
        .bind(if computed { "computed" } else { "files" })
        .execute(pool)
        .await?
        .rows_affected()
        == 1)
}

/// Run on a fresh thread at the lowest CPU priority, so a NAS that also
/// serves music hands measuring only what is left over.
async fn low_priority<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("cdrack-measure".into())
        .spawn(move || {
            // On Linux this sets the calling thread's nice value.
            // SAFETY: setpriority has no memory-safety preconditions.
            unsafe {
                libc::setpriority(libc::PRIO_PROCESS, 0, 19);
            }
            let _ = tx.send(f());
        })
        .context("starting a measuring thread")?;
    rx.await.context("the measuring thread ended early")
}

/// A track of the album being measured.
#[derive(sqlx::FromRow)]
struct AlbumTrack {
    id: i64,
    identity: String,
    root: String,
    path: String,
    sample_rate: Option<i32>,
    channels: Option<i16>,
}

fn inside(root: &str, rel: &str) -> Result<PathBuf> {
    let root = Path::new(root).canonicalize()?;
    let real = root.join(rel).canonicalize()?;
    anyhow::ensure!(real.starts_with(&root), "the file is outside its library folder");
    Ok(real)
}

/// Measure one album: every present track, then the album over all of
/// them. A track that cannot be measured gets its error stored (so it is
/// not queued again until its audio changes); the album gain then covers
/// the others.
pub async fn measure_album(pool: &PgPool, ffmpeg: Option<&str>, album: i64) -> Result<usize> {
    let tracks: Vec<AlbumTrack> = sqlx::query_as(
        "SELECT t.id, t.identity, r.path AS root, t.path, t.sample_rate, t.channels \
         FROM tracks t JOIN library_roots r ON r.id = t.root_id \
         WHERE t.album_id = $1 AND t.missing_since IS NULL ORDER BY t.id",
    )
    .bind(album)
    .fetch_all(pool)
    .await?;
    if tracks.is_empty() {
        return Ok(0);
    }
    let files: Vec<(i64, Result<PathBuf>, u32, u32)> = tracks
        .iter()
        .map(|t| {
            let (rate, ch) =
                (t.sample_rate.unwrap_or(0).max(0) as u32, u32::from(t.channels.unwrap_or(0).max(0) as u16));
            (t.id, inside(&t.root, &t.path), rate, ch)
        })
        .collect();
    let ffmpeg = ffmpeg.map(str::to_string);
    let results: Vec<(i64, Result<Measured, String>)> = low_priority(move || {
        files
            .into_iter()
            .map(|(id, p, rate, ch)| {
                let measured = p.and_then(|p| {
                    // symphonia first; ffmpeg for what it cannot read.
                    loudness::measure(&p).or_else(|e| match &ffmpeg {
                        Some(f) => {
                            loudness::measure_ffmpeg(f, &p, rate, ch).map_err(|e2| e.context(format!("ffmpeg: {e2:#}")))
                        }
                        None => Err(e),
                    })
                });
                (id, measured.map_err(|e| format!("{e:#}")))
            })
            .collect()
    })
    .await?;
    let ok: Vec<&Measured> = results.iter().filter_map(|(_, r)| r.as_ref().ok()).collect();
    let (album_gain, album_peak) = if ok.is_empty() {
        (None, None)
    } else {
        let (l, p) = loudness::album(&ok)?;
        (loudness::gain(l), Some(p))
    };
    let ids: Vec<i64> = tracks.iter().map(|t| t.id).collect();
    let mut tx = pool.begin().await?;
    for ((id, result), t) in results.iter().zip(&tracks) {
        let (gain, peak, error) = match result {
            Ok(m) => (loudness::gain(m.loudness), Some(m.peak), None),
            Err(e) => (None, None, Some(e.clone())),
        };
        sqlx::query(
            "INSERT INTO replay_gain (track_id, identity, track_gain, track_peak, album_id, album_gain, album_peak, \
               album_tracks, algorithm, error) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
             ON CONFLICT (track_id) DO UPDATE SET identity = EXCLUDED.identity, track_gain = EXCLUDED.track_gain, \
               track_peak = EXCLUDED.track_peak, album_id = EXCLUDED.album_id, album_gain = EXCLUDED.album_gain, \
               album_peak = EXCLUDED.album_peak, album_tracks = EXCLUDED.album_tracks, \
               algorithm = EXCLUDED.algorithm, error = EXCLUDED.error, measured_at = now()",
        )
        .bind(id)
        .bind(&t.identity)
        .bind(gain.map(|g| g as f32))
        .bind(peak.map(|p| p as f32))
        .bind(album)
        .bind(album_gain.map(|g| g as f32))
        .bind(album_peak.map(|p| p as f32))
        .bind(&ids)
        .bind(ALGORITHM)
        .bind(error)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(ok.len())
}

/// Take the next queued job, if any.
async fn claim(pool: &PgPool) -> sqlx::Result<Option<(i64, i64)>> {
    sqlx::query_as(
        "UPDATE jobs SET state = 'running', started_at = now() WHERE id = ( \
           SELECT id FROM jobs WHERE state = 'queued' ORDER BY id FOR UPDATE SKIP LOCKED LIMIT 1) \
         RETURNING id, album_id",
    )
    .fetch_optional(pool)
    .await
}

/// Run queued jobs until none is left. Returns how many ran.
pub async fn drain(pool: &PgPool, ffmpeg: Option<&str>) -> Result<usize> {
    let mut n = 0;
    while let Some((job, album)) = claim(pool).await? {
        let result = measure_album(pool, ffmpeg, album).await;
        let (state, error) = match &result {
            Ok(_) => ("done", None),
            Err(e) => ("failed", Some(format!("{e:#}"))),
        };
        if let Some(e) = &error {
            tracing::warn!(album, error = %e, "measuring ReplayGain failed");
        }
        sqlx::query("UPDATE jobs SET state = $2, error = $3, finished_at = now() WHERE id = $1")
            .bind(job)
            .bind(state)
            .bind(error)
            .execute(pool)
            .await?;
        n += 1;
    }
    Ok(n)
}

/// Wakes the runners when work is queued (they also look every minute).
#[derive(Default)]
pub struct Runner {
    pub wake: Notify,
}

/// Start `workers` runners (0: none, measuring is off); `ffmpeg` decodes
/// what symphonia cannot.
pub fn spawn(pool: PgPool, workers: usize, ffmpeg: Option<String>) -> Arc<Runner> {
    let runner = Arc::new(Runner::default());
    for _ in 0..workers {
        let (pool, runner, ffmpeg) = (pool.clone(), runner.clone(), ffmpeg.clone());
        tokio::spawn(async move {
            loop {
                if let Err(e) = drain(&pool, ffmpeg.as_deref()).await {
                    tracing::warn!(error = %format!("{e:#}"), "job runner");
                }
                tokio::select! {
                    _ = runner.wake.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                }
            }
        });
    }
    runner
}
