//! Sign-in, sign-out, the home page and the passphrase setting.

use std::time::Instant;

use askama::Template;
use axum::extract::{Form, State};
use axum::http::header::{LOCATION, SET_COOKIE};
use axum::http::{Extensions, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::session::{self, WebUser};
use super::{Nav, client_addr, internal, render, render_status};
use crate::throttle::{PER_ACCOUNT, PER_ADDRESS};
use crate::{AppState, accounts, libraries};

#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage {
    nav: Option<Nav>,
    name: String,
    error: Option<String>,
}

pub async fn login_page(user: Option<WebUser>) -> Response {
    if user.is_some() {
        return Redirect::to("/").into_response();
    }
    render(&LoginPage { nav: None, name: String::new(), error: None })
}

#[derive(Deserialize)]
pub struct LoginForm {
    name: String,
    passphrase: String,
}

pub async fn login(
    State(st): State<AppState>,
    headers: HeaderMap,
    ext: Extensions,
    Form(f): Form<LoginForm>,
) -> Response {
    let now = Instant::now();
    let addr_key = format!("addr:{}", client_addr(&st, &headers, &ext));
    let acct_key = format!("acct:{}", f.name.trim().to_ascii_lowercase());
    let refuse = |status: StatusCode, msg: &str| {
        render_status(status, &LoginPage { nav: None, name: f.name.trim().to_string(), error: Some(msg.into()) })
    };
    if st.throttle.blocked(&addr_key, PER_ADDRESS, now) || st.throttle.blocked(&acct_key, PER_ACCOUNT, now) {
        return refuse(StatusCode::TOO_MANY_REQUESTS, "Too many attempts. Wait a quarter of an hour and try again.");
    }
    match accounts::check_login(&st.pool, &f.name, &f.passphrase).await {
        Ok(Some(user)) => {
            st.throttle.clear(&acct_key);
            match accounts::start_session(&st.pool, user.id).await {
                Ok(token) => (
                    StatusCode::SEE_OTHER,
                    [(SET_COOKIE, session::session_cookie(&token, st.cookie_secure)), (LOCATION, "/".to_string())],
                )
                    .into_response(),
                Err(e) => internal(e),
            }
        }
        Ok(None) => {
            st.throttle.fail(&addr_key, now);
            st.throttle.fail(&acct_key, now);
            refuse(StatusCode::UNAUTHORIZED, "That name and passphrase do not match.")
        }
        Err(e) => internal(e),
    }
}

pub async fn logout(State(st): State<AppState>, user: Option<WebUser>) -> Response {
    if let Some(u) = user
        && let Err(e) = accounts::end_session(&st.pool, &u.token).await
    {
        return internal(e);
    }
    (StatusCode::SEE_OTHER, [(SET_COOKIE, session::clear_cookie(st.cookie_secure)), (LOCATION, "/login".to_string())])
        .into_response()
}

#[derive(Template)]
#[template(path = "home.html")]
struct HomePage {
    nav: Option<Nav>,
    libraries: Vec<libraries::Summary>,
}

pub async fn home(State(st): State<AppState>, me: WebUser) -> Response {
    match libraries::list_readable(&st.pool, me.user.id).await {
        Ok(libraries) => render(&HomePage { nav: Nav::of(&me.user), libraries }),
        Err(e) => internal(e),
    }
}

#[derive(Template)]
#[template(path = "settings.html")]
struct SettingsPage {
    nav: Option<Nav>,
    name: String,
    error: Option<String>,
    done: bool,
}

pub async fn settings_page(me: WebUser) -> Response {
    render(&SettingsPage { nav: Nav::of(&me.user), name: me.user.name.clone(), error: None, done: false })
}

#[derive(Deserialize)]
pub struct PassphraseForm {
    current: String,
    new: String,
    confirm: String,
}

pub async fn change_passphrase(State(st): State<AppState>, me: WebUser, Form(f): Form<PassphraseForm>) -> Response {
    let page = |error: Option<String>, done: bool| SettingsPage {
        nav: Nav::of(&me.user),
        name: me.user.name.clone(),
        error,
        done,
    };
    match accounts::change_passphrase(&st.pool, me.user.id, &me.token, &f.current, &f.new, &f.confirm).await {
        Ok(()) => render(&page(None, true)),
        Err(accounts::AccountError::Db(e)) => internal(e),
        Err(e) => render_status(StatusCode::UNPROCESSABLE_ENTITY, &page(Some(e.to_string()), false)),
    }
}
