//! Write to files (decision 8, phase 2 step 5): the owner's applied edits
//! go into the files they belong to, in batches, journaled and undoable.
//! Only with `CDRACK_ALLOW_FILE_WRITES` and a library folder that takes a
//! write; FLAC and MP3 only. `write` does the bytes; this module decides
//! what to write, keeps the journal and the catalog in step.
//!
//! Per file, in order: read and check it is the file the catalog knows;
//! edit and check in memory; journal the original tag region (committed
//! before the file is touched); replace the file atomically and read it
//! back; then, in the batch's transaction, the track row takes the new file
//! and the overlay fields the file now carries are cleared. A refused file
//! is skipped with its reason; a failed check stops the batch.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use cdrack_core::identity::Container;
use cdrack_core::model::Track;
use cdrack_core::overlay::{Field, Overlay, Value};
use cdrack_core::tags::TagBag;
use cdrack_core::tagwrite;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use crate::scan::{self, Edit, Locked, Settings};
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

async fn pending_in(conn: &mut PgConnection, library: i64, scope: Scope) -> Result<Vec<Pending>> {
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
         ORDER BY t.root_id, t.path LIMIT {SHOW}"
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
    pending_in(&mut conn, library, scope).await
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
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    pub batch: i64,
    pub written: usize,
    /// File (title and path) and why it was skipped.
    pub skipped: Vec<(String, String)>,
    /// The file and the failure that stopped the batch.
    pub stopped: Option<(String, String)>,
}

/// The file on disk, refusing a path that leaves its library folder.
fn inside(root: &Path, rel: &str) -> std::result::Result<PathBuf, String> {
    let abs = root.join(rel);
    let real = abs.canonicalize().map_err(|e| e.to_string())?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    if real.starts_with(&root) { Ok(real) } else { Err("the file is outside its library folder".into()) }
}

struct WriteBatch {
    pool: PgPool,
    user: i64,
    library: i64,
    scope: Scope,
}

impl Edit for WriteBatch {
    type Output = std::result::Result<Outcome, WritebackError>;

    async fn run(self, tx: &mut Transaction<'_, Postgres>) -> anyhow::Result<(Self::Output, Option<Vec<i64>>)> {
        match owned(tx, self.user, self.library).await {
            Ok(()) => {}
            Err(WritebackError::NotFound) => return Ok((Err(WritebackError::NotFound), None)),
            Err(e) => return Err(anyhow::anyhow!(e)),
        }
        if let Scope::Changeset(n) = self.scope {
            let ok: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM changesets WHERE id = $1 AND library_id = $2)")
                    .bind(n)
                    .bind(self.library)
                    .fetch_one(&mut **tx)
                    .await?;
            if !ok {
                return Ok((Err(WritebackError::NotFound), None));
            }
        }
        let files = pending_in(tx, self.library, self.scope).await.map_err(|e| anyhow::anyhow!(e))?;
        let batch: i64 = sqlx::query_scalar(
            "INSERT INTO write_batches (library_id, author_id, scope) VALUES ($1, $2, $3) RETURNING id",
        )
        .bind(self.library)
        .bind(self.user)
        .bind(self.scope.key())
        .fetch_one(&self.pool)
        .await?;
        let mut out = Outcome { batch, ..Outcome::default() };
        let mut refresh = Vec::new();
        for p in files {
            let who = format!("{} ({})", p.title, p.path);
            if let Some(r) = &p.refusal {
                out.skipped.push((who, r.clone()));
                continue;
            }
            let abs = match inside(&p.root, &p.path) {
                Ok(a) => a,
                Err(e) => {
                    out.skipped.push((who, e));
                    continue;
                }
            };
            let cover: Option<Vec<u8>> = match p.writes.iter().find_map(|(f, v)| match (f, v) {
                (Field::Cover, Some(Value::Text(h))) => Some(h.clone()),
                _ => None,
            }) {
                Some(h) => {
                    sqlx::query_scalar("SELECT bytes FROM uploaded_covers WHERE hash = $1")
                        .bind(&h)
                        .fetch_optional(&self.pool)
                        .await?
                }
                None => None,
            };

            // Read and edit in memory; nothing on disk changes here.
            let (size, mtime, writes) = (p.size as u64, p.mtime_ns, p.writes.clone());
            let read_at = abs.clone();
            let prepared = tokio::task::spawn_blocking(move || {
                let original = write::read_checked(&read_at, size, mtime)?;
                let prepared = write::prepare(&original, &writes, cover.as_deref())?;
                Ok::<_, WriteError>((original, prepared))
            })
            .await?;
            let (original, prepared) = match prepared {
                Ok(x) => x,
                Err(e @ WriteError::Verify(_)) => {
                    out.stopped = Some((who, e.to_string()));
                    break;
                }
                Err(e) => {
                    out.skipped.push((who, e.to_string()));
                    continue;
                }
            };

            // Journal first, committed on its own, so an undo is always possible.
            let temp = write::temp_path(&abs);
            let fields: Vec<String> = p.writes.iter().map(|(f, _)| f.name().to_string()).collect();
            let journal: i64 = sqlx::query_scalar(
                "INSERT INTO write_journal (batch_id, track_id, root_id, path, container, temp_path, head_before, \
                   size_before, mtime_before, tags_before, fields, head_after_sha256) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) RETURNING id",
            )
            .bind(batch)
            .bind(p.track_id)
            .bind(p.root_id)
            .bind(&p.path)
            .bind(&p.container)
            .bind(temp.to_string_lossy().to_string())
            .bind(&prepared.head_before)
            .bind(p.size)
            .bind(p.mtime_ns)
            .bind(Json(&prepared.tags_before))
            .bind(&fields)
            .bind(&prepared.head_after_sha256)
            .fetch_one(&self.pool)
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
                        .execute(&self.pool)
                        .await?;
                    out.stopped = Some((who, note));
                    break;
                }
            };
            sqlx::query(
                "UPDATE write_journal SET state = 'written', size_after = $2, mtime_after = $3, temp_path = NULL WHERE id = $1",
            )
            .bind(journal)
            .bind(size_after as i64)
            .bind(mtime_after)
            .execute(&self.pool)
            .await?;

            // The catalog follows the file; the overlay it now carries goes.
            let bytes = prepared.new;
            let probe = tokio::task::spawn_blocking(move || crate::probe::probe_bytes(&bytes)).await??;
            scan::rewrite_track_file(tx, p.track_id, p.root_id, abs, p.path.clone(), size_after, mtime_after, &probe)
                .await?;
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
                .execute(&self.pool)
                .await?;
            out.written += 1;
            refresh.push(p.track_id);
        }
        Ok((Ok(out), Some(refresh)))
    }
}

/// Write the scope's pending edits into their files.
pub async fn write_scope(
    pool: &PgPool,
    settings: &Settings,
    allowed: bool,
    user: i64,
    library: i64,
    scope: Scope,
) -> Result<Outcome> {
    {
        let mut conn = pool.acquire().await?;
        owned(&mut conn, user, library).await?;
    }
    if !allowed {
        return Err(WritebackError::Off);
    }
    let r = readiness(pool, allowed, library).await?;
    if !r.unwritable.is_empty() {
        return Err(WritebackError::NotWritable(r.unwritable.join("; ")));
    }
    let edit = WriteBatch { pool: pool.clone(), user, library, scope };
    match scan::edit_library(pool, library, settings, edit).await? {
        Locked::Busy => Err(WritebackError::Busy),
        Locked::Done(o, _) => o,
    }
}

// ---------------------------------------------------------------------------
// History and undo.

impl Batch {
    /// The scope in words.
    pub fn what(&self) -> String {
        match Scope::parse(&self.scope) {
            Scope::All => "Everything pending".into(),
            Scope::Changeset(n) => format!("Changes {n}"),
            Scope::Album(_) => "One album".into(),
        }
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
        "SELECT b.id, b.scope, to_char(b.created_at, 'YYYY-MM-DD HH24:MI') AS created, u.display_name AS author, \
           count(*) FILTER (WHERE j.state = 'written') AS written, \
           count(*) FILTER (WHERE j.state = 'undone') AS undone, \
           count(*) FILTER (WHERE j.state = 'failed') AS failed \
         FROM write_batches b LEFT JOIN users u ON u.id = b.author_id \
         LEFT JOIN write_journal j ON j.batch_id = b.id \
         WHERE b.library_id = $1 GROUP BY b.id, u.display_name ORDER BY b.id DESC LIMIT 50",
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
}

struct UndoBatch {
    pool: PgPool,
    user: i64,
    library: i64,
    batch: i64,
}

impl Edit for UndoBatch {
    type Output = std::result::Result<Outcome, WritebackError>;

    async fn run(self, tx: &mut Transaction<'_, Postgres>) -> anyhow::Result<(Self::Output, Option<Vec<i64>>)> {
        let found: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM write_batches b JOIN libraries l ON l.id = b.library_id \
             WHERE b.id = $1 AND b.library_id = $2 AND l.owner_id = $3)",
        )
        .bind(self.batch)
        .bind(self.library)
        .bind(self.user)
        .fetch_one(&mut **tx)
        .await?;
        if !found {
            return Ok((Err(WritebackError::NotFound), None));
        }
        let rows: Vec<JournalRow> = sqlx::query_as(
            "SELECT j.id, j.track_id, j.root_id, r.path AS root, j.path, j.container, j.head_before, j.tags_before, \
               j.head_after_sha256, j.overlay_cleared \
             FROM write_journal j JOIN library_roots r ON r.id = j.root_id \
             WHERE j.batch_id = $1 AND j.state = 'written' ORDER BY j.id DESC",
        )
        .bind(self.batch)
        .fetch_all(&mut **tx)
        .await?;
        let mut out = Outcome { batch: self.batch, ..Outcome::default() };
        let mut refresh = Vec::new();
        for j in rows {
            let who = j.path.clone();
            let abs = match inside(Path::new(&j.root), &j.path) {
                Ok(a) => a,
                Err(e) => {
                    out.skipped.push((who, e));
                    continue;
                }
            };
            let container = if j.container == "flac" { Container::Flac } else { Container::Mpeg };
            let (at, head, sha, tags) =
                (abs.clone(), j.head_before.clone(), j.head_after_sha256.clone(), j.tags_before.0.clone());
            let done = tokio::task::spawn_blocking(move || {
                let current = std::fs::read(&at)?;
                let restored = write::undo_bytes(container, &current, &head, sha.as_deref().unwrap_or(""))?;
                write::verify_undo(&current, &restored, &tags)?;
                let landed = write::replace(&at, &write::temp_path(&at), &restored)?;
                Ok::<_, WriteError>((restored, landed))
            })
            .await?;
            let (bytes, (size, mtime)) = match done {
                Ok(x) => x,
                Err(e @ WriteError::Changed) => {
                    out.skipped.push((who, format!("{e}; the file changed since this write")));
                    continue;
                }
                Err(e) => {
                    out.stopped = Some((who, e.to_string()));
                    break;
                }
            };
            sqlx::query("UPDATE write_journal SET state = 'undone' WHERE id = $1")
                .bind(j.id)
                .execute(&self.pool)
                .await?;
            if let Some(track) = j.track_id {
                let probe = tokio::task::spawn_blocking(move || crate::probe::probe_bytes(&bytes)).await??;
                scan::rewrite_track_file(tx, track, j.root_id, abs, j.path.clone(), size, mtime, &probe).await?;
                // The edits the write had made redundant come back, unless
                // the field was edited again since.
                for c in &j.overlay_cleared.0 {
                    sqlx::query(
                        "INSERT INTO overlays (track_id, field, value) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
                    )
                    .bind(track)
                    .bind(c["field"].as_str().unwrap_or_default())
                    .bind(c.get("value").filter(|v| !v.is_null()))
                    .execute(&mut **tx)
                    .await?;
                }
                refresh.push(track);
            }
            out.written += 1;
        }
        if out.stopped.is_none() && out.skipped.is_empty() {
            sqlx::query("UPDATE write_batches SET undone_at = now() WHERE id = $1")
                .bind(self.batch)
                .execute(&self.pool)
                .await?;
        }
        Ok((Ok(out), Some(refresh)))
    }
}

/// Put every file a batch wrote back as it was (newest first). A file that
/// changed since its write is skipped and named.
pub async fn undo(
    pool: &PgPool,
    settings: &Settings,
    allowed: bool,
    user: i64,
    library: i64,
    batch: i64,
) -> Result<Outcome> {
    {
        let mut conn = pool.acquire().await?;
        owned(&mut conn, user, library).await?;
    }
    if !allowed {
        return Err(WritebackError::Off);
    }
    let r = readiness(pool, allowed, library).await?;
    if !r.unwritable.is_empty() {
        return Err(WritebackError::NotWritable(r.unwritable.join("; ")));
    }
    let edit = UndoBatch { pool: pool.clone(), user, library, batch };
    match scan::edit_library(pool, library, settings, edit).await? {
        Locked::Busy => Err(WritebackError::Busy),
        Locked::Done(o, _) => o,
    }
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
    Ok(n)
}
