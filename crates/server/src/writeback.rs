//! Write to files (decision 8, phase 2 step 5): the owner's applied edits
//! go into the files they belong to, in batches, journaled and undoable.
//! Only with `CDRACK_ALLOW_FILE_WRITES` and a library folder that takes a
//! write; FLAC and MP3 only. `write` does the bytes; this module decides
//! what to write, keeps the journal and the catalog in step.
//!
//! Per file, in order: read and check it is the file the catalog knows;
//! edit and check in memory; journal the original tag region (committed
//! before the file is touched); replace the file atomically and read it
//! back; then, in the part's transaction, the track row takes the new file
//! and the overlay fields the file now carries are cleared. A refused file
//! is skipped with its reason; a failed check stops the batch. Batches run
//! in the background and commit every few songs (decision 99).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use cdrack_core::identity::Container;
use cdrack_core::leftovers;
use cdrack_core::model::Track;
use cdrack_core::overlay::{Field, Overlay, Value};
use cdrack_core::tags::{TagBag, TagFormat};
use cdrack_core::tagwrite;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use crate::scan::{self, Settings};
use crate::write::{self, WriteError};

#[derive(Debug, thiserror::Error)]
pub enum WritebackError {
    #[error("No such library, batch or changeset in a library you own.")]
    NotFound,
    #[error(
        "Writing to files is off. The operator turns it on with CDRACK_ALLOW_FILE_WRITES=true and a read-write mount of the library."
    )]
    Off,
    #[error("A library folder does not take a write: {0}")]
    NotWritable(String),
    #[error("A scan or another edit is running in this library. Try again in a moment.")]
    Busy,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

type Result<T> = std::result::Result<T, WritebackError>;

/// What to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Everything pending in the library.
    All,
    Changeset(i64),
    Album(i64),
}

impl Scope {
    pub fn parse(s: &str) -> Scope {
        let num = |p: &str| s.strip_prefix(p).and_then(|n| n.parse().ok());
        if let Some(n) = num("changeset:") {
            Scope::Changeset(n)
        } else if let Some(n) = num("album:") {
            Scope::Album(n)
        } else {
            Scope::All
        }
    }

    pub fn key(&self) -> String {
        match self {
            Scope::All => "all".into(),
            Scope::Changeset(n) => format!("changeset:{n}"),
            Scope::Album(n) => format!("album:{n}"),
        }
    }
}

/// A file with edits to write.
#[derive(Debug, Clone)]
pub struct Pending {
    pub track_id: i64,
    pub root_id: i64,
    pub root: PathBuf,
    pub path: String,
    pub container: String,
    pub size: i64,
    pub mtime_ns: i64,
    pub title: String,
    pub writes: Vec<(Field, Option<Value>)>,
    /// Why it will not be written, when that is known without reading it.
    pub refusal: Option<String>,
}

impl Pending {
    pub fn labels(&self) -> String {
        self.writes.iter().map(|(f, _)| cdrack_core::editor::label(*f)).collect::<Vec<_>>().join(", ")
    }
}

#[derive(sqlx::FromRow)]
struct PendingRow {
    id: i64,
    root_id: i64,
    root: String,
    path: String,
    container: String,
    size: i64,
    mtime_ns: i64,
    title: Option<String>,
    tags: Json<Vec<TagBag>>,
}

async fn owned(conn: &mut PgConnection, user: i64, library: i64) -> Result<()> {
    let ok: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM libraries WHERE id = $1 AND owner_id = $2)")
        .bind(library)
        .bind(user)
        .fetch_one(&mut *conn)
        .await?;
    if ok { Ok(()) } else { Err(WritebackError::NotFound) }
}

const SHOW: i64 = 5000;

/// `limit`: the preview shows at most `SHOW`; a run takes them all.
async fn pending_in(conn: &mut PgConnection, library: i64, scope: Scope, limit: Option<i64>) -> Result<Vec<Pending>> {
    let limit = limit.map_or_else(|| "ALL".to_string(), |n| n.to_string());
    let (filter, arg) = match scope {
        Scope::All => ("TRUE", 0),
        Scope::Changeset(n) => ("t.id IN (SELECT track_id FROM changes WHERE changeset_id = $2)", n),
        Scope::Album(n) => ("t.album_id = $2", n),
    };
    let rows: Vec<PendingRow> = sqlx::query_as(&format!(
        "SELECT t.id, t.root_id, r.path AS root, t.path, t.container, t.size, t.mtime_ns, t.title, t.tags \
         FROM tracks t JOIN library_roots r ON r.id = t.root_id \
         WHERE t.library_id = $1 AND t.missing_since IS NULL AND ($2 = $2) AND {filter} \
           AND EXISTS (SELECT 1 FROM overlays o WHERE o.track_id = t.id) \
         ORDER BY t.root_id, t.path LIMIT {limit}"
    ))
    .bind(library)
    .bind(arg)
    .fetch_all(&mut *conn)
    .await?;
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let ov: Vec<(i64, String, Option<serde_json::Value>)> =
        sqlx::query_as("SELECT track_id, field, value FROM overlays WHERE track_id = ANY($1) ORDER BY track_id, field")
            .bind(&ids)
            .fetch_all(&mut *conn)
            .await?;
    let mut by: HashMap<i64, Vec<(String, Option<serde_json::Value>)>> = HashMap::new();
    for (id, f, v) in ov {
        by.entry(id).or_default().push((f, v));
    }
    Ok(rows
        .into_iter()
        .map(|r| {
            let rows = by.remove(&r.id).unwrap_or_default();
            let (overlay, _) = Overlay::from_rows(rows.iter().map(|(f, v)| (f.as_str(), v.as_ref())));
            let writes: Vec<(Field, Option<Value>)> = overlay.iter().map(|(f, v)| (f, v.clone())).collect();
            let container = r.container.clone();
            let refusal = match container.as_str() {
                "flac" | "mpeg" => {
                    let c = if container == "flac" { Container::Flac } else { Container::Mpeg };
                    let target = write::target(c, &r.tags.0).ok();
                    target.and_then(|t| {
                        let (_, refused) = tagwrite::plan(t, &Track::from_tags(&r.tags.0), &writes);
                        (!refused.is_empty()).then(|| {
                            refused
                                .iter()
                                .map(|x| format!("{}: {}", cdrack_core::editor::label(x.field), x.reason))
                                .collect::<Vec<_>>()
                                .join("; ")
                        })
                    })
                }
                _ => Some("only FLAC and MP3 files are written".into()),
            };
            Pending {
                track_id: r.id,
                root_id: r.root_id,
                root: PathBuf::from(r.root),
                title: r.title.unwrap_or_else(|| "Untitled".into()),
                path: r.path,
                container,
                size: r.size,
                mtime_ns: r.mtime_ns,
                writes,
                refusal,
            }
        })
        .collect())
}

/// What a write of this scope would do, without touching a file.
pub async fn pending(pool: &PgPool, user: i64, library: i64, scope: Scope) -> Result<Vec<Pending>> {
    let mut conn = pool.acquire().await?;
    owned(&mut conn, user, library).await?;
    pending_in(&mut conn, library, scope, Some(SHOW)).await
}

/// Whether writes can run: the switch, and each library folder taking a
/// write (a hidden file created and removed; checked every time).
#[derive(Debug, Clone)]
pub struct Readiness {
    pub allowed: bool,
    pub unwritable: Vec<String>,
}

impl Readiness {
    pub fn ready(&self) -> bool {
        self.allowed && self.unwritable.is_empty()
    }
}

pub async fn readiness(pool: &PgPool, allowed: bool, library: i64) -> Result<Readiness> {
    if !allowed {
        return Ok(Readiness { allowed, unwritable: Vec::new() });
    }
    let roots: Vec<String> = sqlx::query_scalar("SELECT path FROM library_roots WHERE library_id = $1 ORDER BY id")
        .bind(library)
        .fetch_all(pool)
        .await?;
    let unwritable = tokio::task::spawn_blocking(move || {
        roots
            .into_iter()
            .filter_map(|r| {
                let probe = Path::new(&r).join(format!(".cdrack-write-check-{}", uuid::Uuid::new_v4().simple()));
                match std::fs::File::options().write(true).create_new(true).open(&probe) {
                    Ok(_) => {
                        let _ = std::fs::remove_file(&probe);
                        None
                    }
                    Err(e) => Some(format!("{r}: {e}")),
                }
            })
            .collect()
    })
    .await
    .map_err(anyhow::Error::from)?;
    Ok(Readiness { allowed, unwritable })
}

/// What a batch did.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Outcome {
    pub batch: i64,
    pub written: usize,
    /// File (title and path) and why it was skipped.
    pub skipped: Vec<(String, String)>,
    /// The file and the failure that stopped the batch.
    pub stopped: Option<(String, String)>,
    /// Folders whose cover file was written (or, undoing, put back):
    /// decision 85.
    pub covers: usize,
    /// `.lrc` files written (or, undoing, put back): decision 87.
    pub lyric_files: usize,
    /// The owner pressed Stop before the end (decision 99).
    #[serde(default)]
    pub halted: bool,
}

/// The file on disk, refusing a path that leaves its library folder.
pub(crate) fn inside(root: &Path, rel: &str) -> std::result::Result<PathBuf, String> {
    let abs = root.join(rel);
    let real = abs.canonicalize().map_err(|e| e.to_string())?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    if real.starts_with(&root) { Ok(real) } else { Err("the file is outside its library folder".into()) }
}

/// One file of a batch and what to do to it.
struct Job {
    track_id: i64,
    root_id: i64,
    root: PathBuf,
    path: String,
    container: String,
    size: i64,
    mtime_ns: i64,
    title: String,
    refusal: Option<String>,
    action: Action,
}

enum Action {
    /// The overlay's fields (`None`: cleared).
    Tags(Vec<(Field, Option<Value>)>),
    /// Copy these into the own tag, then remove the leftovers.
    Cleanup { copies: Vec<(Field, Value)>, remove_ape: bool },
}

impl From<Pending> for Job {
    fn from(p: Pending) -> Job {
        Job {
            track_id: p.track_id,
            root_id: p.root_id,
            root: p.root,
            path: p.path,
            container: p.container,
            size: p.size,
            mtime_ns: p.mtime_ns,
            title: p.title,
            refusal: p.refusal,
            action: Action::Tags(p.writes),
        }
    }
}

// ---------------------------------------------------------------------------
// Runs (decision 99): a write, a cleanup, lyrics files or an undo runs in
// the background, holding the library, and commits every `PART` songs. A
// request only starts it; the page polls its progress. A run cut short (a
// stop, a crash, a restart) keeps every part before it.

/// Songs per committed part.
const PART: usize = 25;

/// What a run does.
pub enum Work {
    /// The pending edits of a scope into their files.
    Tags(Scope),
    /// The leftover tag cleanup.
    Cleanup { take: Vec<Field>, remove_mp3gain: bool },
    /// Lyrics only in CDRack as `.lrc` files (decision 87).
    Lyrics,
    /// Put a batch's files back.
    Undo(i64),
}

impl Work {
    fn key(&self) -> String {
        match self {
            Work::Tags(s) => s.key(),
            Work::Cleanup { .. } => "cleanup".into(),
            Work::Lyrics => "lyrics".into(),
            Work::Undo(_) => "undo".into(),
        }
    }
}

enum Todo {
    Files(Vec<Job>),
    Lyrics,
    Undo(Vec<JournalRow>),
}

/// A run ready to go: the library held, its rows made, its songs listed.
pub struct Run {
    held: scan::Held,
    id: i64,
    batch: i64,
    library: i64,
    todo: Todo,
}

/// Check everything a run needs, take the library and list the songs.
/// Errors come back to the request: nothing has started yet.
pub async fn begin(
    pool: &PgPool,
    settings: &Settings,
    allowed: bool,
    user: i64,
    library: i64,
    work: Work,
) -> Result<Run> {
    let mut conn = pool.acquire().await?;
    owned(&mut conn, user, library).await?;
    if let Work::Undo(batch) = work {
        let ok: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM write_batches WHERE id = $1 AND library_id = $2)")
                .bind(batch)
                .bind(library)
                .fetch_one(&mut *conn)
                .await?;
        if !ok {
            return Err(WritebackError::NotFound);
        }
    }
    if let Work::Tags(Scope::Changeset(n)) = work {
        let ok: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM changesets WHERE id = $1 AND library_id = $2)")
            .bind(n)
            .bind(library)
            .fetch_one(&mut *conn)
            .await?;
        if !ok {
            return Err(WritebackError::NotFound);
        }
    }
    drop(conn);
    if !allowed {
        return Err(WritebackError::Off);
    }
    let r = readiness(pool, allowed, library).await?;
    if !r.unwritable.is_empty() {
        return Err(WritebackError::NotWritable(r.unwritable.join("; ")));
    }
    let Some(held) = scan::hold_library(pool, library, settings).await? else {
        return Err(WritebackError::Busy);
    };
    match made(pool, &held, user, library, work).await {
        Ok((id, batch, todo)) => Ok(Run { held, id, batch, library, todo }),
        Err(e) => {
            held.release().await;
            Err(e)
        }
    }
}

/// The run's rows and its songs, with the library held.
async fn made(pool: &PgPool, _held: &scan::Held, user: i64, library: i64, work: Work) -> Result<(i64, i64, Todo)> {
    let mut conn = pool.acquire().await?;
    let todo = match &work {
        Work::Tags(scope) => {
            Todo::Files(pending_in(&mut conn, library, *scope, None).await?.into_iter().map(Job::from).collect())
        }
        Work::Cleanup { take, remove_mp3gain } => Todo::Files(
            cleanup_in(&mut conn, library, take, *remove_mp3gain, None).await?.into_iter().map(Job::from).collect(),
        ),
        Work::Lyrics => Todo::Lyrics,
        Work::Undo(batch) => Todo::Undo(
            sqlx::query_as(
                "SELECT j.id, j.track_id, j.root_id, r.path AS root, j.path, j.container, j.head_before, j.tags_before, \
                   j.head_after_sha256, j.overlay_cleared, j.tail_before, j.tail_after_len \
                 FROM write_journal j JOIN library_roots r ON r.id = j.root_id \
                 WHERE j.batch_id = $1 AND j.state = 'written' ORDER BY j.id DESC",
            )
            .bind(batch)
            .fetch_all(&mut *conn)
            .await?,
        ),
    };
    let batch = match work {
        Work::Undo(b) => b,
        _ => {
            sqlx::query_scalar(
                "INSERT INTO write_batches (library_id, author_id, scope) VALUES ($1, $2, $3) RETURNING id",
            )
            .bind(library)
            .bind(user)
            .bind(work.key())
            .fetch_one(&mut *conn)
            .await?
        }
    };
    let total = match &todo {
        Todo::Files(j) => Some(j.len() as i32),
        Todo::Undo(j) => Some(j.len() as i32),
        Todo::Lyrics => None,
    };
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO write_runs (library_id, batch_id, undo, total) VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(library)
    .bind(batch)
    .bind(matches!(work, Work::Undo(_)))
    .bind(total)
    .fetch_one(&mut *conn)
    .await?;
    Ok((id, batch, todo))
}

/// Start a run in the background; its id, for the page to follow.
pub async fn start(
    pool: &PgPool,
    settings: &Settings,
    allowed: bool,
    user: i64,
    library: i64,
    work: Work,
) -> Result<i64> {
    let run = begin(pool, settings, allowed, user, library, work).await?;
    let id = run.id;
    let pool = pool.clone();
    // A panic in the run still ends it: its lock's connection closes with
    // it, and the row says so.
    let handle = tokio::spawn(run.execute());
    tokio::spawn(async move {
        if let Err(e) = handle.await {
            tracing::error!(run = id, "write run failed: {e}");
            let out = Outcome {
                stopped: Some(("The run".into(), "it failed; see the server log. What it wrote stays.".into())),
                ..Outcome::default()
            };
            let _ = finish(&pool, id, &out).await;
        }
    });
    Ok(id)
}

async fn finish(pool: &PgPool, run: i64, out: &Outcome) -> sqlx::Result<()> {
    sqlx::query("UPDATE write_runs SET finished_at = now(), outcome = $2 WHERE id = $1 AND finished_at IS NULL")
        .bind(run)
        .bind(Json(out))
        .execute(pool)
        .await
        .map(|_| ())
}

/// What happened to one song.
enum Step {
    Written,
    Skipped,
    /// A failed check: the run stops here.
    Stop,
}

impl Run {
    pub fn id(&self) -> i64 {
        self.id
    }

    /// Run to the end (or a stop) and record the outcome. A database
    /// error ends the run like a failed check, named in the outcome.
    pub async fn execute(self) -> Outcome {
        let pool = self.held.pool().clone();
        let mut out = Outcome { batch: self.batch, ..Outcome::default() };
        let r = match self.todo {
            Todo::Files(jobs) => files(&self.held, self.id, self.batch, jobs, &mut out).await,
            Todo::Undo(rows) => undo_rows(&self.held, self.id, self.batch, rows, &mut out).await,
            Todo::Lyrics => crate::lyric_files::write_all(&pool, self.batch, self.library).await.map(|(n, skipped)| {
                out.lyric_files = n;
                out.skipped.extend(skipped);
            }),
        };
        if let Err(e) = r {
            tracing::error!(run = self.id, "write run: {e:#}");
            out.stopped = Some(("The run".into(), format!("{e:#}. What it wrote before stays.")));
        }
        self.held.release().await;
        if let Err(e) = finish(&pool, self.id, &out).await {
            tracing::error!(run = self.id, "recording a write run's outcome: {e}");
        }
        out
    }
}

/// After a part: the progress, and whether the owner pressed Stop.
async fn progress(pool: &PgPool, run: i64, done: usize) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar("UPDATE write_runs SET done = $2 WHERE id = $1 RETURNING stop_requested")
        .bind(run)
        .bind(done as i32)
        .fetch_one(pool)
        .await?)
}

async fn files(held: &scan::Held, run: i64, batch: i64, jobs: Vec<Job>, out: &mut Outcome) -> anyhow::Result<()> {
    let pool = held.pool().clone();
    // The folders of songs given an uploaded cover get it as a file too.
    let mut folders = crate::cover_files::Folders::default();
    let mut jobs = jobs.into_iter().peekable();
    let mut done = 0;
    while jobs.peek().is_some() {
        let mut tx = held.begin().await?;
        let mut refresh = Vec::new();
        let mut stop = false;
        for p in jobs.by_ref().take(PART) {
            done += 1;
            let track = p.track_id;
            match one_file(&pool, &mut tx, batch, p, out, &mut folders).await? {
                Step::Written => refresh.push(track),
                Step::Skipped => {}
                Step::Stop => {
                    stop = true;
                    break;
                }
            }
        }
        held.commit(tx, &refresh).await?;
        if progress(&pool, run, done).await? && jobs.peek().is_some() {
            out.halted = true;
            break;
        }
        if stop {
            break;
        }
    }
    if out.stopped.is_none() && !folders.is_empty() {
        let (n, skipped) = crate::cover_files::write_all(&pool, batch, folders).await?;
        out.covers = n;
        out.skipped.extend(skipped);
    }
    Ok(())
}

/// The size and mtime to expect on disk: the catalog's, or those of this
/// server's own last write when the catalog missed it (decision 99: a
/// write cut off in its request kept the file but rolled the catalog back).
async fn expected(pool: &PgPool, p: &Job, abs: &Path) -> anyhow::Result<(u64, i64)> {
    let at = abs.to_path_buf();
    let disk =
        tokio::task::spawn_blocking(move || std::fs::metadata(&at).ok().map(|m| (m.len(), crate::walk::mtime_ns(&m))))
            .await?;
    let catalog = (p.size as u64, p.mtime_ns);
    let Some(disk) = disk.filter(|d| *d != catalog) else { return Ok(catalog) };
    let ours: Option<(Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT size_after, mtime_after FROM write_journal \
         WHERE track_id = $1 AND root_id = $2 AND path = $3 AND state = 'written' ORDER BY id DESC LIMIT 1",
    )
    .bind(p.track_id)
    .bind(p.root_id)
    .bind(&p.path)
    .fetch_optional(pool)
    .await?;
    Ok(match ours {
        Some((Some(size), Some(mtime))) if (size as u64, mtime) == disk => disk,
        _ => catalog,
    })
}

async fn one_file(
    pool: &PgPool,
    tx: &mut Transaction<'static, Postgres>,
    batch: i64,
    p: Job,
    out: &mut Outcome,
    folders: &mut crate::cover_files::Folders,
) -> anyhow::Result<Step> {
    let who = format!("{} ({})", p.title, p.path);
    if let Some(r) = &p.refusal {
        out.skipped.push((who, r.clone()));
        return Ok(Step::Skipped);
    }
    let abs = match inside(&p.root, &p.path) {
        Ok(a) => a,
        Err(e) => {
            out.skipped.push((who, e));
            return Ok(Step::Skipped);
        }
    };
    let cover_hash = match &p.action {
        Action::Tags(w) => w.iter().find_map(|(f, v)| match (f, v) {
            (Field::Cover, Some(Value::Text(h))) => Some(h.clone()),
            _ => None,
        }),
        Action::Cleanup { .. } => None,
    };
    let cover: Option<Vec<u8>> = match &cover_hash {
        Some(h) => {
            sqlx::query_scalar("SELECT bytes FROM uploaded_covers WHERE hash = $1").bind(h).fetch_optional(pool).await?
        }
        None => None,
    };
    let (fields, kind): (Vec<String>, &str) = match &p.action {
        Action::Tags(w) => (w.iter().map(|(f, _)| f.name().to_string()).collect(), "tags"),
        Action::Cleanup { copies, .. } => (copies.iter().map(|(f, _)| f.name().to_string()).collect(), "cleanup"),
    };

    // Read and edit in memory; nothing on disk changes here.
    let (size, mtime) = expected(pool, &p, &abs).await?;
    let read_at = abs.clone();
    let action = p.action;
    let prepared = tokio::task::spawn_blocking(move || {
        let original = write::read_checked(&read_at, size, mtime)?;
        let prepared = match &action {
            Action::Tags(w) => write::prepare(&original, w, cover.as_deref())?,
            Action::Cleanup { copies, remove_ape } => write::prepare_cleanup(&original, copies, *remove_ape)?,
        };
        Ok::<_, WriteError>((original, prepared))
    })
    .await?;
    // A failed check here is about this file alone and nothing reached the
    // disk: it is skipped with its reason, the run goes on (decision 100).
    let (original, prepared) = match prepared {
        Ok(x) => x,
        Err(e) => {
            out.skipped.push((who, e.to_string()));
            return Ok(Step::Skipped);
        }
    };

    // Journal first, committed on its own, so an undo is always possible.
    let temp = write::temp_path(&abs);
    let journal: i64 = sqlx::query_scalar(
        "INSERT INTO write_journal (batch_id, track_id, root_id, path, container, temp_path, head_before, \
           size_before, mtime_before, tags_before, fields, head_after_sha256, kind, tail_before, tail_after_len) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15) RETURNING id",
    )
    .bind(batch)
    .bind(p.track_id)
    .bind(p.root_id)
    .bind(&p.path)
    .bind(&p.container)
    .bind(temp.to_string_lossy().to_string())
    .bind(&prepared.head_before)
    .bind(size as i64)
    .bind(mtime)
    .bind(Json(&prepared.tags_before))
    .bind(&fields)
    .bind(&prepared.head_after_sha256)
    .bind(kind)
    .bind(&prepared.tail_before)
    .bind(prepared.tail_after_len as i32)
    .fetch_one(pool)
    .await?;

    let (at, new) = (abs.clone(), prepared.new.clone());
    let landed = tokio::task::spawn_blocking(move || write::replace(&at, &temp, &new)).await?;
    let (size_after, mtime_after) = match landed {
        Ok(x) => x,
        Err(e) => {
            // Put the original back if the file is not what it was.
            let at = abs.clone();
            let restored = tokio::task::spawn_blocking(move || match std::fs::read(&at) {
                Ok(b) if b == original => Ok(()),
                _ => write::replace(&at, &write::temp_path(&at), &original).map(|_| ()),
            })
            .await?;
            let note = match restored {
                Ok(()) => format!("{e}; the original file is in place"),
                Err(r) => format!("{e}; putting the original back also failed ({r}): undo from the journal"),
            };
            sqlx::query("UPDATE write_journal SET state = 'failed', error = $2 WHERE id = $1")
                .bind(journal)
                .bind(&note)
                .execute(pool)
                .await?;
            out.stopped = Some((who, note));
            return Ok(Step::Stop);
        }
    };
    sqlx::query(
        "UPDATE write_journal SET state = 'written', size_after = $2, mtime_after = $3, temp_path = NULL WHERE id = $1",
    )
    .bind(journal)
    .bind(size_after as i64)
    .bind(mtime_after)
    .execute(pool)
    .await?;

    // The catalog follows the file; an edit the file now carries goes from
    // the overlay (a cleanup leaves the overlay alone). Both commit with
    // the part.
    let bytes = prepared.new;
    let probe = tokio::task::spawn_blocking(move || crate::probe::probe_bytes(&bytes)).await??;
    scan::rewrite_track_file(tx, p.track_id, p.root_id, abs.clone(), p.path.clone(), size_after, mtime_after, &probe)
        .await?;
    if kind == "tags" {
        let cleared: Vec<serde_json::Value> = sqlx::query_scalar(
            "DELETE FROM overlays WHERE track_id = $1 AND field = ANY($2) \
             RETURNING jsonb_build_object('field', field, 'value', value)",
        )
        .bind(p.track_id)
        .bind(&fields)
        .fetch_all(&mut **tx)
        .await?;
        sqlx::query("UPDATE write_journal SET overlay_cleared = $2 WHERE id = $1")
            .bind(journal)
            .bind(Json(&cleared))
            .execute(pool)
            .await?;
    }
    out.written += 1;
    if let Some(h) = &cover_hash {
        folders.add(p.root_id, &p.root, &abs, h);
    }
    Ok(Step::Written)
}

// ---------------------------------------------------------------------------
// The leftover cleanup's preview.

/// A file with leftover tags and what cleaning them does.
#[derive(Debug, Clone)]
pub struct CleanupFile {
    pub track_id: i64,
    pub root_id: i64,
    pub root: PathBuf,
    pub path: String,
    pub container: String,
    pub size: i64,
    pub mtime_ns: i64,
    pub title: String,
    /// "ID3v2", "APE", "ID3v1": what goes.
    pub leftovers: Vec<&'static str>,
    pub plan: leftovers::Cleanup,
    /// Its APE tag holds MP3Gain's undo data.
    pub mp3gain: bool,
    /// The APE tag stays (MP3Gain, not ticked).
    pub keeps_ape: bool,
    pub refusal: Option<String>,
}

impl CleanupFile {
    pub fn copies(&self) -> String {
        self.plan
            .copies
            .iter()
            .map(|(f, v)| format!("{}: {}", cdrack_core::editor::label(*f), cdrack_core::editor::show(v)))
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub fn conflicts(&self) -> String {
        self.plan
            .conflicts
            .iter()
            .map(|c| {
                format!(
                    "{}: {} / {}",
                    cdrack_core::editor::label(c.field),
                    cdrack_core::editor::show(&c.own),
                    cdrack_core::editor::show(&c.leftover)
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
}

impl From<CleanupFile> for Job {
    fn from(c: CleanupFile) -> Job {
        Job {
            track_id: c.track_id,
            root_id: c.root_id,
            root: c.root,
            path: c.path,
            container: c.container,
            size: c.size,
            mtime_ns: c.mtime_ns,
            title: c.title,
            refusal: c.refusal,
            action: Action::Cleanup { copies: c.plan.copies, remove_ape: !c.keeps_ape },
        }
    }
}

fn leftover_name(f: TagFormat) -> &'static str {
    match f {
        TagFormat::Id3v2(_) => "ID3v2",
        TagFormat::Ape => "APE",
        TagFormat::Id3v1 => "ID3v1",
        _ => "other",
    }
}

async fn cleanup_in(
    conn: &mut PgConnection,
    library: i64,
    take: &[Field],
    remove_mp3gain: bool,
    limit: Option<i64>,
) -> Result<Vec<CleanupFile>> {
    let limit = limit.map_or_else(|| "ALL".to_string(), |n| n.to_string());
    let rows: Vec<PendingRow> = sqlx::query_as(&format!(
        "SELECT t.id, t.root_id, r.path AS root, t.path, t.container, t.size, t.mtime_ns, t.title, t.tags \
         FROM tracks t JOIN library_roots r ON r.id = t.root_id \
         WHERE t.library_id = $1 AND t.missing_since IS NULL AND t.container IN ('flac', 'mpeg') \
           AND jsonb_array_length(t.tags) > 1 \
         ORDER BY t.root_id, t.path LIMIT {limit}"
    ))
    .bind(library)
    .fetch_all(&mut *conn)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        let container = if r.container == "flac" { Container::Flac } else { Container::Mpeg };
        let bags = &r.tags.0;
        let own = bags.iter().find(|b| leftovers::is_own(container, b.format));
        let mp3gain = bags.iter().any(|b| {
            b.format == TagFormat::Ape && b.entries.iter().any(|e| e.key.eq_ignore_ascii_case("MP3GAIN_UNDO"))
        });
        let keeps_ape = mp3gain && !remove_mp3gain;
        let mut lefts: Vec<&TagBag> = bags
            .iter()
            .filter(|b| !leftovers::is_own(container, b.format))
            .filter(|b| !(keeps_ape && b.format == TagFormat::Ape))
            .collect();
        if lefts.is_empty() {
            continue;
        }
        lefts.sort_by_key(|b| match b.format {
            TagFormat::Id3v2(_) => 0,
            TagFormat::Ape => 1,
            _ => 2,
        });
        let plan = leftovers::cleanup(own, &lefts, take);
        let refusal = if plan.copies.is_empty() {
            None
        } else {
            let writes: Vec<(Field, Option<Value>)> = plan.copies.iter().map(|(f, v)| (*f, Some(v.clone()))).collect();
            write::target(container, bags).ok().and_then(|t| {
                let (_, refused) = tagwrite::plan(t, &Track::from_tags(bags), &writes);
                (!refused.is_empty()).then(|| {
                    refused
                        .iter()
                        .map(|x| format!("{}: {}", cdrack_core::editor::label(x.field), x.reason))
                        .collect::<Vec<_>>()
                        .join("; ")
                })
            })
        };
        out.push(CleanupFile {
            track_id: r.id,
            root_id: r.root_id,
            root: PathBuf::from(r.root),
            title: r.title.unwrap_or_else(|| "Untitled".into()),
            path: r.path,
            container: r.container.clone(),
            size: r.size,
            mtime_ns: r.mtime_ns,
            leftovers: lefts.iter().map(|b| leftover_name(b.format)).collect(),
            plan,
            mp3gain,
            keeps_ape,
            refusal,
        });
    }
    Ok(out)
}

/// What the cleanup would do, without touching a file.
pub async fn cleanup_preview(
    pool: &PgPool,
    user: i64,
    library: i64,
    take: &[Field],
    remove_mp3gain: bool,
) -> Result<Vec<CleanupFile>> {
    let mut conn = pool.acquire().await?;
    owned(&mut conn, user, library).await?;
    cleanup_in(&mut conn, library, take, remove_mp3gain, Some(SHOW)).await
}

// ---------------------------------------------------------------------------
// History and undo.

impl Batch {
    /// The scope in words.
    pub fn what(&self) -> String {
        scope_words(&self.scope)
    }
}

/// A batch's scope in words.
fn scope_words(scope: &str) -> String {
    match scope {
        "cleanup" => "Leftover tag cleanup".into(),
        "lyrics" => "Lyrics as .lrc files".into(),
        s => match Scope::parse(s) {
            Scope::All => "Everything pending".into(),
            Scope::Changeset(n) => format!("Changes {n}"),
            Scope::Album(_) => "One album".into(),
        },
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Batch {
    pub id: i64,
    pub scope: String,
    pub created: String,
    pub author: Option<String>,
    pub written: i64,
    pub undone: i64,
    pub failed: i64,
}

pub async fn batches(pool: &PgPool, user: i64, library: i64) -> Result<Vec<Batch>> {
    let mut conn = pool.acquire().await?;
    owned(&mut conn, user, library).await?;
    Ok(sqlx::query_as(
        // Songs and the files beside them (covers, lyrics; decisions 85, 87).
        "SELECT b.id, b.scope, to_char(b.created_at, 'YYYY-MM-DD HH24:MI') AS created, u.display_name AS author, \
           (SELECT count(*) FROM write_journal j WHERE j.batch_id = b.id AND j.state = 'written') \
             + (SELECT count(*) FROM write_files f WHERE f.batch_id = b.id AND f.state = 'done') AS written, \
           (SELECT count(*) FROM write_journal j WHERE j.batch_id = b.id AND j.state = 'undone') \
             + (SELECT count(*) FROM write_files f WHERE f.batch_id = b.id AND f.state = 'undone') AS undone, \
           (SELECT count(*) FROM write_journal j WHERE j.batch_id = b.id AND j.state = 'failed') \
             + (SELECT count(*) FROM write_files f WHERE f.batch_id = b.id AND f.state = 'failed') AS failed \
         FROM write_batches b LEFT JOIN users u ON u.id = b.author_id \
         WHERE b.library_id = $1 ORDER BY b.id DESC LIMIT 50",
    )
    .bind(library)
    .fetch_all(&mut *conn)
    .await?)
}

#[derive(sqlx::FromRow)]
struct JournalRow {
    id: i64,
    track_id: Option<i64>,
    root_id: i64,
    root: String,
    path: String,
    container: String,
    head_before: Vec<u8>,
    tags_before: Json<Vec<TagBag>>,
    head_after_sha256: Option<String>,
    overlay_cleared: Json<Vec<serde_json::Value>>,
    tail_before: Vec<u8>,
    tail_after_len: i32,
}

/// Put every file a batch wrote back as it was (newest first), in parts. A
/// file that changed since its write is skipped and named.
async fn undo_rows(
    held: &scan::Held,
    run: i64,
    batch: i64,
    rows: Vec<JournalRow>,
    out: &mut Outcome,
) -> anyhow::Result<()> {
    let pool = held.pool().clone();
    let mut rows = rows.into_iter().peekable();
    let mut done = 0;
    while rows.peek().is_some() {
        let mut tx = held.begin().await?;
        let mut refresh = Vec::new();
        let mut stop = false;
        for j in rows.by_ref().take(PART) {
            done += 1;
            match undo_one(&pool, &mut tx, j, out, &mut refresh).await? {
                Step::Stop => {
                    stop = true;
                    break;
                }
                Step::Written | Step::Skipped => {}
            }
        }
        held.commit(tx, &refresh).await?;
        if progress(&pool, run, done).await? && rows.peek().is_some() {
            out.halted = true;
            break;
        }
        if stop {
            break;
        }
    }
    if out.stopped.is_none() && !out.halted {
        let (covers, lyrics, skipped) = crate::cover_files::undo(&pool, batch).await?;
        out.covers = covers;
        out.lyric_files = lyrics;
        out.skipped.extend(skipped);
    }
    if out.stopped.is_none() && !out.halted && out.skipped.is_empty() {
        sqlx::query("UPDATE write_batches SET undone_at = now() WHERE id = $1").bind(batch).execute(&pool).await?;
    }
    Ok(())
}

async fn undo_one(
    pool: &PgPool,
    tx: &mut Transaction<'static, Postgres>,
    j: JournalRow,
    out: &mut Outcome,
    refresh: &mut Vec<i64>,
) -> anyhow::Result<Step> {
    let who = j.path.clone();
    let abs = match inside(Path::new(&j.root), &j.path) {
        Ok(a) => a,
        Err(e) => {
            out.skipped.push((who, e));
            return Ok(Step::Skipped);
        }
    };
    let container = if j.container == "flac" { Container::Flac } else { Container::Mpeg };
    let (at, head, sha, tags) =
        (abs.clone(), j.head_before.clone(), j.head_after_sha256.clone(), j.tags_before.0.clone());
    let (tail, tail_len) = (j.tail_before.clone(), j.tail_after_len.max(0) as usize);
    let done = tokio::task::spawn_blocking(move || {
        let current = std::fs::read(&at)?;
        let restored = write::undo_bytes(container, &current, &head, sha.as_deref().unwrap_or(""), &tail, tail_len)?;
        write::verify_undo(&current, &restored, &tags)?;
        let landed = write::replace(&at, &write::temp_path(&at), &restored)?;
        Ok::<_, WriteError>((restored, landed))
    })
    .await?;
    let (bytes, (size, mtime)) = match done {
        Ok(x) => x,
        Err(e @ WriteError::Changed) => {
            out.skipped.push((who, format!("{e}; the file changed since this write")));
            return Ok(Step::Skipped);
        }
        Err(e) => {
            out.stopped = Some((who, e.to_string()));
            return Ok(Step::Stop);
        }
    };
    sqlx::query("UPDATE write_journal SET state = 'undone' WHERE id = $1").bind(j.id).execute(pool).await?;
    if let Some(track) = j.track_id {
        let probe = tokio::task::spawn_blocking(move || crate::probe::probe_bytes(&bytes)).await??;
        scan::rewrite_track_file(tx, track, j.root_id, abs, j.path.clone(), size, mtime, &probe).await?;
        // The edits the write had made redundant come back, unless the
        // field was edited again since.
        for c in &j.overlay_cleared.0 {
            sqlx::query("INSERT INTO overlays (track_id, field, value) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
                .bind(track)
                .bind(c["field"].as_str().unwrap_or_default())
                .bind(c.get("value").filter(|v| !v.is_null()))
                .execute(&mut **tx)
                .await?;
        }
        refresh.push(track);
    }
    out.written += 1;
    Ok(Step::Written)
}

/// A run as the page shows it.
#[derive(Debug, Clone)]
pub struct RunView {
    pub id: i64,
    pub undo: bool,
    /// The batch's scope in words.
    pub what: String,
    pub total: Option<i64>,
    pub done: i64,
    pub running: bool,
    pub stopping: bool,
    pub outcome: Option<Outcome>,
}

impl RunView {
    /// The outcome's heading, before the count.
    pub fn heading(&self) -> &'static str {
        if self.undo {
            "Undone"
        } else if self.what == scope_words("cleanup") {
            "Cleaned"
        } else {
            "Written"
        }
    }

    /// Whole percent done, for the progress bar.
    pub fn percent(&self) -> i64 {
        match self.total {
            Some(t) if t > 0 => (self.done * 100 / t).min(100),
            _ => 0,
        }
    }
}

/// The run asked for, or else the one running in the library, if any.
pub async fn run_view(pool: &PgPool, user: i64, library: i64, run: Option<i64>) -> Result<Option<RunView>> {
    let mut conn = pool.acquire().await?;
    owned(&mut conn, user, library).await?;
    type Row = (i64, bool, String, Option<i32>, i32, bool, bool, Option<Json<Outcome>>);
    let row: Option<Row> = sqlx::query_as(
        "SELECT w.id, w.undo, b.scope, w.total, w.done, w.finished_at IS NULL, w.stop_requested, w.outcome \
         FROM write_runs w JOIN write_batches b ON b.id = w.batch_id \
         WHERE w.library_id = $1 AND (w.id = $2 OR ($2 IS NULL AND w.finished_at IS NULL)) \
         ORDER BY w.id DESC LIMIT 1",
    )
    .bind(library)
    .bind(run)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(|(id, undo, scope, total, done, running, stopping, outcome)| RunView {
        id,
        undo,
        what: scope_words(&scope),
        total: total.map(i64::from),
        done: done.into(),
        running,
        stopping,
        outcome: outcome.map(|o| o.0),
    }))
}

/// Stop: the run ends after the part in hand; what it wrote stays.
pub async fn request_stop(pool: &PgPool, user: i64, library: i64, run: i64) -> Result<()> {
    let mut conn = pool.acquire().await?;
    owned(&mut conn, user, library).await?;
    let n = sqlx::query("UPDATE write_runs SET stop_requested = true WHERE id = $1 AND library_id = $2")
        .bind(run)
        .bind(library)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    if n == 0 { Err(WritebackError::NotFound) } else { Ok(()) }
}

/// At start: a run still open is one a shutdown cut short. Every part it
/// committed stays; the rest is still pending.
pub async fn finish_interrupted(pool: &PgPool) -> Result<usize> {
    let open: Vec<(i64, i64)> =
        sqlx::query_as("SELECT id, batch_id FROM write_runs WHERE finished_at IS NULL").fetch_all(pool).await?;
    for (id, batch) in &open {
        let out = Outcome {
            batch: *batch,
            stopped: Some((
                "The run".into(),
                "a restart cut it short. What it wrote stays (see the history); start it again for the rest.".into(),
            )),
            ..Outcome::default()
        };
        finish(pool, *id, &out).await?;
    }
    Ok(open.len())
}

/// At start, with writes on: a pending journal row is a write a crash cut
/// short. Its hidden temporary file goes; when the file on disk is already
/// the new one (the rename happened) the row is marked written, else failed
/// (the original stayed). The next scan brings the catalog in line.
pub async fn recover(pool: &PgPool) -> Result<usize> {
    type Row = (i64, Option<String>, String, String, String, Option<String>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT j.id, j.temp_path, r.path, j.path, j.container, j.head_after_sha256 FROM write_journal j \
         JOIN library_roots r ON r.id = j.root_id WHERE j.state = 'pending'",
    )
    .fetch_all(pool)
    .await?;
    let n = rows.len();
    for (id, temp, root, rel, container, sha) in rows {
        let landed = tokio::task::spawn_blocking(move || {
            if let Some(t) = temp {
                let _ = std::fs::remove_file(t);
            }
            let c = if container == "flac" { Container::Flac } else { Container::Mpeg };
            let bytes = std::fs::read(Path::new(&root).join(&rel)).ok()?;
            let h = write::head_len(c, &bytes)?;
            (Some(write::sha256(&bytes[..h])) == sha).then_some(())
        })
        .await
        .map_err(anyhow::Error::from)?;
        let (state, note) = match landed {
            Some(()) => ("written", "a restart cut the write short after the file was replaced"),
            None => ("failed", "a restart cut the write short; the original file stayed"),
        };
        sqlx::query("UPDATE write_journal SET state = $2, error = $3, temp_path = NULL WHERE id = $1")
            .bind(id)
            .bind(state)
            .bind(note)
            .execute(pool)
            .await?;
    }
    Ok(n + crate::cover_files::recover(pool).await?)
}
