//! The write-to-files page (phase 2 step 5): readiness, a preview of what
//! goes into which file, Write, the outcome, and the history with undo.

use askama::Template;
use axum::extract::{Form, Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;

use super::session::WebUser;
use super::{Nav, error_page, internal, render, render_status};
use crate::AppState;
use crate::writeback::{self, Batch, Outcome, Pending, Readiness, Scope, WritebackError};

fn failure(me: &WebUser, e: WritebackError) -> Response {
    let nav = Nav::of(&me.user);
    match e {
        WritebackError::NotFound => error_page(StatusCode::NOT_FOUND, nav, "Not here", &e.to_string()),
        WritebackError::Db(e) => internal(e),
        WritebackError::Other(e) => internal(e),
        e => error_page(StatusCode::CONFLICT, nav, "Not possible", &e.to_string()),
    }
}

#[derive(Template)]
#[template(path = "write.html")]
struct WritePage {
    nav: Option<Nav>,
    library: i64,
    name: String,
    scope: String,
    scope_label: String,
    ready: Readiness,
    files: Vec<Pending>,
    writable: usize,
    outcome: Option<Outcome>,
    undo: bool,
    batches: Vec<Batch>,
}

#[derive(Deserialize, Default)]
pub struct ScopeQuery {
    scope: Option<String>,
}

async fn page(
    st: &AppState,
    me: &WebUser,
    library: i64,
    scope: Scope,
    outcome: Option<Outcome>,
    undo: bool,
) -> Result<WritePage, Response> {
    let name =
        crate::issues::owned(&st.pool, me.user.id, library).await.map_err(|_| failure(me, WritebackError::NotFound))?;
    let files = writeback::pending(&st.pool, me.user.id, library, scope).await.map_err(|e| failure(me, e))?;
    let ready = writeback::readiness(&st.pool, st.allow_file_writes, library).await.map_err(|e| failure(me, e))?;
    let batches = writeback::batches(&st.pool, me.user.id, library).await.map_err(|e| failure(me, e))?;
    let scope_label = match scope {
        Scope::All => "Everything not yet in the files".to_string(),
        Scope::Changeset(n) => format!("Changes {n}"),
        Scope::Album(_) => "One album".to_string(),
    };
    Ok(WritePage {
        nav: Nav::of(&me.user),
        library,
        name,
        scope: scope.key(),
        scope_label,
        writable: files.iter().filter(|f| f.refusal.is_none()).count(),
        ready,
        files,
        outcome,
        undo,
        batches,
    })
}

pub async fn show(
    State(st): State<AppState>,
    me: WebUser,
    Path(library): Path<i64>,
    Query(q): Query<ScopeQuery>,
) -> Response {
    let scope = Scope::parse(q.scope.as_deref().unwrap_or("all"));
    match page(&st, &me, library, scope, None, false).await {
        Ok(p) => render(&p),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
pub struct WriteForm {
    scope: String,
}

pub async fn write(
    State(st): State<AppState>,
    me: WebUser,
    Path(library): Path<i64>,
    Form(f): Form<WriteForm>,
) -> Response {
    let scope = Scope::parse(&f.scope);
    let outcome =
        match writeback::write_scope(&st.pool, &st.scan, st.allow_file_writes, me.user.id, library, scope).await {
            Ok(o) => o,
            Err(e) => return failure(&me, e),
        };
    let status = if outcome.stopped.is_some() { StatusCode::CONFLICT } else { StatusCode::OK };
    match page(&st, &me, library, scope, Some(outcome), false).await {
        Ok(p) => render_status(status, &p),
        Err(r) => r,
    }
}

pub async fn undo(State(st): State<AppState>, me: WebUser, Path((library, batch)): Path<(i64, i64)>) -> Response {
    let outcome = match writeback::undo(&st.pool, &st.scan, st.allow_file_writes, me.user.id, library, batch).await {
        Ok(o) => o,
        Err(e) => return failure(&me, e),
    };
    let status = if outcome.stopped.is_some() { StatusCode::CONFLICT } else { StatusCode::OK };
    match page(&st, &me, library, Scope::All, Some(outcome), true).await {
        Ok(p) => render_status(status, &p),
        Err(r) => r,
    }
}
