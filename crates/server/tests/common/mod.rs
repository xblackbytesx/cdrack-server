//! Shared harness: a fresh database per test (dropped at the end) and the
//! real router.
#![allow(dead_code)]

pub mod audio;
pub mod web;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use cdrack_server::{AppState, MIGRATOR, router};
use http_body_util::BodyExt as _;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt as _;
use uuid::Uuid;

pub struct Db {
    pub pool: PgPool,
    admin: PgPool,
    pub name: String,
}

impl Db {
    /// None (and a SKIP line) when `CDRACK_TEST_DATABASE_URL` is unset.
    pub async fn new() -> Option<Db> {
        let Ok(base) = std::env::var("CDRACK_TEST_DATABASE_URL") else {
            eprintln!("SKIP: CDRACK_TEST_DATABASE_URL unset");
            return None;
        };
        let admin = PgPoolOptions::new().max_connections(1).connect(&base).await.unwrap();
        let name = format!("cdrack_test_{}", Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE DATABASE {name}")).execute(&admin).await.unwrap();
        let url = format!("{}/{name}", base.rsplit_once('/').unwrap().0);
        let pool = cdrack_server::connect(&url, 8).await.unwrap();
        MIGRATOR.run(&pool).await.unwrap();
        Some(Db { pool, admin, name })
    }

    pub fn state(&self) -> AppState {
        let cache = std::env::temp_dir().join(format!("cdrack-test-cache-{}", self.name));
        std::fs::create_dir_all(&cache).unwrap();
        let ffmpeg = std::env::var("CDRACK_FFMPEG").unwrap_or_else(|_| "ffmpeg".into());
        AppState {
            cookie_secure: false,
            transcoder: std::sync::Arc::new(cdrack_server::transcode::Transcoder::new(ffmpeg, cache.clone(), 0, 2)),
            ..AppState::new(self.pool.clone(), cdrack_server::scan::Settings { cache_dir: cache, workers: 2 })
        }
    }

    pub fn app(&self) -> Router {
        router(self.state())
    }

    /// Drop the database. Call at the end of every test.
    pub async fn drop(self) {
        self.pool.close().await;
        sqlx::query(&format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name)).execute(&self.admin).await.unwrap();
    }
}

/// One GET with a device's bearer token (`/api/v1`): status and body.
pub async fn get_bearer(app: &Router, path: &str, token: &str) -> (StatusCode, String) {
    let req = Request::get(path)
        .header("host", "music.test")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

/// One GET through the router: status and body as text.
pub async fn get(app: &Router, path: &str) -> (StatusCode, String) {
    let res = app.clone().oneshot(Request::get(path).body(Body::empty()).unwrap()).await.unwrap();
    let status = res.status();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}
