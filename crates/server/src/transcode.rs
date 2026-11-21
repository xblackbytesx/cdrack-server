//! Derived audio (decisions 12 and 24): the player stream (FLAC in
//! fragmented MP4) and the Opus and MP3 transcodes, made by ffmpeg, served
//! while they are being made, and kept in a size-capped cache.
//!
//! - One ffmpeg per (audio identity, profile) at a time: listeners who
//!   arrive while it runs read the same growing `.part` file.
//! - Finished files move to `<cache>/stream/<profile>/<xx>/<hash>.<ext>`;
//!   later requests get them with ranges. Reading one marks it used; the
//!   least recently used go first when the cache passes its cap.
//! - ffmpeg is called with an argument list (never a shell); inputs are
//!   `file:` URLs with a file-only protocol whitelist, so no path can be
//!   read as another protocol. Library files are only ever read.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::{Semaphore, watch};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Profile {
    /// For the web player's MSE engine: FLAC in fragmented MP4. FLAC is
    /// copied (no re-encode); anything else is decoded (MP3 with its LAME
    /// gapless trim) and encoded to FLAC.
    Player,
    /// Opus 160 kbps in WebM.
    Opus,
    /// MP3 320 kbps.
    Mp3,
}

impl Profile {
    pub fn parse(s: &str) -> Option<Profile> {
        match s {
            "player" => Some(Profile::Player),
            "opus" => Some(Profile::Opus),
            "mp3" => Some(Profile::Mp3),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Profile::Player => "player",
            Profile::Opus => "opus",
            Profile::Mp3 => "mp3",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Profile::Player => "mp4",
            Profile::Opus => "webm",
            Profile::Mp3 => "mp3",
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Profile::Player => "audio/mp4",
            Profile::Opus => "audio/webm",
            Profile::Mp3 => "audio/mpeg",
        }
    }
}

/// What the source is, as the scanner found it.
#[derive(Debug, Clone)]
pub struct Source {
    pub path: PathBuf,
    pub identity: String,
    /// `flac`, `mp3`, `opus`, `vorbis`, `aac`...
    pub codec: String,
    pub bitrate_kbps: Option<i32>,
}

/// Whether a profile needs ffmpeg for this source, or the original already
/// is what was asked for: an MP3 asked as MP3 (MPEG-1 Layer III cannot
/// exceed 320 kbps, so re-encoding could only lose), an Opus file asked as
/// Opus.
pub fn original_suffices(profile: Profile, src: &Source) -> bool {
    match profile {
        Profile::Player => false,
        Profile::Opus => src.codec == "opus",
        Profile::Mp3 => src.codec == "mp3",
    }
}

/// The ffmpeg arguments that write `profile` of `src` to stdout.
pub fn ffmpeg_args(profile: Profile, src: &Source) -> Vec<String> {
    let mut a: Vec<String> =
        ["-nostdin", "-hide_banner", "-loglevel", "error", "-protocol_whitelist", "file,pipe", "-i"]
            .iter()
            .map(|s| s.to_string())
            .collect();
    a.push(format!("file:{}", src.path.display()));
    a.extend(["-map", "0:a:0", "-map_metadata", "-1", "-vn", "-sn", "-dn"].map(String::from));
    match profile {
        Profile::Player => {
            if src.codec == "flac" {
                a.extend(["-c:a", "copy"].map(String::from));
            } else {
                a.extend(["-c:a", "flac"].map(String::from));
            }
            // FLAC in MP4 is "experimental" in FFmpeg 5.1 (the image's):
            // measured in step 7, it refuses without this.
            a.extend(
                ["-strict", "experimental", "-f", "mp4", "-movflags", "frag_keyframe+empty_moov+default_base_moof"]
                    .map(String::from),
            );
        }
        Profile::Opus => {
            a.extend(["-c:a", "libopus", "-b:a", "160k", "-vbr", "on", "-f", "webm"].map(String::from));
        }
        Profile::Mp3 => {
            a.extend(["-c:a", "libmp3lame", "-b:a", "320k", "-f", "mp3"].map(String::from));
        }
    }
    a.push("pipe:1".into());
    a
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    /// Bytes written so far.
    Running(u64),
    Done,
    Failed,
}

struct Job {
    part: PathBuf,
    state: watch::Receiver<JobState>,
}

/// What a request gets: a finished file, or a running job to follow.
pub enum Output {
    Ready(PathBuf),
    /// The `.part` file (already opened, so a rename cannot race it) and
    /// the job's progress.
    Running(std::fs::File, watch::Receiver<JobState>),
}

pub struct Transcoder {
    pub ffmpeg: String,
    pub cache_dir: PathBuf,
    /// Bytes the stream cache may hold; 0 means no cap.
    pub max_bytes: u64,
    /// Cleared at start when ffmpeg does not run: transcodes then answer
    /// 503 instead of starting a stream that cannot finish.
    pub enabled: std::sync::atomic::AtomicBool,
    permits: Arc<Semaphore>,
    jobs: Mutex<HashMap<PathBuf, Job>>,
}

impl Transcoder {
    pub fn new(ffmpeg: String, cache_dir: PathBuf, max_bytes: u64, parallel: usize) -> Self {
        Self {
            ffmpeg,
            cache_dir,
            max_bytes,
            enabled: std::sync::atomic::AtomicBool::new(true),
            permits: Arc::new(Semaphore::new(parallel.max(1))),
            jobs: Mutex::new(HashMap::new()),
        }
    }

    fn root(&self) -> PathBuf {
        self.cache_dir.join("stream")
    }

    /// `<cache>/stream/<profile>/<xx>/<sha256(identity)>.<ext>`
    pub fn final_path(&self, profile: Profile, identity: &str) -> PathBuf {
        let h: String = Sha256::digest(identity.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        self.root().join(profile.name()).join(&h[..2]).join(format!("{h}.{}", profile.ext()))
    }

    /// Whether ffmpeg runs at all (checked at start; streaming of
    /// transcodes answers 503 without it).
    pub async fn available(&self) -> bool {
        tokio::process::Command::new(&self.ffmpeg)
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok_and(|s| s.success())
    }

    /// The finished file, or the job making it (started if need be).
    pub fn get(self: &Arc<Self>, profile: Profile, src: &Source) -> std::io::Result<Output> {
        let fin = self.final_path(profile, &src.identity);
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(job) = jobs.get(&fin) {
            let file = std::fs::File::open(&job.part)?;
            return Ok(Output::Running(file, job.state.clone()));
        }
        if fin.exists() {
            touch(&fin);
            return Ok(Output::Ready(fin));
        }
        std::fs::create_dir_all(fin.parent().expect("profile dir"))?;
        let part = fin.with_extension(format!("{}.part-{}", profile.ext(), uuid::Uuid::new_v4().simple()));
        let out = std::fs::File::create(&part)?;
        let reader = std::fs::File::open(&part)?;
        let (tx, rx) = watch::channel(JobState::Running(0));
        jobs.insert(fin.clone(), Job { part: part.clone(), state: rx.clone() });
        drop(jobs);
        let me = self.clone();
        let args = ffmpeg_args(profile, src);
        tokio::spawn(async move { me.run(fin, part, out, args, tx).await });
        Ok(Output::Running(reader, rx))
    }

    async fn run(
        self: Arc<Self>,
        fin: PathBuf,
        part: PathBuf,
        out: std::fs::File,
        args: Vec<String>,
        tx: watch::Sender<JobState>,
    ) {
        let ok = async {
            let _permit = self.permits.clone().acquire_owned().await.ok()?;
            let mut child = tokio::process::Command::new(&self.ffmpeg)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|e| tracing::error!(error = %e, ffmpeg = %self.ffmpeg, "ffmpeg did not start"))
                .ok()?;
            let mut stdout = child.stdout.take()?;
            let mut stderr = child.stderr.take()?;
            let errors = tokio::spawn(async move {
                let mut s = String::new();
                let _ = stderr.read_to_string(&mut s).await;
                s
            });
            let mut out = tokio::fs::File::from_std(out);
            let mut buf = vec![0u8; 64 * 1024];
            let mut total = 0u64;
            loop {
                let n = stdout.read(&mut buf).await.ok()?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n]).await.ok()?;
                out.flush().await.ok()?;
                total += n as u64;
                let _ = tx.send(JobState::Running(total));
            }
            let status = child.wait().await.ok()?;
            let err = errors.await.unwrap_or_default();
            if !status.success() || total == 0 {
                tracing::warn!(status = %status, error = %err.chars().take(500).collect::<String>(), "transcode failed");
                return None;
            }
            out.sync_all().await.ok()?;
            Some(())
        }
        .await
        .is_some();

        // Finish under the lock, so a listener either joins the job (and
        // finds the .part) or finds the finished file.
        {
            let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            if ok && std::fs::rename(&part, &fin).is_ok() {
                let _ = tx.send(JobState::Done);
            } else {
                let _ = std::fs::remove_file(&part);
                let _ = tx.send(JobState::Failed);
            }
            jobs.remove(&fin);
        }
        if ok {
            let me = self.clone();
            let keep = fin.clone();
            let _ = tokio::task::spawn_blocking(move || me.evict(&keep)).await;
        }
    }

    /// Drop the least recently used finished files until the cache is
    /// under its cap (`keep`, the file just made, stays).
    pub fn evict(&self, keep: &Path) {
        if self.max_bytes == 0 {
            return;
        }
        let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        let mut stack = vec![self.root()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                let Ok(m) = e.metadata() else { continue };
                if m.is_dir() {
                    stack.push(p);
                } else if !p.to_string_lossy().contains(".part-") {
                    files.push((m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len(), p));
                }
            }
        }
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        if total <= self.max_bytes {
            return;
        }
        files.sort();
        for (_, len, p) in files {
            if total <= self.max_bytes {
                break;
            }
            if p == keep {
                continue;
            }
            if std::fs::remove_file(&p).is_ok() {
                total -= len;
            }
        }
    }
}

/// Mark a cache file used (its mtime is the LRU clock).
fn touch(p: &Path) {
    if let Ok(f) = std::fs::File::options().append(true).open(p) {
        let _ = f.set_modified(SystemTime::now());
    }
}

/// `20G`, `500M`, `0` (no cap).
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let (num, mult) = match s.char_indices().last()? {
        (i, 'G' | 'g') => (&s[..i], 1u64 << 30),
        (i, 'M' | 'm') => (&s[..i], 1u64 << 20),
        _ => (s, 1),
    };
    num.trim().parse::<u64>().ok()?.checked_mul(mult)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(codec: &str, kbps: Option<i32>) -> Source {
        Source {
            path: "/music/a b/-c.flac".into(),
            identity: "flac-md5:00".into(),
            codec: codec.into(),
            bitrate_kbps: kbps,
        }
    }

    #[test]
    fn arguments_are_a_list_with_a_file_url() {
        let a = ffmpeg_args(Profile::Player, &src("flac", None));
        let i = a.iter().position(|x| x == "-i").unwrap();
        assert_eq!(a[i + 1], "file:/music/a b/-c.flac", "a path starting with - is still an input");
        assert!(a.windows(2).any(|w| w == ["-c:a", "copy"]));
        assert!(a.windows(2).any(|w| w == ["-protocol_whitelist", "file,pipe"]));
        assert_eq!(a.last().unwrap(), "pipe:1");
        let a = ffmpeg_args(Profile::Player, &src("mp3", Some(320)));
        assert!(a.windows(2).any(|w| w == ["-c:a", "flac"]));
        assert!(ffmpeg_args(Profile::Opus, &src("flac", None)).windows(2).any(|w| w == ["-c:a", "libopus"]));
    }

    #[test]
    fn originals_that_already_fit() {
        assert!(original_suffices(Profile::Mp3, &src("mp3", Some(320))));
        assert!(original_suffices(Profile::Mp3, &src("mp3", Some(324))), "lofty's estimate runs a little high");
        assert!(!original_suffices(Profile::Mp3, &src("flac", None)));
        assert!(original_suffices(Profile::Opus, &src("opus", Some(128))));
        assert!(!original_suffices(Profile::Player, &src("flac", None)));
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("20G"), Some(20 << 30));
        assert_eq!(parse_size("500m"), Some(500 << 20));
        assert_eq!(parse_size("0"), Some(0));
        assert_eq!(parse_size("12345"), Some(12345));
        assert_eq!(parse_size("lots"), None);
        assert_eq!(parse_size(""), None);
    }

    #[test]
    fn cache_paths_hash_the_identity() {
        let t = Transcoder::new("ffmpeg".into(), "/cache".into(), 0, 1);
        let p = t.final_path(Profile::Opus, "audio-sha256:abc/../../etc");
        assert!(p.starts_with("/cache/stream/opus/"));
        assert_eq!(p.extension().unwrap(), "webm");
        assert!(!p.to_string_lossy().contains(".."));
    }
}
