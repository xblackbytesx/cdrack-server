use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

pub struct Config {
    pub database_url: String,
    /// `CDRACK_BIND`, default `0.0.0.0:8080`.
    pub bind: String,
    /// `CDRACK_CACHE_DIR`, default `/cache`: transcodes, thumbnails and every
    /// other derived file (decision 4). Must be writable; never inside a
    /// library root.
    pub cache_dir: PathBuf,
    /// `CDRACK_ALLOW_FILE_WRITES`, default off: the write-back action
    /// (decision 8) is refused unless the operator turns this on and mounts
    /// the library read-write. Declared, never inferred from the mount.
    pub allow_file_writes: bool,
    /// `CDRACK_SCAN_INTERVAL`, default `1h`: how often every library is
    /// scanned (decision 20); `off` leaves scans to the CLI and admin.
    pub scan_interval: Option<Duration>,
    /// `CDRACK_SCAN_WORKERS`, default 4: files read in parallel.
    pub scan_workers: usize,
    /// `CDRACK_COOKIE_SECURE`, default on: the session cookie's `Secure`
    /// flag. Off only for plain http on a LAN, or browsers drop the cookie.
    pub cookie_secure: bool,
    /// `CDRACK_BEHIND_PROXY`, default off: trust the right-most
    /// `X-Forwarded-For` entry as the client (login throttling). Declared,
    /// never guessed: anyone can send the header.
    pub behind_proxy: bool,
    /// `CDRACK_FFMPEG`, default `ffmpeg` (on the PATH, as in the image).
    pub ffmpeg: String,
    /// `CDRACK_TRANSCODE_CACHE`, default `20G`: how much the transcode
    /// cache may hold (`0`: no cap). Least recently used go first.
    pub transcode_cache: u64,
    /// `CDRACK_TRANSCODE_JOBS`, default 2: ffmpeg runs at a time.
    pub transcode_jobs: usize,
    /// `CDRACK_JOB_WORKERS`, default 1: albums measured for ReplayGain at
    /// a time, at the lowest CPU priority (`0`: no measuring).
    pub job_workers: usize,
    /// `CDRACK_LRCLIB`, default off: look up lyrics at LRCLIB for tracks
    /// without their own (sends artist, title, album and duration out).
    pub lrclib: bool,
    /// `CDRACK_LRCLIB_URL`, default `https://lrclib.net`.
    pub lrclib_url: String,
    /// `CDRACK_MUSICBRAINZ`: artist matching at MusicBrainz (off; decision 95).
    pub musicbrainz: bool,
    /// `CDRACK_MUSICBRAINZ_URL`, default `https://musicbrainz.org`.
    pub musicbrainz_url: String,
    /// `CDRACK_RECOMMENDATIONS`: similar artists from ListenBrainz (off;
    /// decision 97). `CDRACK_LISTENBRAINZ_URL`, default
    /// `https://labs.api.listenbrainz.org`.
    pub recommendations: bool,
    pub listenbrainz_url: String,
    /// `CDRACK_LASTFM_KEY` and `CDRACK_LASTFM_SECRET` (both or neither),
    /// with `CDRACK_PUBLIC_URL`: scrobbling offered (decision 48).
    /// `CDRACK_LASTFM_API_URL` and `CDRACK_LASTFM_AUTH_URL` point elsewhere
    /// (a stand-in) and are not needed otherwise.
    pub lastfm: Option<crate::lastfm::Settings>,
    /// `CDRACK_TIMEZONE`, default `UTC`: where days and hours fall for the
    /// stats dashboard (an IANA name like `Europe/Amsterdam`; checked
    /// against the database's list at start).
    pub timezone: String,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            database_url: var("DATABASE_URL").context("DATABASE_URL is required")?,
            bind: var("CDRACK_BIND").unwrap_or_else(|| "0.0.0.0:8080".into()),
            cache_dir: var("CDRACK_CACHE_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/cache")),
            allow_file_writes: switch("CDRACK_ALLOW_FILE_WRITES", var("CDRACK_ALLOW_FILE_WRITES").as_deref(), false)?,
            ffmpeg: var("CDRACK_FFMPEG").unwrap_or_else(|| "ffmpeg".into()),
            transcode_cache: match var("CDRACK_TRANSCODE_CACHE") {
                None => 20 << 30,
                Some(v) => crate::transcode::parse_size(&v)
                    .with_context(|| format!("CDRACK_TRANSCODE_CACHE must be like 20G, 500M or 0, not {v:?}"))?,
            },
            transcode_jobs: match var("CDRACK_TRANSCODE_JOBS") {
                None => 2,
                Some(v) => v
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=32).contains(n))
                    .with_context(|| format!("CDRACK_TRANSCODE_JOBS must be 1 to 32, not {v:?}"))?,
            },
            job_workers: match var("CDRACK_JOB_WORKERS") {
                None => 1,
                Some(v) => v
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n <= 16)
                    .with_context(|| format!("CDRACK_JOB_WORKERS must be 0 to 16, not {v:?}"))?,
            },
            lrclib: switch("CDRACK_LRCLIB", var("CDRACK_LRCLIB").as_deref(), false)?,
            lrclib_url: var("CDRACK_LRCLIB_URL").unwrap_or_else(|| "https://lrclib.net".into()),
            musicbrainz: switch("CDRACK_MUSICBRAINZ", var("CDRACK_MUSICBRAINZ").as_deref(), false)?,
            musicbrainz_url: var("CDRACK_MUSICBRAINZ_URL").unwrap_or_else(|| "https://musicbrainz.org".into()),
            recommendations: switch("CDRACK_RECOMMENDATIONS", var("CDRACK_RECOMMENDATIONS").as_deref(), false)?,
            listenbrainz_url: var("CDRACK_LISTENBRAINZ_URL")
                .unwrap_or_else(|| "https://labs.api.listenbrainz.org".into()),
            timezone: var("CDRACK_TIMEZONE").unwrap_or_else(|| "UTC".into()),
            lastfm: lastfm(
                var("CDRACK_LASTFM_KEY"),
                var("CDRACK_LASTFM_SECRET"),
                var("CDRACK_PUBLIC_URL"),
                var("CDRACK_LASTFM_API_URL"),
                var("CDRACK_LASTFM_AUTH_URL"),
            )?,
            cookie_secure: switch("CDRACK_COOKIE_SECURE", var("CDRACK_COOKIE_SECURE").as_deref(), true)?,
            behind_proxy: switch("CDRACK_BEHIND_PROXY", var("CDRACK_BEHIND_PROXY").as_deref(), false)?,
            scan_interval: interval("CDRACK_SCAN_INTERVAL", var("CDRACK_SCAN_INTERVAL").as_deref().unwrap_or("1h"))?,
            scan_workers: match var("CDRACK_SCAN_WORKERS") {
                None => 4,
                Some(v) => v
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=64).contains(n))
                    .with_context(|| format!("CDRACK_SCAN_WORKERS must be 1 to 64, not {v:?}"))?,
            },
        })
    }
}

/// The cache directory must exist and take a write; checked at start so a
/// wrong mount fails loudly instead of at the first transcode.
pub fn check_cache_dir(dir: &Path) -> Result<()> {
    if !dir.is_dir() {
        bail!("CDRACK_CACHE_DIR {} is not a directory", dir.display());
    }
    let probe = dir.join(format!(".cdrack-write-check-{}", uuid::Uuid::new_v4().simple()));
    std::fs::write(&probe, b"ok").with_context(|| format!("CDRACK_CACHE_DIR {} is not writable", dir.display()))?;
    std::fs::remove_file(&probe)?;
    Ok(())
}

/// `on`/`off` style switches. Anything unrecognized is an error, not a
/// guess: a typo must not silently turn something on or off.
pub fn switch(name: &str, v: Option<&str>, default: bool) -> Result<bool> {
    match v.map(str::to_ascii_lowercase).as_deref() {
        None => Ok(default),
        Some("on" | "true" | "1" | "yes") => Ok(true),
        Some("off" | "false" | "0" | "no") => Ok(false),
        Some(other) => bail!("{name} must be on or off, not {other:?}"),
    }
}

/// `off`, or a number with `s`, `m`, `h` or `d` (`30m`, `6h`). At least a
/// minute.
pub fn interval(name: &str, v: &str) -> Result<Option<Duration>> {
    if v.eq_ignore_ascii_case("off") {
        return Ok(None);
    }
    let (num, unit) = v.split_at(v.len().saturating_sub(1));
    let secs = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => bail!("{name} must be off or like 30m, 6h, 1d, not {v:?}"),
    };
    let n: u64 = num.parse().with_context(|| format!("{name} must be off or like 30m, 6h, 1d, not {v:?}"))?;
    let d = Duration::from_secs(n * secs);
    if d < Duration::from_secs(60) {
        bail!("{name} must be at least a minute");
    }
    Ok(Some(d))
}

/// Last.fm's settings: the key and secret together, and then the public
/// address, declared (a request's Host proves nothing), absolute, without a
/// query.
pub fn lastfm(
    key: Option<String>,
    secret: Option<String>,
    public_url: Option<String>,
    api_url: Option<String>,
    auth_url: Option<String>,
) -> Result<Option<crate::lastfm::Settings>> {
    let (key, secret) = match (key, secret) {
        (None, None) => return Ok(None),
        (Some(k), Some(s)) => (k, s),
        _ => bail!("CDRACK_LASTFM_KEY and CDRACK_LASTFM_SECRET go together: set both, or neither"),
    };
    let Some(public) = public_url else {
        bail!("Last.fm needs CDRACK_PUBLIC_URL, the address people open CDRack at (like https://music.example.org)")
    };
    let parsed = reqwest::Url::parse(&public)
        .ok()
        .filter(|u| {
            matches!(u.scheme(), "https" | "http")
                && u.host().is_some()
                && u.query().is_none()
                && u.fragment().is_none()
        })
        .with_context(|| format!("CDRACK_PUBLIC_URL must be like https://music.example.org, not {public:?}"))?;
    Ok(Some(crate::lastfm::Settings {
        key,
        secret,
        public_url: parsed.as_str().trim_end_matches('/').to_string(),
        api_url: api_url.unwrap_or_else(|| "https://ws.audioscrobbler.com/2.0/".into()),
        auth_url: auth_url.unwrap_or_else(|| "https://www.last.fm/api/auth/".into()),
    }))
}

/// Trimmed; empty means unset.
fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_are_explicit() {
        assert!(switch("X", None, true).unwrap());
        assert!(!switch("X", None, false).unwrap());
        assert!(switch("X", Some("TRUE"), false).unwrap());
        assert!(!switch("X", Some("off"), true).unwrap());
        assert!(switch("X", Some("of"), true).is_err());
    }

    #[test]
    fn intervals() {
        assert_eq!(interval("X", "off").unwrap(), None);
        assert_eq!(interval("X", "30m").unwrap(), Some(Duration::from_secs(1800)));
        assert_eq!(interval("X", "6h").unwrap(), Some(Duration::from_secs(21_600)));
        assert_eq!(interval("X", "1d").unwrap(), Some(Duration::from_secs(86_400)));
        assert!(interval("X", "30s").is_err(), "too often");
        assert!(interval("X", "6").is_err());
        assert!(interval("X", "h").is_err());
        assert!(interval("X", "1w").is_err());
    }

    #[test]
    fn lastfm_needs_both_keys_and_a_public_address() {
        let s = |v: &str| Some(v.to_string());
        assert!(lastfm(None, None, None, None, None).unwrap().is_none());
        assert!(lastfm(s("k"), None, s("https://m.example"), None, None).is_err());
        assert!(lastfm(s("k"), s("s"), None, None, None).is_err());
        assert!(lastfm(s("k"), s("s"), s("music.example"), None, None).is_err(), "no scheme");
        assert!(lastfm(s("k"), s("s"), s("https://m.example/?x=1"), None, None).is_err());
        let l = lastfm(s("k"), s("s"), s("https://m.example/cd/"), None, None).unwrap().unwrap();
        assert_eq!(l.public_url, "https://m.example/cd");
        assert_eq!(l.api_url, "https://ws.audioscrobbler.com/2.0/");
    }

    #[test]
    fn cache_dir_must_exist_and_take_a_write() {
        let dir = std::env::temp_dir().join(format!("cdrack-cache-test-{}", uuid::Uuid::new_v4().simple()));
        assert!(check_cache_dir(&dir).is_err());
        std::fs::create_dir(&dir).unwrap();
        check_cache_dir(&dir).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "the probe file is removed");
        std::fs::remove_dir(&dir).unwrap();
    }
}
