use std::io::IsTerminal;

use anyhow::{Result, bail};
use cdrack_server::config::{self, Config};
use cdrack_server::{AppState, MIGRATOR, router};
use sqlx::postgres::PgPoolOptions;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        // Color codes only on a terminal: in a container they would land in
        // the log and break parsers.
        .with_ansi(std::io::stdout().is_terminal())
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();
    let cfg = Config::from_env()?;
    let pool = PgPoolOptions::new().max_connections(10).connect(&cfg.database_url).await?;
    MIGRATOR.run(&pool).await?;

    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] | ["serve"] => {
            config::check_cache_dir(&cfg.cache_dir)?;
            tracing::info!(
                cache_dir = %cfg.cache_dir.display(),
                "writing to library files is {}",
                if cfg.allow_file_writes { "allowed (CDRACK_ALLOW_FILE_WRITES)" } else { "off" }
            );
            let app = router(AppState::new(pool));
            let listener = tokio::net::TcpListener::bind(&cfg.bind).await?;
            tracing::info!(bind = %cfg.bind, "listening");
            axum::serve(listener, app).with_graceful_shutdown(shutdown()).await?;
        }
        other => bail!("unknown command {other:?}; commands: serve"),
    }
    Ok(())
}

/// SIGTERM (`docker compose down`) or Ctrl-C. Without SIGTERM the server,
/// PID 1 in its container, would ignore the stop and be killed after the
/// grace period.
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
