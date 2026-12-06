use std::io::IsTerminal;
use std::path::Path;

use anyhow::{Result, bail};
use cdrack_server::config::{self, Config};
use cdrack_server::scan::{self, Settings};
use cdrack_server::{AppState, MIGRATOR, cli, report, router};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The report is read by a person: warnings only, whatever RUST_LOG says
    // (debug logging buried it in the tag library's chatter). lofty warns
    // once per FLAC with an ID3v2 tag that it could not write that tag back;
    // CDRack reads it and never asks to write, so lofty speaks at error only
    // unless RUST_LOG names it.
    let filter = if args.first().map(String::as_str) == Some("report") {
        EnvFilter::new("warn,lofty=error")
    } else {
        match std::env::var("RUST_LOG") {
            Ok(v) if v.contains("lofty") => EnvFilter::new(v),
            Ok(v) => EnvFilter::new(v).add_directive("lofty=error".parse()?),
            Err(_) => EnvFilter::new("info,lofty=error"),
        }
    };
    tracing_subscriber::fmt()
        // Color codes only on a terminal: in a container they would land in
        // the log and break parsers.
        .with_ansi(std::io::stdout().is_terminal())
        .with_env_filter(filter)
        .init();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

    // The report needs no database and no configuration.
    if let ["report", folder] = args.as_slice() {
        // Ctrl-C must stop it even as PID 1 in a container, where the kernel
        // ignores a SIGINT nobody handles.
        tokio::spawn(async {
            if tokio::signal::ctrl_c().await.is_ok() {
                eprintln!("stopped");
                std::process::exit(130);
            }
        });
        let folder = Path::new(folder).to_path_buf();
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
        let text = tokio::task::spawn_blocking(move || report::report(&folder, workers)).await??;
        println!("{text}");
        return Ok(());
    }
    if matches!(args.as_slice(), ["help" | "--help" | "-h"]) {
        println!("{}", cli::USAGE);
        return Ok(());
    }

    let cfg = Config::from_env()?;
    let pool = cdrack_server::connect(&cfg.database_url, 10).await?;
    MIGRATOR.run(&pool).await?;
    let settings = Settings { cache_dir: cfg.cache_dir.clone(), workers: cfg.scan_workers };

    match args.as_slice() {
        [] | ["serve"] => {
            config::check_cache_dir(&cfg.cache_dir)?;
            tracing::info!(
                cache_dir = %cfg.cache_dir.display(),
                "writing to library files is {}",
                if cfg.allow_file_writes { "allowed (CDRACK_ALLOW_FILE_WRITES)" } else { "off" }
            );
            if cfg.allow_file_writes {
                let cut = cdrack_server::writeback::recover(&pool).await?;
                if cut > 0 {
                    tracing::warn!(count = cut, "writes cut short by the last shutdown; see the write history");
                }
            }
            let runs = cdrack_server::writeback::finish_interrupted(&pool).await?;
            if runs > 0 {
                tracing::warn!(count = runs, "write runs cut short by the last shutdown; what they wrote stays");
            }
            let stale = scan::mark_interrupted(&pool).await?;
            if stale > 0 {
                tracing::warn!(count = stale, "scans interrupted by the last shutdown; the next scan picks up");
            }
            // ReplayGain: jobs a shutdown cut short go back in the queue;
            // every library's albums that need measuring are queued.
            let back = cdrack_server::jobs::requeue_interrupted(&pool).await?;
            if back > 0 {
                tracing::info!(count = back, "measuring jobs resumed");
            }
            let runner = if cfg.job_workers > 0 {
                let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM libraries").fetch_all(&pool).await?;
                for id in ids {
                    cdrack_server::jobs::enqueue_replay_gain(&pool, id).await?;
                }
                tracing::info!(workers = cfg.job_workers, "ReplayGain measuring on (CDRACK_JOB_WORKERS)");
                cdrack_server::jobs::spawn(pool.clone(), cfg.job_workers, Some(cfg.ffmpeg.clone()))
            } else {
                tracing::info!("ReplayGain measuring off (CDRACK_JOB_WORKERS=0)");
                std::sync::Arc::default()
            };
            // The phone's catalog mirror (decision 59): dirty libraries renumbered.
            cdrack_server::sync::spawn(pool.clone());
            let lrclib = if cfg.lrclib {
                let lr = cdrack_server::lyrics::Lrclib::new(&cfg.lrclib_url, cdrack_server::lyrics::SPACING)?;
                cdrack_server::lyrics::spawn_lrclib(pool.clone(), lr.clone());
                tracing::info!(url = %cfg.lrclib_url, "LRCLIB lyrics lookups on (CDRACK_LRCLIB): artist, title, album and duration are sent out");
                Some(lr)
            } else {
                tracing::info!("LRCLIB lyrics lookups off (CDRACK_LRCLIB)");
                None
            };
            let musicbrainz = if cfg.musicbrainz {
                let mb = cdrack_server::musicbrainz::MusicBrainz::new(
                    &cfg.musicbrainz_url,
                    cdrack_server::musicbrainz::SPACING,
                )?;
                cdrack_server::musicbrainz::spawn(pool.clone(), mb.clone());
                tracing::info!(url = %cfg.musicbrainz_url, "MusicBrainz artist matching on (CDRACK_MUSICBRAINZ): artist names are sent out");
                Some(mb)
            } else {
                tracing::info!("MusicBrainz artist matching off (CDRACK_MUSICBRAINZ)");
                None
            };
            if cfg.recommendations {
                let lb = cdrack_server::recommend::ListenBrainz::new(
                    &cfg.listenbrainz_url,
                    cdrack_server::recommend::SPACING,
                )?;
                cdrack_server::recommend::spawn(pool.clone(), lb);
                tracing::info!(url = %cfg.listenbrainz_url, "recommendations on (CDRACK_RECOMMENDATIONS): matched artists' MusicBrainz ids are sent out");
            } else {
                tracing::info!("recommendations off (CDRACK_RECOMMENDATIONS)");
            }
            match cfg.scan_interval {
                Some(every) => {
                    tracing::info!(every = ?every, "scheduled scans on");
                    let (pool, settings) = (pool.clone(), settings.clone());
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                        loop {
                            if let Err(e) = scan::scan_all(&pool, &settings).await {
                                tracing::warn!(error = %format!("{e:#}"), "scheduled scan failed");
                            }
                            tokio::time::sleep(every).await;
                        }
                    });
                }
                None => tracing::info!("scheduled scans off (CDRACK_SCAN_INTERVAL=off)"),
            }
            let lastfm = match &cfg.lastfm {
                Some(settings) => {
                    let lf = cdrack_server::lastfm::Lastfm::new(settings.clone())?;
                    cdrack_server::lastfm::spawn(pool.clone(), lf.clone());
                    tracing::info!(public_url = %settings.public_url, "Last.fm scrobbling offered (CDRACK_LASTFM_KEY)");
                    Some(lf)
                }
                None => {
                    tracing::info!("Last.fm scrobbling off (no CDRACK_LASTFM_KEY)");
                    None
                }
            };
            let known: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_timezone_names WHERE name = $1)")
                .bind(&cfg.timezone)
                .fetch_one(&pool)
                .await?;
            if !known {
                bail!("CDRACK_TIMEZONE must be a time zone name like Europe/Amsterdam or UTC, not {:?}", cfg.timezone);
            }
            tracing::info!(timezone = %cfg.timezone, "stats days and hours (CDRACK_TIMEZONE)");
            let state = AppState {
                timezone: std::sync::Arc::from(cfg.timezone.as_str()),
                lastfm,
                lrclib,
                musicbrainz,
                recommendations: cfg.recommendations,
                cookie_secure: cfg.cookie_secure,
                behind_proxy: cfg.behind_proxy,
                allow_file_writes: cfg.allow_file_writes,
                jobs: runner,
                jobs_on: cfg.job_workers > 0,
                transcoder: std::sync::Arc::new(cdrack_server::transcode::Transcoder::new(
                    cfg.ffmpeg.clone(),
                    cfg.cache_dir.clone(),
                    cfg.transcode_cache,
                    cfg.transcode_jobs,
                )),
                ..AppState::new(pool.clone(), settings.clone())
            };
            if state.transcoder.available().await {
                tracing::info!(ffmpeg = %cfg.ffmpeg, "ffmpeg found: player stream and transcodes on");
            } else {
                state.transcoder.enabled.store(false, std::sync::atomic::Ordering::Relaxed);
                tracing::warn!(ffmpeg = %cfg.ffmpeg, "ffmpeg not runnable: only original files can be streamed");
            }
            if !cfg.cookie_secure {
                tracing::warn!("CDRACK_COOKIE_SECURE=off: session cookies also travel over plain http");
            }
            let users: i64 = sqlx::query_scalar("SELECT count(*) FROM users").fetch_one(&pool).await?;
            if users == 0 {
                tracing::warn!("no accounts yet; create the first admin with: cdrack-server user add <name> --admin");
            }
            let app = router(state);
            let listener = tokio::net::TcpListener::bind(&cfg.bind).await?;
            tracing::info!(bind = %cfg.bind, "listening");
            axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
                .with_graceful_shutdown(shutdown())
                .await?;
        }
        ["report", ..] => bail!("usage: report <folder>"),
        command => {
            config::check_cache_dir(&cfg.cache_dir)?;
            println!("{}", cli::run(&pool, &settings, command).await?);
        }
    }
    Ok(())
}

/// SIGTERM (`docker compose down`) or Ctrl-C. Without SIGTERM the server,
/// PID 1 in its container, would ignore the stop and be killed after the
/// grace period. A scan cut off here is marked interrupted at the next
/// start; the next scan converges.
async fn shutdown() {
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term => {}
    }
    tracing::info!("shutting down");
}
