//! Cover files beside the music (decision 85): "Write to files" also saves
//! an album's uploaded cover as `cover.jpg` or `cover.png` in each folder
//! holding the songs it was written to, so file browsers show it. The one
//! kind of file CDRack creates inside a library folder, and only from that
//! action (invariant amended). Journaled like tag writes (`write_files`):
//! the bytes before (none: no file) and a hash of what was written, so
//! Undo puts the folder back and refuses a file changed since; a crash
//! mid-write is settled at the next start.
//!
//! In a folder: a cover file of the same type keeps its name (`Cover.JPG`
//! stays), else `cover.jpg` or `cover.png` is made; cover files of the
//! other type go, so one remains. Only plain files are touched: a link or
//! a folder named like a cover stops that folder.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use sqlx::PgPool;

use crate::write;

/// The cover file names looked for, any case.
const NAMES: [&str; 3] = ["cover.jpg", "cover.jpeg", "cover.png"];

/// The image's type by its first bytes: `jpg` or `png` (else not written).
pub fn kind(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if b.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("png")
    } else {
        None
    }
}

fn kind_of_name(name: &str) -> Option<&'static str> {
    let l = name.to_lowercase();
    match l.as_str() {
        "cover.jpg" | "cover.jpeg" => Some("jpg"),
        "cover.png" => Some("png"),
        _ => None,
    }
}

/// What to do in a folder for a cover of type `ext`, given the cover files
/// there (names): the name to write, and the names to remove.
pub fn plan(existing: &[String], ext: &str) -> (String, Vec<String>) {
    let same = existing.iter().find(|n| kind_of_name(n) == Some(ext)).cloned();
    let target = same.unwrap_or_else(|| format!("cover.{ext}"));
    let remove = existing.iter().filter(|n| **n != target).cloned().collect();
    (target, remove)
}

/// The cover files in `dir`; refused if one is not a plain file.
fn existing(dir: &Path) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().to_string();
        if !NAMES.contains(&name.to_lowercase().as_str()) {
            continue;
        }
        let meta = fs::symlink_metadata(e.path())?;
        anyhow::ensure!(meta.file_type().is_file(), "{name} is not a plain file");
        out.push(name);
    }
    out.sort();
    Ok(out)
}

/// Put `bytes` at `path` atomically (a hidden file renamed over it), with
/// `perms`, then read it back.
pub(crate) fn place(path: &Path, temp: &Path, bytes: &[u8], perms: fs::Permissions) -> anyhow::Result<()> {
    let result = (|| -> anyhow::Result<()> {
        let mut f = File::options().write(true).create_new(true).open(temp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::set_permissions(temp, perms)?;
        fs::rename(temp, path)?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(temp);
        return Err(e);
    }
    if let Some(dir) = path.parent() {
        File::open(dir)?.sync_all()?;
    }
    anyhow::ensure!(fs::read(path)? == bytes, "what landed on disk differs from what was written");
    Ok(())
}

/// A folder to put a cover in: its library folder, the folder itself (on
/// disk, already checked to be inside the root), a song there (whose
/// permission bits the cover file takes) and the uploaded cover's hash.
#[derive(Debug, Clone)]
pub struct Folder {
    pub root_id: i64,
    pub root: PathBuf,
    pub dir: PathBuf,
    pub song: PathBuf,
    pub hash: String,
}

/// Collects the folders of a batch's written songs; a folder whose songs
/// were given different covers gets none.
#[derive(Default)]
pub struct Folders {
    by_dir: BTreeMap<PathBuf, Option<Folder>>,
}

impl Folders {
    pub fn add(&mut self, root_id: i64, root: &Path, song: &Path, hash: &str) {
        let Some(dir) = song.parent() else { return };
        let f = Folder {
            root_id,
            root: root.to_path_buf(),
            dir: dir.to_path_buf(),
            song: song.to_path_buf(),
            hash: hash.into(),
        };
        self.by_dir
            .entry(dir.to_path_buf())
            .and_modify(|e| {
                if e.as_ref().is_some_and(|x| x.hash != hash) {
                    *e = None;
                }
            })
            .or_insert(Some(f));
    }

    pub fn is_empty(&self) -> bool {
        self.by_dir.is_empty()
    }
}

fn rel(root: &Path, abs: &Path) -> anyhow::Result<String> {
    let root = root.canonicalize()?;
    Ok(abs.strip_prefix(&root).context("outside its library folder")?.to_string_lossy().to_string())
}

/// Write the batch's cover files: the number of folders now holding the
/// cover, and the folders skipped with why.
pub async fn write_all(pool: &PgPool, batch: i64, folders: Folders) -> anyhow::Result<(usize, Vec<(String, String)>)> {
    let (mut written, mut skipped) = (0, Vec::new());
    for (dir, f) in folders.by_dir {
        let shown = dir.to_string_lossy().to_string();
        let Some(f) = f else {
            skipped.push((shown, "its songs were given different covers; no cover file written".into()));
            continue;
        };
        let bytes: Option<Vec<u8>> = sqlx::query_scalar("SELECT bytes FROM uploaded_covers WHERE hash = $1")
            .bind(&f.hash)
            .fetch_optional(pool)
            .await?;
        let Some(bytes) = bytes else { continue };
        let Some(ext) = kind(&bytes) else {
            skipped.push((shown, "the cover is neither JPEG nor PNG; no cover file written".into()));
            continue;
        };
        match write_folder(pool, batch, &f, &bytes, ext).await {
            Ok(true) => written += 1,
            Ok(false) => {}
            Err(e) => skipped.push((shown, format!("cover file: {e:#}"))),
        }
    }
    Ok((written, skipped))
}

/// One folder. `Ok(false)`: the cover file was already there, nothing to do.
async fn write_folder(pool: &PgPool, batch: i64, f: &Folder, bytes: &[u8], ext: &str) -> anyhow::Result<bool> {
    let dir = f.dir.clone();
    let names = tokio::task::spawn_blocking(move || existing(&dir)).await??;
    let (target, remove) = plan(&names, ext);
    let at = f.dir.join(&target);
    let before: Option<Vec<u8>> = if names.contains(&target) { Some(fs::read(&at)?) } else { None };
    if before.as_deref() == Some(bytes) && remove.is_empty() {
        return Ok(false);
    }
    if before.as_deref() != Some(bytes) {
        let temp = write::temp_path(&at);
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO write_files (batch_id, root_id, path, action, temp_path, bytes_before, sha256_after) \
             VALUES ($1, $2, $3, 'write', $4, $5, $6) RETURNING id",
        )
        .bind(batch)
        .bind(f.root_id)
        .bind(rel(&f.root, &at)?)
        .bind(temp.to_string_lossy().to_string())
        .bind(&before)
        .bind(write::sha256(bytes))
        .fetch_one(pool)
        .await?;
        let perms = fs::metadata(&f.song)?.permissions();
        let (path, data) = (at.clone(), bytes.to_vec());
        let done = tokio::task::spawn_blocking(move || place(&path, &temp, &data, perms)).await?;
        let (state, error) = match &done {
            Ok(()) => ("done", None),
            Err(e) => ("failed", Some(format!("{e:#}"))),
        };
        sqlx::query("UPDATE write_files SET state = $2, error = $3, temp_path = NULL WHERE id = $1")
            .bind(id)
            .bind(state)
            .bind(error)
            .execute(pool)
            .await?;
        done?;
    }
    for name in remove {
        let old = f.dir.join(&name);
        let was = fs::read(&old)?;
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO write_files (batch_id, root_id, path, action, bytes_before) VALUES ($1, $2, $3, 'remove', $4) \
             RETURNING id",
        )
        .bind(batch)
        .bind(f.root_id)
        .bind(rel(&f.root, &old)?)
        .bind(&was)
        .fetch_one(pool)
        .await?;
        let gone = fs::remove_file(&old).and_then(|_| File::open(&f.dir)?.sync_all());
        sqlx::query("UPDATE write_files SET state = $2, error = $3 WHERE id = $1")
            .bind(id)
            .bind(if gone.is_ok() { "done" } else { "failed" })
            .bind(gone.as_ref().err().map(|e| e.to_string()))
            .execute(pool)
            .await?;
        gone?;
    }
    Ok(true)
}

/// The file on disk for a journaled path, refusing one outside its root.
fn on_disk(root: &Path, rel: &str) -> anyhow::Result<PathBuf> {
    let abs = root.join(rel);
    let dir = abs.parent().context("no folder")?.canonicalize()?;
    anyhow::ensure!(dir.starts_with(root.canonicalize()?), "the file is outside its library folder");
    Ok(dir.join(abs.file_name().context("no name")?))
}

/// Undo a batch's files beside the music (covers, and the `.lrc` files of
/// decision 87), newest first: the cover folders put back (a folder's new
/// cover and its removed one count once), the `.lrc` files put back, and
/// the files left (changed since, or a file in the way) with why.
pub async fn undo(pool: &PgPool, batch: i64) -> anyhow::Result<(usize, usize, Vec<(String, String)>)> {
    type Row = (i64, String, String, String, Option<Vec<u8>>, Option<String>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT f.id, r.path, f.path, f.action, f.bytes_before, f.sha256_after FROM write_files f \
         JOIN library_roots r ON r.id = f.root_id WHERE f.batch_id = $1 AND f.state = 'done' ORDER BY f.id DESC",
    )
    .bind(batch)
    .fetch_all(pool)
    .await?;
    let (mut folders, mut lyrics, mut skipped) = (std::collections::BTreeSet::new(), 0, Vec::new());
    for (id, root, path, action, before, sha) in rows {
        let shown = path.clone();
        let folder = (root.clone(), Path::new(&path).parent().map(Path::to_path_buf));
        let lrc = path.to_lowercase().ends_with(".lrc");
        let result = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            let at = on_disk(Path::new(&root), &path)?;
            match action.as_str() {
                "write" => {
                    let now = fs::read(&at).context("the cover file is gone")?;
                    anyhow::ensure!(Some(write::sha256(&now)) == sha, "the cover file changed since this write");
                    match before {
                        Some(b) => {
                            let perms = fs::metadata(&at)?.permissions();
                            place(&at, &write::temp_path(&at), &b, perms)?;
                        }
                        None => {
                            fs::remove_file(&at)?;
                            if let Some(dir) = at.parent() {
                                File::open(dir)?.sync_all()?;
                            }
                        }
                    }
                }
                _ => {
                    anyhow::ensure!(fs::symlink_metadata(&at).is_err(), "a file is there again");
                    let b = before.unwrap_or_default();
                    let temp = write::temp_path(&at);
                    let mut f = File::options().write(true).create_new(true).open(&temp)?;
                    f.write_all(&b)?;
                    f.sync_all()?;
                    drop(f);
                    fs::rename(&temp, &at)?;
                    if let Some(dir) = at.parent() {
                        File::open(dir)?.sync_all()?;
                    }
                }
            }
            Ok(())
        })
        .await?;
        match result {
            Ok(()) => {
                sqlx::query("UPDATE write_files SET state = 'undone' WHERE id = $1").bind(id).execute(pool).await?;
                if lrc {
                    lyrics += 1;
                } else {
                    folders.insert(folder);
                }
            }
            Err(e) => skipped.push((shown, format!("{e:#}"))),
        }
    }
    Ok((folders.len(), lyrics, skipped))
}

/// At start: a pending row is a cover write a crash cut short. Its
/// temporary file goes; it is done when the disk shows the outcome (the
/// new cover there, or the old one gone), else failed.
pub async fn recover(pool: &PgPool) -> anyhow::Result<usize> {
    type Row = (i64, Option<String>, String, String, String, Option<String>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT f.id, f.temp_path, r.path, f.path, f.action, f.sha256_after FROM write_files f \
         JOIN library_roots r ON r.id = f.root_id WHERE f.state = 'pending'",
    )
    .fetch_all(pool)
    .await?;
    let n = rows.len();
    for (id, temp, root, path, action, sha) in rows {
        let landed = tokio::task::spawn_blocking(move || {
            if let Some(t) = temp {
                let _ = fs::remove_file(t);
            }
            let at = Path::new(&root).join(&path);
            match action.as_str() {
                "write" => fs::read(&at).ok().map(|b| write::sha256(&b)) == sha,
                _ => fs::symlink_metadata(&at).is_err(),
            }
        })
        .await?;
        let (state, note) = if landed {
            ("done", "a restart cut the cover write short after it landed")
        } else {
            ("failed", "a restart cut the cover write short; the folder stayed as it was")
        };
        sqlx::query("UPDATE write_files SET state = $2, error = $3, temp_path = NULL WHERE id = $1")
            .bind(id)
            .bind(state)
            .bind(note)
            .execute(pool)
            .await?;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_type_comes_from_the_bytes() {
        assert_eq!(kind(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0]), Some("jpg"));
        assert_eq!(kind(b"\x89PNG\r\n\x1a\n...."), Some("png"));
        assert_eq!(kind(b"GIF89a"), None);
        assert_eq!(kind(b""), None);
    }

    #[test]
    fn one_cover_file_remains_and_yours_keeps_its_name() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        // Nothing there: cover.<type>.
        assert_eq!(plan(&[], "jpg"), ("cover.jpg".into(), vec![]));
        // Same type in another case or spelling: that name stays.
        assert_eq!(plan(&s(&["Cover.JPG"]), "jpg"), ("Cover.JPG".into(), vec![]));
        assert_eq!(plan(&s(&["cover.jpeg"]), "jpg"), ("cover.jpeg".into(), vec![]));
        // The other type goes.
        assert_eq!(plan(&s(&["cover.png"]), "jpg"), ("cover.jpg".into(), s(&["cover.png"])));
        assert_eq!(plan(&s(&["Cover.jpg", "cover.png"]), "png"), ("cover.png".into(), s(&["Cover.jpg"])));
        // Two of the same type: the first is written, the other goes.
        assert_eq!(plan(&s(&["Cover.jpg", "cover.jpeg"]), "jpg"), ("Cover.jpg".into(), s(&["cover.jpeg"])));
    }

    #[test]
    fn links_and_folders_named_cover_stop_the_folder() {
        let dir = std::env::temp_dir().join(format!("cdrack-cover-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(dir.join("cover.png")).unwrap();
        assert!(existing(&dir).is_err(), "a folder named cover.png");
        fs::remove_dir(dir.join("cover.png")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/hostname", dir.join("cover.jpg")).unwrap();
            assert!(existing(&dir).is_err(), "a link named cover.jpg");
            fs::remove_file(dir.join("cover.jpg")).unwrap();
        }
        fs::write(dir.join("Cover.PNG"), b"x").unwrap();
        fs::write(dir.join("song.flac"), b"x").unwrap();
        assert_eq!(existing(&dir).unwrap(), ["Cover.PNG"]);
        fs::remove_dir_all(dir).unwrap();
    }
}
