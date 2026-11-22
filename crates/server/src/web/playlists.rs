//! Playlist pages and the "Add to playlist" API (phase 3 step 3).

use askama::Template;
use axum::Json;
use axum::extract::{Form, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::session::WebUser;
use super::{Nav, error_page, internal, render_status};
use crate::playlists::{self, Card, Detail, PlaylistError};
use crate::{AppState, libraries};

async fn libs(st: &AppState, me: &WebUser) -> Result<Vec<i64>, Response> {
    libraries::readable(&st.pool, me.user.id).await.map_err(internal)
}

fn page_error(me: &WebUser, e: PlaylistError) -> Response {
    let nav = Nav::of(&me.user);
    match e {
        PlaylistError::NotFound => error_page(StatusCode::NOT_FOUND, nav, "Not here", &e.to_string()),
        PlaylistError::Db(e) => internal(e),
        e => error_page(StatusCode::FORBIDDEN, nav, "Not possible", &e.to_string()),
    }
}

fn api_error(e: PlaylistError) -> Response {
    let status = match e {
        PlaylistError::NotFound => StatusCode::NOT_FOUND,
        PlaylistError::NotOwner | PlaylistError::ReadOnly => StatusCode::FORBIDDEN,
        PlaylistError::Db(e) => {
            tracing::error!(error = %e, "playlists api");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": "Something went wrong." })))
                .into_response();
        }
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    (status, Json(serde_json::json!({ "error": e.to_string() }))).into_response()
}

// ---------------------------------------------------------------- the API

/// The playlists the user may add to.
pub async fn api_editable(State(st): State<AppState>, me: WebUser) -> Response {
    let libs = match libs(&st, &me).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    match playlists::editable(&st.pool, me.user.id, &libs).await {
        Ok(cards) => Json(
            cards
                .iter()
                .map(|c| serde_json::json!({ "id": c.id, "name": c.name, "tracks": c.tracks, "mine": c.mine, "owner": c.owner }))
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(e) => api_error(e),
    }
}

#[derive(Deserialize)]
pub struct AddBody {
    tracks: Vec<i64>,
    /// With no playlist id: make one with this name first.
    name: Option<String>,
}

async fn add_to(st: &AppState, me: &WebUser, id: Option<i64>, body: AddBody) -> Response {
    let libs = match libs(st, me).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    let id = match id {
        Some(id) => id,
        None => match playlists::create(&st.pool, me.user.id, body.name.as_deref().unwrap_or("")).await {
            Ok(id) => id,
            Err(e) => return api_error(e),
        },
    };
    let tracks: Vec<i64> = body.tracks.into_iter().take(playlists::MAX_ENTRIES as usize).collect();
    match playlists::add(&st.pool, me.user.id, &libs, id, &tracks).await {
        Ok(added) => Json(serde_json::json!({ "playlist": id, "added": added })).into_response(),
        Err(e) => api_error(e),
    }
}

pub async fn api_add(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>, Json(b): Json<AddBody>) -> Response {
    add_to(&st, &me, Some(id), b).await
}

pub async fn api_create(State(st): State<AppState>, me: WebUser, Json(b): Json<AddBody>) -> Response {
    add_to(&st, &me, None, b).await
}

// -------------------------------------------------------------- the pages

#[derive(Template)]
#[template(path = "playlists.html")]
struct ListPage {
    nav: Option<Nav>,
    error: Option<String>,
    mine: Vec<Card>,
    shared: Vec<Card>,
}

pub async fn list(State(st): State<AppState>, me: WebUser) -> Response {
    list_view(&st, &me, None).await
}

async fn list_view(st: &AppState, me: &WebUser, error: Option<String>) -> Response {
    let libs = match libs(st, me).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    let (mine, shared) = match tokio::try_join!(
        playlists::mine(&st.pool, me.user.id, &libs),
        playlists::shared_with(&st.pool, me.user.id, &libs)
    ) {
        Ok(x) => x,
        Err(e) => return page_error(me, e),
    };
    let status = if error.is_some() { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::OK };
    render_status(status, &ListPage { nav: Nav::of(&me.user), error, mine, shared })
}

#[derive(Deserialize)]
pub struct NewForm {
    name: String,
}

pub async fn create(State(st): State<AppState>, me: WebUser, Form(f): Form<NewForm>) -> Response {
    match playlists::create(&st.pool, me.user.id, &f.name).await {
        Ok(id) => Redirect::to(&format!("/playlists/{id}")).into_response(),
        Err(PlaylistError::Db(e)) => internal(e),
        Err(e) => list_view(&st, &me, Some(e.to_string())).await,
    }
}

#[derive(Template)]
#[template(path = "playlist.html")]
struct PlaylistPage {
    nav: Option<Nav>,
    notice: Option<&'static str>,
    error: Option<String>,
    p: Detail,
    length: String,
}

impl PlaylistPage {
    fn ids(&self) -> String {
        self.p.entries.iter().filter(|e| !e.missing).map(|e| e.track_id.to_string()).collect::<Vec<_>>().join(",")
    }

    /// Where entry `i` starts the play order (missing entries are skipped).
    fn play_index(&self, i: &usize) -> usize {
        self.p.entries[..*i].iter().filter(|e| !e.missing).count()
    }

    fn prev(&self, i: &usize) -> Option<i64> {
        i.checked_sub(1).map(|j| self.p.entries[j].entry)
    }

    fn next(&self, i: &usize) -> Option<i64> {
        self.p.entries.get(i + 1).map(|e| e.entry)
    }
}

#[derive(Deserialize, Default)]
pub struct Done {
    done: Option<String>,
}

async fn show_view(
    st: &AppState,
    me: &WebUser,
    id: i64,
    notice: Option<&'static str>,
    error: Option<String>,
) -> Response {
    let libs = match libs(st, me).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    match playlists::detail(&st.pool, me.user.id, &libs, id).await {
        Ok(p) => {
            let length = crate::browse::length(p.duration_ms);
            let status = if error.is_some() { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::OK };
            render_status(status, &PlaylistPage { nav: Nav::of(&me.user), notice, error, p, length })
        }
        Err(e) => page_error(me, e),
    }
}

pub async fn show(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>, Query(d): Query<Done>) -> Response {
    let notice = match d.done.as_deref() {
        Some("saved") => Some("Saved."),
        Some("shared") => Some("Sharing saved."),
        _ => None,
    };
    show_view(&st, &me, id, notice, None).await
}

#[derive(Deserialize)]
pub struct RenameForm {
    name: String,
    description: Option<String>,
}

pub async fn rename(
    State(st): State<AppState>,
    me: WebUser,
    Path(id): Path<i64>,
    Form(f): Form<RenameForm>,
) -> Response {
    match playlists::rename(&st.pool, me.user.id, id, &f.name, f.description.as_deref().unwrap_or("")).await {
        Ok(()) => Redirect::to(&format!("/playlists/{id}?done=saved")).into_response(),
        Err(e @ (PlaylistError::BadName | PlaylistError::BadDescription)) => {
            show_view(&st, &me, id, None, Some(e.to_string())).await
        }
        Err(e) => page_error(&me, e),
    }
}

#[derive(Deserialize)]
pub struct ShareForm {
    scope: String,
    collaborative: Option<String>,
}

pub async fn share(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>, Form(f): Form<ShareForm>) -> Response {
    let collaborative = f.collaborative.as_deref() == Some("on");
    match playlists::share(&st.pool, me.user.id, id, &f.scope, collaborative).await {
        Ok(()) => Redirect::to(&format!("/playlists/{id}?done=shared")).into_response(),
        Err(e @ PlaylistError::BadScope) => show_view(&st, &me, id, None, Some(e.to_string())).await,
        Err(e) => page_error(&me, e),
    }
}

pub async fn delete(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>) -> Response {
    match playlists::delete(&st.pool, me.user.id, id).await {
        Ok(()) => Redirect::to("/playlists").into_response(),
        Err(e) => page_error(&me, e),
    }
}

pub async fn remove(State(st): State<AppState>, me: WebUser, Path((id, entry)): Path<(i64, i64)>) -> Response {
    match playlists::remove(&st.pool, me.user.id, id, entry).await {
        Ok(()) => Redirect::to(&format!("/playlists/{id}")).into_response(),
        Err(e) => page_error(&me, e),
    }
}

#[derive(Deserialize)]
pub struct MoveForm {
    /// The entry whose place this one takes.
    to: i64,
}

/// Move an entry: a form post (the up and down buttons, then back to the
/// page), or the drag in app.js (`HX-Request`-less fetch: answered 204).
pub async fn move_entry(
    State(st): State<AppState>,
    me: WebUser,
    headers: axum::http::HeaderMap,
    Path((id, entry)): Path<(i64, i64)>,
    Form(f): Form<MoveForm>,
) -> Response {
    match playlists::move_entry(&st.pool, me.user.id, id, entry, f.to).await {
        Ok(()) if headers.get("x-cdrack-drag").is_some() => StatusCode::NO_CONTENT.into_response(),
        Ok(()) => Redirect::to(&format!("/playlists/{id}")).into_response(),
        Err(e) => page_error(&me, e),
    }
}
