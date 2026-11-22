//! `/api/v1`, the phone's API (decisions 60 and 61). Authenticated by a
//! device's bearer token only: cookies are never read here, so the
//! Origin check of the pages (decision 30) does not apply (a token is not
//! sent by a browser on its own). Answers are JSON, refusals
//! `cdrack_core::api::ApiError`. Types live in `cdrack_core::api`;
//! `docs/api-v1.md` describes them.

use std::time::Instant;

use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequestParts, Request, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, WWW_AUTHENTICATE};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use cdrack_core::api::{ApiError, PairingRequest, PollRequest};

use crate::AppState;
use crate::devices::{self, DeviceError, DeviceUser};

/// Codes a client address may ask for per throttle window (15 minutes).
pub const PAIRINGS_PER_ADDRESS: u32 = 10;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/pairings", post(start_pairing))
        .route("/api/v1/pairings/poll", post(poll))
        .route("/api/v1/me", get(me))
        .route("/api/v1/me/unpair", post(unpair))
        .route("/api/v1/{*rest}", axum::routing::any(no_such))
        .layer(axum::extract::DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn(headers))
}

/// Nothing here is cached or sniffed.
async fn headers(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("x-robots-tag", HeaderValue::from_static("noindex, nofollow"));
    resp
}

pub fn refuse(status: StatusCode, error: &str, message: &str) -> Response {
    (status, Json(ApiError { error: error.into(), message: message.into() })).into_response()
}

fn fail(e: impl std::fmt::Display) -> Response {
    tracing::error!(error = %e, "api v1");
    refuse(StatusCode::INTERNAL_SERVER_ERROR, "internal", "Something went wrong. Try again in a moment.")
}

fn bad_json(e: JsonRejection) -> Response {
    refuse(StatusCode::BAD_REQUEST, "bad_request", &e.body_text())
}

async fn no_such() -> Response {
    refuse(StatusCode::NOT_FOUND, "not_found", "There is no such API call.")
}

/// A request with a device's token. Anything else is 401.
pub struct Device(pub DeviceUser);

pub struct Unauthorized;

impl IntoResponse for Unauthorized {
    fn into_response(self) -> Response {
        let mut r = refuse(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "This device is not paired, or was removed. Pair it again.",
        );
        r.headers_mut().insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        r
    }
}

impl FromRequestParts<AppState> for Device {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, Self::Rejection> {
        let token = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
            .ok_or_else(|| Unauthorized.into_response())?;
        match devices::authenticate(&st.pool, token).await {
            Ok(Some(d)) => Ok(Device(d)),
            Ok(None) => Err(Unauthorized.into_response()),
            Err(e) => Err(fail(e)),
        }
    }
}

async fn start_pairing(State(st): State<AppState>, req: axum::extract::Request) -> Response {
    let (parts, body) = req.into_parts();
    let addr = format!("pair-ask:{}", super::client_addr(&st, &parts.headers, &parts.extensions));
    let now = Instant::now();
    if st.throttle.blocked(&addr, PAIRINGS_PER_ADDRESS, now) {
        return refuse(StatusCode::TOO_MANY_REQUESTS, "throttled", "Too many codes asked for. Try again later.");
    }
    let req = axum::extract::Request::from_parts(parts, body);
    let f: PairingRequest =
        match <Json<PairingRequest> as axum::extract::FromRequest<AppState>>::from_request(req, &st).await {
            Ok(Json(f)) => f,
            Err(e) => return bad_json(e),
        };
    // Every code asked for counts, not only failures.
    st.throttle.fail(&addr, now);
    match devices::start(&st.pool, &f.device_name).await {
        Ok(started) => (StatusCode::CREATED, Json(started)).into_response(),
        Err(e @ DeviceError::BadName) => refuse(StatusCode::UNPROCESSABLE_ENTITY, "bad_name", &e.to_string()),
        Err(e) => fail(e),
    }
}

async fn poll(State(st): State<AppState>, body: Result<Json<PollRequest>, JsonRejection>) -> Response {
    let Json(f) = match body {
        Ok(b) => b,
        Err(e) => return bad_json(e),
    };
    match devices::poll(&st.pool, &f.poll).await {
        Ok(answer) => Json(answer).into_response(),
        Err(e) => fail(e),
    }
}

async fn me(Device(d): Device) -> Response {
    Json(d.me()).into_response()
}

/// The phone forgets the server: its device goes, as if revoked.
async fn unpair(State(st): State<AppState>, Device(d): Device) -> Response {
    match devices::revoke(&st.pool, d.user.id, d.device.id).await {
        Ok(()) | Err(DeviceError::NotFound) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => fail(e),
    }
}
