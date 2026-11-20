use std::path::{Path, PathBuf};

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
}

impl Config {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            database_url: var("DATABASE_URL").context("DATABASE_URL is required")?,
            bind: var("CDRACK_BIND").unwrap_or_else(|| "0.0.0.0:8080".into()),
            cache_dir: var("CDRACK_CACHE_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/cache")),
            allow_file_writes: switch("CDRACK_ALLOW_FILE_WRITES", var("CDRACK_ALLOW_FILE_WRITES").as_deref(), false)?,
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
    fn cache_dir_must_exist_and_take_a_write() {
        let dir = std::env::temp_dir().join(format!("cdrack-cache-test-{}", uuid::Uuid::new_v4().simple()));
        assert!(check_cache_dir(&dir).is_err());
        std::fs::create_dir(&dir).unwrap();
        check_cache_dir(&dir).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "the probe file is removed");
        std::fs::remove_dir(&dir).unwrap();
    }
}
