//! Settings, Devices (decision 61): enter the code a phone shows, see
//! which device asks, approve it under a name or refuse; rename and
//! remove paired devices. Wrong codes are throttled per account and per
//! address (the login budgets' numbers).

use std::time::Instant;

use askama::Template;
use axum::extract::{Form, Path, Query, State};
use axum::http::{Extensions, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::session::WebUser;
use super::{Nav, client_addr, internal, render_status};
use crate::AppState;
use crate::devices::{self, DeviceError, Listed, Waiting};
use crate::throttle::{PER_ACCOUNT, PER_ADDRESS};

#[derive(Template)]
#[template(path = "devices.html")]
struct DevicesPage {
    nav: Option<Nav>,
    notice: Option<&'static str>,
    error: Option<String>,
    devices: Vec<Listed>,
    /// The code field's value (from a QR link or a refused try).
    typed: String,
    /// A code was entered: the device to approve or refuse.
    waiting: Option<Waiting>,
}

async fn view(
    st: &AppState,
    me: &WebUser,
    status: StatusCode,
    notice: Option<&'static str>,
    error: Option<String>,
    typed: String,
    waiting: Option<Waiting>,
) -> Response {
    match devices::list(&st.pool, me.user.id).await {
        Ok(devices) => super::no_store(render_status(
            status,
            &DevicesPage { nav: Nav::of(&me.user), notice, error, devices, typed, waiting },
        )),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize, Default)]
pub struct PageQuery {
    done: Option<String>,
    code: Option<String>,
}

pub async fn page(State(st): State<AppState>, me: WebUser, Query(q): Query<PageQuery>) -> Response {
    let notice = match q.done.as_deref() {
        Some("approved") => Some("Approved. The phone signs in by itself within a few seconds."),
        Some("refused") => Some("Refused. The phone was told."),
        Some("renamed") => Some("Renamed."),
        Some("removed") => Some("Removed. That device can no longer reach your music."),
        _ => None,
    };
    // A code in the link (a QR code on the phone) is only filled in: the
    // person still presses the button.
    let typed = q.code.filter(|c| c.len() <= 16).unwrap_or_default();
    view(&st, &me, StatusCode::OK, notice, None, typed, None).await
}

/// Throttle keys for wrong codes: the account and the address.
fn keys(st: &AppState, me: &WebUser, headers: &HeaderMap, ext: &Extensions) -> (String, String) {
    (format!("pair-code-user:{}", me.user.id), format!("pair-code-addr:{}", client_addr(st, headers, ext)))
}

fn blocked(st: &AppState, keys: &(String, String), now: Instant) -> bool {
    st.throttle.blocked(&keys.0, PER_ACCOUNT, now) || st.throttle.blocked(&keys.1, PER_ADDRESS, now)
}

const TOO_MANY: &str = "Too many wrong codes. Wait a quarter of an hour, then try again.";

#[derive(Deserialize)]
pub struct CodeForm {
    code: String,
}

/// A code typed: show the device that asks, or say there is none.
pub async fn enter(
    State(st): State<AppState>,
    me: WebUser,
    headers: HeaderMap,
    ext: Extensions,
    Form(f): Form<CodeForm>,
) -> Response {
    let k = keys(&st, &me, &headers, &ext);
    let now = Instant::now();
    let typed: String = f.code.chars().take(16).collect();
    if blocked(&st, &k, now) {
        return view(&st, &me, StatusCode::TOO_MANY_REQUESTS, None, Some(TOO_MANY.into()), typed, None).await;
    }
    match devices::waiting(&st.pool, &f.code).await {
        Ok(Some(w)) => view(&st, &me, StatusCode::OK, None, None, String::new(), Some(w)).await,
        Ok(None) => {
            st.throttle.fail(&k.0, now);
            st.throttle.fail(&k.1, now);
            let msg = DeviceError::NoSuchCode.to_string();
            view(&st, &me, StatusCode::UNPROCESSABLE_ENTITY, None, Some(msg), typed, None).await
        }
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
pub struct AnswerForm {
    code: String,
    #[serde(default)]
    name: String,
    answer: String,
}

/// Approve under a name, or refuse. The code travels again (not an id),
/// so only someone who saw it can answer.
pub async fn answer(
    State(st): State<AppState>,
    me: WebUser,
    headers: HeaderMap,
    ext: Extensions,
    Form(f): Form<AnswerForm>,
) -> Response {
    let k = keys(&st, &me, &headers, &ext);
    let now = Instant::now();
    if blocked(&st, &k, now) {
        return view(&st, &me, StatusCode::TOO_MANY_REQUESTS, None, Some(TOO_MANY.into()), String::new(), None).await;
    }
    let approve = match f.answer.as_str() {
        "approve" => true,
        "refuse" => false,
        _ => return view(&st, &me, StatusCode::UNPROCESSABLE_ENTITY, None, None, String::new(), None).await,
    };
    match devices::answer(&st.pool, me.user.id, &f.code, approve, &f.name).await {
        Ok(()) => {
            Redirect::to(if approve { "/settings/devices?done=approved" } else { "/settings/devices?done=refused" })
                .into_response()
        }
        Err(DeviceError::Db(e)) => internal(e),
        Err(e @ DeviceError::BadName) => {
            // Ask again with the same device shown.
            let w = devices::waiting(&st.pool, &f.code).await.ok().flatten();
            view(&st, &me, StatusCode::UNPROCESSABLE_ENTITY, None, Some(e.to_string()), String::new(), w).await
        }
        Err(e) => {
            st.throttle.fail(&k.0, now);
            st.throttle.fail(&k.1, now);
            view(&st, &me, StatusCode::UNPROCESSABLE_ENTITY, None, Some(e.to_string()), String::new(), None).await
        }
    }
}

#[derive(Deserialize)]
pub struct RenameForm {
    name: String,
}

pub async fn rename(
    State(st): State<AppState>,
    me: WebUser,
    Path(id): Path<i64>,
    Form(f): Form<RenameForm>,
) -> Response {
    match devices::rename(&st.pool, me.user.id, id, &f.name).await {
        Ok(()) => Redirect::to("/settings/devices?done=renamed").into_response(),
        Err(DeviceError::Db(e)) => internal(e),
        Err(DeviceError::NotFound) => {
            super::error_page(StatusCode::NOT_FOUND, Nav::of(&me.user), "Not here", "No such device.")
        }
        Err(e) => {
            view(&st, &me, StatusCode::UNPROCESSABLE_ENTITY, None, Some(e.to_string()), String::new(), None).await
        }
    }
}

pub async fn revoke(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>) -> Response {
    match devices::revoke(&st.pool, me.user.id, id).await {
        Ok(()) => Redirect::to("/settings/devices?done=removed").into_response(),
        Err(DeviceError::Db(e)) => internal(e),
        Err(_) => super::error_page(StatusCode::NOT_FOUND, Nav::of(&me.user), "Not here", "No such device."),
    }
}
