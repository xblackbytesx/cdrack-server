//! Browser sessions: an `HttpOnly`, `SameSite=Strict` cookie (`Secure`
//! unless `CDRACK_COOKIE_SECURE=off`) holding 256 random bits that the
//! store keeps only as SHA-256.

use axum::extract::FromRequestParts;
use axum::http::StatusCode;
use axum::http::header::COOKIE;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Redirect, Response};

use crate::AppState;
use crate::accounts::{self, SESSION_DAYS, User};

pub const COOKIE_NAME: &str = "cdrack_session";

pub fn session_cookie(token: &str, secure: bool) -> String {
    format!(
        "{COOKIE_NAME}={token}; Path=/; Max-Age={}; HttpOnly; SameSite=Strict{}",
        SESSION_DAYS * 86_400,
        if secure { "; Secure" } else { "" }
    )
}

pub fn clear_cookie(secure: bool) -> String {
    format!("{COOKIE_NAME}=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict{}", if secure { "; Secure" } else { "" })
}

pub fn token(parts: &Parts) -> Option<String> {
    parts
        .headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE_NAME)
        .map(|(_, v)| v.to_string())
        // 32 bytes, base64url without padding.
        .filter(|v| v.len() == 43 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

/// A signed-in user; without a valid session the request goes to `/login`.
#[derive(Debug, Clone)]
pub struct WebUser {
    pub user: User,
    pub token: String,
}

pub struct ToLogin;

impl IntoResponse for ToLogin {
    fn into_response(self) -> Response {
        Redirect::to("/login").into_response()
    }
}

async fn signed_in(parts: &Parts, st: &AppState) -> Option<WebUser> {
    let token = token(parts)?;
    match accounts::session_user(&st.pool, &token).await {
        Ok(Some(user)) => Some(WebUser { user, token }),
        Ok(None) => None,
        Err(e) => {
            tracing::error!(error = %e, "session lookup failed");
            None
        }
    }
}

impl FromRequestParts<AppState> for WebUser {
    type Rejection = ToLogin;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, Self::Rejection> {
        signed_in(parts, st).await.ok_or(ToLogin)
    }
}

impl axum::extract::OptionalFromRequestParts<AppState> for WebUser {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Option<Self>, Self::Rejection> {
        Ok(signed_in(parts, st).await)
    }
}

/// A signed-in admin. Signed out goes to `/login`; anyone else gets 403.
pub struct AdminUser(pub WebUser);

pub enum NotAdmin {
    SignedOut,
    Forbidden(Option<super::Nav>),
}

impl IntoResponse for NotAdmin {
    fn into_response(self) -> Response {
        match self {
            NotAdmin::SignedOut => Redirect::to("/login").into_response(),
            NotAdmin::Forbidden(nav) => {
                super::error_page(StatusCode::FORBIDDEN, nav, "For admins", "This page is for admins.")
            }
        }
    }
}

impl FromRequestParts<AppState> for AdminUser {
    type Rejection = NotAdmin;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, Self::Rejection> {
        let u = signed_in(parts, st).await.ok_or(NotAdmin::SignedOut)?;
        if u.user.is_admin { Ok(AdminUser(u)) } else { Err(NotAdmin::Forbidden(super::Nav::of(&u.user))) }
    }
}
