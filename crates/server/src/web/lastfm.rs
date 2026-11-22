//! Connecting to Last.fm from Settings (decision 48, phase 3 step 6).
//!
//! Connect is a link, not a form: the CSP's `form-action 'self'` stops a
//! form from redirecting to last.fm, and widening it is not worth a button.
//! The GET only makes a one-use state tied to this account; a forged
//! request makes a state nobody else ever sees.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::session::WebUser;
use super::{Nav, error_page, internal};
use crate::AppState;
use crate::lastfm::{self, CallError};

fn not_offered(me: &WebUser) -> Response {
    error_page(StatusCode::NOT_FOUND, Nav::of(&me.user), "Not here", "This server does not offer Last.fm.")
}

pub async fn connect(State(st): State<AppState>, me: WebUser) -> Response {
    let Some(lf) = &st.lastfm else { return not_offered(&me) };
    let state = match lastfm::new_state(&st.pool, me.user.id).await {
        Ok(s) => s,
        Err(e) => return internal(e),
    };
    match lf.connect_url(&state) {
        Ok(url) => Redirect::to(&url).into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
pub struct Callback {
    state: Option<String>,
    token: Option<String>,
}

pub async fn callback(State(st): State<AppState>, me: WebUser, Query(q): Query<Callback>) -> Response {
    let Some(lf) = &st.lastfm else { return not_offered(&me) };
    let nav = Nav::of(&me.user);
    let (Some(state), Some(token)) = (q.state, q.token) else {
        return error_page(
            StatusCode::BAD_REQUEST,
            nav,
            "Not connected",
            "Last.fm did not send the sign-in back. Connect again from Settings.",
        );
    };
    match lastfm::take_state(&st.pool, me.user.id, &state).await {
        Ok(true) => {}
        Ok(false) => {
            return error_page(
                StatusCode::BAD_REQUEST,
                nav,
                "Not connected",
                "This sign-in was not started from your Settings, or took more than ten minutes. Connect again from Settings.",
            );
        }
        Err(e) => return internal(e),
    }
    match lf.session(&token).await {
        Ok((name, key)) => match lastfm::save(&st.pool, me.user.id, &name, &key).await {
            Ok(()) => Redirect::to("/settings?done=lastfm").into_response(),
            Err(e) => internal(e),
        },
        Err(e @ (CallError::Session(_) | CallError::Other(_))) => error_page(
            StatusCode::BAD_GATEWAY,
            nav,
            "Not connected",
            &format!("Last.fm did not confirm the sign-in ({e}). Connect again from Settings."),
        ),
    }
}

pub async fn disconnect(State(st): State<AppState>, me: WebUser) -> Response {
    match lastfm::disconnect(&st.pool, me.user.id).await {
        Ok(()) => Redirect::to("/settings?done=lastfm-off").into_response(),
        Err(e) => internal(e),
    }
}
