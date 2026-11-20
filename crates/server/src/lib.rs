//! CDRack server library: the router and stores, split from `main` so
//! integration tests drive the real app.

pub mod accounts;
pub mod art;
pub mod cli;
pub mod config;
pub mod libraries;
pub mod probe;
pub mod report;
pub mod scan;
pub mod throttle;
pub mod walk;
pub mod web;

use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use sqlx::PgPool;
use tower_http::compression::CompressionLayer;
use tower_http::trace::TraceLayer;

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    /// `Secure` on the session cookie (`CDRACK_COOKIE_SECURE`).
    pub cookie_secure: bool,
    /// `CDRACK_BEHIND_PROXY`.
    pub behind_proxy: bool,
    /// Login failures per client address and per account.
    pub throttle: Arc<throttle::Throttle>,
    /// For scans started from the admin pages.
    pub scan: scan::Settings,
}

impl AppState {
    pub fn new(pool: PgPool, scan: scan::Settings) -> Self {
        Self { pool, cookie_secure: true, behind_proxy: false, throttle: Arc::default(), scan }
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .merge(web::routes(&state))
        .layer(CompressionLayer::new())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// `ok` when the database answers; `503` otherwise, so the container
/// healthcheck and Traefik see a real outage. The error itself goes to the
/// log, never to the client.
async fn healthz(State(st): State<AppState>) -> Result<&'static str, StatusCode> {
    match sqlx::query("SELECT 1").execute(&st.pool).await {
        Ok(_) => Ok("ok"),
        Err(e) => {
            tracing::warn!(error = %e, "healthz: database unreachable");
            Err(StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}
