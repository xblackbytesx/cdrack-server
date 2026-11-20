//! Operator commands: the first admin, libraries, scans. Everything here
//! is also in the admin pages except creating the first admin.

use anyhow::{Context, Result, bail};
use sqlx::PgPool;

use crate::scan::{self, Outcome, Settings};
use crate::{accounts, libraries};

pub const USAGE: &str = "\
commands:
  serve                              run the server (default)
  user add <name> [--admin]          create an account; prints its passphrase once
  user reset <name>                  a new passphrase for an account (signs it out)
  user list                          accounts
  library add <name> <folder>...     declare a library and its folders
  library list                       libraries, folders, counts, last scan
  scan [<library>]                   scan one library (name or id) or all
  report <folder>                    structure-only report of a music folder (no database)";

pub async fn run(pool: &PgPool, settings: &Settings, args: &[&str]) -> Result<String> {
    match args {
        ["user", "add", name, rest @ ..] if rest.iter().all(|a| *a == "--admin") => {
            let admin = !rest.is_empty();
            let (u, passphrase) = accounts::create(pool, name, "", admin).await?;
            Ok(format!(
                "{} {}created. Passphrase (shown once): {passphrase}\nSign in and change it under Settings.",
                u.name,
                if admin { "(admin) " } else { "" }
            ))
        }
        ["user", "reset", name] => {
            let u = accounts::by_name(pool, name).await?.with_context(|| format!("no account {name:?}"))?;
            let passphrase = accounts::reset_passphrase(pool, u.id).await?;
            Ok(format!("{}: new passphrase (shown once): {passphrase}; every session of this account ended", u.name))
        }
        ["user", "list"] => {
            let users = accounts::list(pool).await?;
            if users.is_empty() {
                return Ok("no accounts yet; create the first admin with `user add <name> --admin`".into());
            }
            Ok(users
                .into_iter()
                .map(|u| {
                    format!(
                        "{} ({}){}{}, last sign-in {}",
                        u.name,
                        u.display_name,
                        if u.is_admin { ", admin" } else { "" },
                        if u.disabled { ", disabled" } else { "" },
                        u.last_login.unwrap_or_else(|| "never".into())
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }
        ["library", "add", name, folders @ ..] if !folders.is_empty() => {
            let id = libraries::create(pool, &settings.cache_dir, name, folders).await?;
            Ok(format!(
                "library {id} {:?} with {} folder(s); run `scan {id}` or wait for the scheduled scan. \
                 Assign an owner and readers in the admin pages.",
                name.trim(),
                folders.len()
            ))
        }
        ["library", "list"] => library_list(pool).await,
        ["scan"] => {
            scan::scan_all(pool, settings).await?;
            library_list(pool).await
        }
        ["scan", which] => {
            let id = resolve(pool, which).await?;
            match scan::scan_library(pool, id, settings).await? {
                Outcome::Busy => Ok("another scan of this library is running; try again when it is done".into()),
                Outcome::Done(s) => Ok(format!(
                    "scanned: {} files, {} read, {} new, {} retagged, {} moved, {} back, {} missing, \
                     {} unreadable, {} albums",
                    s.files_seen,
                    s.identified,
                    s.new_tracks,
                    s.retagged,
                    s.moved,
                    s.returned,
                    s.went_missing,
                    s.unreadable,
                    s.albums
                )),
            }
        }
        _ => bail!("{USAGE}"),
    }
}

async fn resolve(pool: &PgPool, which: &str) -> Result<i64> {
    let id: Option<i64> = sqlx::query_scalar("SELECT id FROM libraries WHERE name = $1 OR id::text = $1")
        .bind(which)
        .fetch_optional(pool)
        .await?;
    id.with_context(|| format!("no library {which:?}; see `library list`"))
}

async fn library_list(pool: &PgPool) -> Result<String> {
    let libs = libraries::list(pool).await?;
    if libs.is_empty() {
        return Ok("no libraries yet; add one with `library add <name> <folder>`".into());
    }
    Ok(libs
        .into_iter()
        .map(|l| {
            format!(
                "{} {}: {} tracks ({} missing), {} albums, owner {}\n   folders: {}\n   last scan: {}",
                l.id,
                l.name,
                l.tracks,
                l.missing,
                l.albums,
                l.owner.unwrap_or_else(|| "none".into()),
                l.folders.join(", "),
                l.last_scan.unwrap_or_else(|| "never".into())
            )
        })
        .collect::<Vec<_>>()
        .join("\n"))
}
