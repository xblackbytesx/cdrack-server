//! CDRack server library: the router and stores, split from `main` so
//! integration tests drive the real app.

pub mod accounts;
pub mod art;
pub mod browse;
pub mod changesets;
pub mod cli;
pub mod config;
pub mod cover_files;
pub mod devices;
pub mod editor;
pub mod friends;
pub mod issues;
pub mod jobs;
pub mod lastfm;
pub mod libraries;
pub mod likes;
pub mod listens;
pub mod loudness;
pub mod lyric_files;
pub mod lyrics;
pub mod musicbrainz;
pub mod playlists;
pub mod probe;
pub mod recommend;
pub mod report;
pub mod scan;
pub mod smart;
pub mod stats;
pub mod sync;
pub mod throttle;
pub mod transcode;
pub mod walk;
pub mod web;
pub mod wrapped;
pub mod wrapped_image;
pub mod write;
pub mod writeback;

use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use sqlx::PgPool;
use tower_http::compression::CompressionLayer;
use tower_http::trace::TraceLayer;

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The connection pool. Statements are prepared once per connection, and
/// after five runs Postgres may switch to a generic plan that cannot see
/// how selective a bound search or filter is (a full scan where an index
/// would do). Planning is cheap here; custom plans always.
pub async fn connect(url: &str, max_connections: u32) -> sqlx::Result<PgPool> {
    use sqlx::Executor as _;
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(max_connections)
        .after_connect(|conn, _| {
            Box::pin(async move {
                conn.execute("SET plan_cache_mode = force_custom_plan").await?;
                Ok(())
            })
        })
        .connect(url)
        .await
}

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
    /// Album filter choices, until the next finished scan.
    pub facets: Arc<browse::FacetCache>,
    /// Player stream and transcodes, with their cache.
    pub transcoder: Arc<transcode::Transcoder>,
    /// `CDRACK_ALLOW_FILE_WRITES`: the write-back action may run (decision 4).
    pub allow_file_writes: bool,
    /// Wakes the background job runners (none run without `spawn`).
    pub jobs: Arc<jobs::Runner>,
    /// `CDRACK_JOB_WORKERS` above 0: runners measure in the background.
    pub jobs_on: bool,
    /// Last.fm, when the operator set it up (decision 48).
    pub lastfm: Option<Arc<lastfm::Lastfm>>,
    /// `CDRACK_TIMEZONE`: days and hours on the stats dashboard.
    pub timezone: Arc<str>,
    /// LRCLIB, when the operator turned lookups on (`CDRACK_LRCLIB`).
    pub lrclib: Option<Arc<lyrics::Lrclib>>,
    /// MusicBrainz, when the operator turned artist matching on.
    pub musicbrainz: Option<Arc<musicbrainz::MusicBrainz>>,
    /// `CDRACK_RECOMMENDATIONS`: similar artists are fetched (decision 97).
    pub recommendations: bool,
}

impl AppState {
    pub fn new(pool: PgPool, scan: scan::Settings) -> Self {
        let transcoder = Arc::new(transcode::Transcoder::new("ffmpeg".into(), scan.cache_dir.clone(), 20 << 30, 2));
        Self {
            pool,
            cookie_secure: true,
            behind_proxy: false,
            throttle: Arc::default(),
            scan,
            facets: Arc::default(),
            transcoder,
            allow_file_writes: false,
            jobs: Arc::default(),
            jobs_on: false,
            lastfm: None,
            timezone: Arc::from("UTC"),
            lrclib: None,
            recommendations: false,
            musicbrainz: None,
        }
    }
}

pub fn router(state: AppState) -> Router {
    // Pages are compressed; audio and images never are (they are
    // compressed already, and ranges must stay byte-exact).
    Router::new()
        .route("/healthz", get(healthz))
        .merge(web::routes(&state).layer(CompressionLayer::new()))
        .merge(web::v1::routes().layer(CompressionLayer::new()))
        .merge(web::v1::media_routes())
        .merge(web::media_routes(&state))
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
