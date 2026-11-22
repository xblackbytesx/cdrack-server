//! The Friends page (phase 3 step 4): requests by account name, accept,
//! decline, remove.

use askama::Template;
use axum::extract::{Form, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::session::WebUser;
use super::{Nav, internal, render_status};
use crate::AppState;
use crate::friends::{self, FriendError, Friends, Requested};

#[derive(Template)]
#[template(path = "friends.html")]
struct FriendsPage {
    nav: Option<Nav>,
    notice: Option<&'static str>,
    error: Option<String>,
    f: Friends,
}

async fn view(st: &AppState, me: &WebUser, notice: Option<&'static str>, error: Option<String>) -> Response {
    match friends::list(&st.pool, me.user.id).await {
        Ok(f) => {
            let status = if error.is_some() { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::OK };
            // The badge counts requests: after an answer it must be fresh.
            let mut nav = Nav::of(&me.user);
            if let Some(n) = nav.as_mut() {
                n.friend_requests = f.incoming.len() as i64;
            }
            render_status(status, &FriendsPage { nav, notice, error, f })
        }
        Err(e) => internal(e),
    }
}

#[derive(Deserialize, Default)]
pub struct Done {
    done: Option<String>,
}

pub async fn page(State(st): State<AppState>, me: WebUser, Query(d): Query<Done>) -> Response {
    let notice = match d.done.as_deref() {
        Some("sent") => Some("Request sent. They see it under Friends."),
        Some("friends") => Some("They had asked you too: you are friends now."),
        Some("accepted") => Some("You are friends now."),
        Some("removed") => Some("Done."),
        _ => None,
    };
    view(&st, &me, notice, None).await
}

#[derive(Deserialize)]
pub struct RequestForm {
    name: String,
}

pub async fn request(State(st): State<AppState>, me: WebUser, Form(f): Form<RequestForm>) -> Response {
    match friends::request(&st.pool, me.user.id, &f.name).await {
        Ok(Requested::Sent) => Redirect::to("/friends?done=sent").into_response(),
        Ok(Requested::Friends) => Redirect::to("/friends?done=friends").into_response(),
        Err(FriendError::Db(e)) => internal(e),
        Err(e) => view(&st, &me, None, Some(e.to_string())).await,
    }
}

pub async fn accept(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>) -> Response {
    match friends::accept(&st.pool, me.user.id, id).await {
        Ok(()) => Redirect::to("/friends?done=accepted").into_response(),
        Err(FriendError::Db(e)) => internal(e),
        Err(e) => view(&st, &me, None, Some(e.to_string())).await,
    }
}

pub async fn remove(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>) -> Response {
    match friends::remove(&st.pool, me.user.id, id).await {
        Ok(()) => Redirect::to("/friends?done=removed").into_response(),
        Err(FriendError::Db(e)) => internal(e),
        Err(e) => view(&st, &me, None, Some(e.to_string())).await,
    }
}
