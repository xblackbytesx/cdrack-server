//! Walking a library root: audio files with size and mtime, and folder
//! cover images. Read-only.
//!
//! Any directory that cannot be read fails the walk: a half-read root must
//! never turn the unread part into missing tracks (an NFS hiccup is not a
//! deletion). Hidden entries, Synology's `@eaDir` and recycle bins are
//! skipped, symlinks are not followed (no loops, no escaping the root).

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::time::UNIX_EPOCH;

use crate::probe::is_audio;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    /// Relative to the root, `/`-separated.
    pub rel: String,
    pub size: u64,
    pub mtime_ns: i64,
}

#[derive(Debug, Default)]
pub struct Walked {
    pub audio: Vec<FileEntry>,
    /// Cover candidates per directory (relative, `""` for the root).
    pub images: HashMap<String, Vec<FileEntry>>,
    /// `.lrc` lyrics files, by their path without the extension (the audio
    /// file `A/01.flac` pairs with `A/01.lrc`).
    pub lyrics: HashMap<String, FileEntry>,
    /// Entries skipped because their name is not valid UTF-8.
    pub bad_names: usize,
}

/// The key a lyrics sidecar and its audio file share: the path without
/// the extension.
pub fn stem(rel: &str) -> &str {
    match rel.rsplit_once('.') {
        Some((s, _)) if !s.ends_with('/') && !s.is_empty() => s,
        _ => rel,
    }
}

const SKIP_DIRS: &[&str] = &["@eaDir", "#recycle", "#snapshot", "$RECYCLE.BIN", "lost+found"];

/// `cover`, `folder`, `front`, `album` with an image extension; the rank
/// orders them (lower wins).
pub fn cover_rank(name: &str) -> Option<usize> {
    let (stem, ext) = name.rsplit_once('.')?;
    if !["jpg", "jpeg", "png", "webp"].iter().any(|e| e.eq_ignore_ascii_case(ext)) {
        return None;
    }
    ["cover", "folder", "front", "album"].iter().position(|s| s.eq_ignore_ascii_case(stem))
}

pub fn mtime_ns(m: &std::fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
}

pub fn walk(root: &Path) -> io::Result<Walked> {
    let mut out = Walked::default();
    let mut stack = vec![String::new()];
    while let Some(rel_dir) = stack.pop() {
        let dir = if rel_dir.is_empty() { root.to_path_buf() } else { root.join(&rel_dir) };
        let mut entries: Vec<_> = std::fs::read_dir(&dir)?.collect::<io::Result<_>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let Ok(name) = e.file_name().into_string() else {
                out.bad_names += 1;
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let ft = e.file_type()?;
            let rel = if rel_dir.is_empty() { name.clone() } else { format!("{rel_dir}/{name}") };
            if ft.is_dir() {
                if !SKIP_DIRS.contains(&name.as_str()) {
                    stack.push(rel);
                }
            } else if ft.is_file() {
                let audio = is_audio(&name);
                let image = !audio && cover_rank(&name).is_some();
                let lrc = name.rsplit_once('.').is_some_and(|(_, x)| x.eq_ignore_ascii_case("lrc"));
                if audio || image || lrc {
                    let m = e.metadata()?;
                    let f = FileEntry { rel, size: m.len(), mtime_ns: mtime_ns(&m) };
                    if audio {
                        out.audio.push(f);
                    } else if image {
                        out.images.entry(rel_dir.clone()).or_default().push(f);
                    } else {
                        out.lyrics.insert(stem(&f.rel).to_string(), f);
                    }
                }
            }
        }
    }
    out.audio.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems_pair_lyrics_with_audio() {
        assert_eq!(stem("A/Rec/01 - One.flac"), "A/Rec/01 - One");
        assert_eq!(stem("A/Rec/01 - One.LRC"), "A/Rec/01 - One");
        assert_eq!(stem("noext"), "noext");
        assert_eq!(stem("A/.hidden"), "A/.hidden");
    }

    #[test]
    fn cover_names() {
        assert_eq!(cover_rank("cover.jpg"), Some(0));
        assert_eq!(cover_rank("Folder.JPEG"), Some(1));
        assert_eq!(cover_rank("front.png"), Some(2));
        assert_eq!(cover_rank("back.jpg"), None);
        assert_eq!(cover_rank("cover.txt"), None);
        assert_eq!(cover_rank("cover"), None);
    }

    #[test]
    fn walks_audio_and_covers_and_skips_noise() {
        let root = std::env::temp_dir().join(format!("cdrack-walk-{}", uuid::Uuid::new_v4().simple()));
        for d in ["A/Rec/CD1", "A/Rec/@eaDir", "A/.hidden"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in ["A/Rec/CD1/01.flac", "A/Rec/cover.jpg", "A/Rec/notes.txt", "A/Rec/@eaDir/x.mp3", "A/.hidden/y.mp3"] {
            std::fs::write(root.join(f), b"x").unwrap();
        }
        std::os::unix::fs::symlink(root.join("A"), root.join("A/Rec/loop")).unwrap();
        let w = walk(&root).unwrap();
        assert_eq!(w.audio.iter().map(|f| f.rel.as_str()).collect::<Vec<_>>(), ["A/Rec/CD1/01.flac"]);
        assert_eq!(w.images["A/Rec"][0].rel, "A/Rec/cover.jpg");
        assert!(walk(&root.join("nope")).is_err(), "a missing root is an error, not an empty library");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
