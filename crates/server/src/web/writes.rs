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
    /// Songs whose lyrics live only in CDRack (decision 87).
    lyric_files: usize,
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
    let lyric_files = crate::lyric_files::pending(&st.pool, library).await.map_err(internal)?.len();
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
        lyric_files,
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

/// "Save lyrics as .lrc files" (decision 87).
pub async fn write_lyrics(State(st): State<AppState>, me: WebUser, Path(library): Path<i64>) -> Response {
    let outcome = match writeback::write_lyrics(&st.pool, &st.scan, st.allow_file_writes, me.user.id, library).await {
        Ok(o) => o,
        Err(e) => return failure(&me, e),
    };
    let status = if outcome.stopped.is_some() { StatusCode::CONFLICT } else { StatusCode::OK };
    match page(&st, &me, library, Scope::All, Some(outcome), false).await {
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

// ---------------------------------------------------------------------------
// The leftover tag cleanup.

/// Picks on the cleanup page: fields where the leftover's value wins, and
/// whether MP3Gain's undo data may go.
fn picks(q: &[(String, String)]) -> (Vec<cdrack_core::overlay::Field>, bool) {
    let take =
        q.iter().filter(|(k, _)| k == "take").filter_map(|(_, v)| cdrack_core::overlay::Field::from_name(v)).collect();
    (take, q.iter().any(|(k, v)| k == "mp3gain" && v == "yes"))
}

/// A field that conflicts somewhere, how often, and whether it is taken.
pub struct ConflictField {
    pub name: &'static str,
    pub label: &'static str,
    pub files: usize,
    pub taken: bool,
}

#[derive(Template)]
#[template(path = "cleanup.html")]
struct CleanupPage {
    nav: Option<Nav>,
    library: i64,
    name: String,
    ready: Readiness,
    files: Vec<writeback::CleanupFile>,
    shown: usize,
    workable: usize,
    copies: usize,
    conflicts: Vec<ConflictField>,
    goes: Vec<(String, usize)>,
    mp3gain_files: usize,
    remove_mp3gain: bool,
    take: Vec<&'static str>,
    outcome: Option<Outcome>,
}

impl CleanupPage {
    fn visible(&self) -> &[writeback::CleanupFile] {
        &self.files[..self.shown]
    }

    fn hidden(&self) -> usize {
        self.files.len() - self.shown
    }
}

const SHOWN: usize = 300;

async fn cleanup_page(
    st: &AppState,
    me: &WebUser,
    library: i64,
    q: &[(String, String)],
    outcome: Option<Outcome>,
) -> Result<CleanupPage, Response> {
    let name =
        crate::issues::owned(&st.pool, me.user.id, library).await.map_err(|_| failure(me, WritebackError::NotFound))?;
    let (take, remove_mp3gain) = picks(q);
    let files = writeback::cleanup_preview(&st.pool, me.user.id, library, &take, remove_mp3gain)
        .await
        .map_err(|e| failure(me, e))?;
    let ready = writeback::readiness(&st.pool, st.allow_file_writes, library).await.map_err(|e| failure(me, e))?;
    let mut conflicts: Vec<ConflictField> = Vec::new();
    let mut goes: Vec<(String, usize)> = Vec::new();
    for f in &files {
        for c in &f.plan.conflicts {
            match conflicts.iter_mut().find(|x| x.name == c.field.name()) {
                Some(x) => x.files += 1,
                None => conflicts.push(ConflictField {
                    name: c.field.name(),
                    label: cdrack_core::editor::label(c.field),
                    files: 1,
                    taken: take.contains(&c.field),
                }),
            }
        }
        for g in &f.plan.goes {
            match goes.iter_mut().find(|x| &x.0 == g) {
                Some(x) => x.1 += 1,
                None => goes.push((g.clone(), 1)),
            }
        }
    }
    goes.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    Ok(CleanupPage {
        nav: Nav::of(&me.user),
        library,
        name,
        shown: files.len().min(SHOWN),
        workable: files.iter().filter(|f| f.refusal.is_none()).count(),
        copies: files.iter().map(|f| f.plan.copies.len()).sum(),
        mp3gain_files: files.iter().filter(|f| f.mp3gain).count(),
        conflicts,
        goes,
        remove_mp3gain,
        take: take.iter().map(|f| f.name()).collect(),
        ready,
        files,
        outcome,
    })
}

pub async fn cleanup_show(
    State(st): State<AppState>,
    me: WebUser,
    Path(library): Path<i64>,
    Query(q): Query<Vec<(String, String)>>,
) -> Response {
    match cleanup_page(&st, &me, library, &q, None).await {
        Ok(p) => render(&p),
        Err(r) => r,
    }
}

pub async fn cleanup(
    State(st): State<AppState>,
    me: WebUser,
    Path(library): Path<i64>,
    Form(f): Form<Vec<(String, String)>>,
) -> Response {
    let (take, remove_mp3gain) = picks(&f);
    let outcome =
        match writeback::clean_up(&st.pool, &st.scan, st.allow_file_writes, me.user.id, library, take, remove_mp3gain)
            .await
        {
            Ok(o) => o,
            Err(e) => return failure(&me, e),
        };
    let status = if outcome.stopped.is_some() { StatusCode::CONFLICT } else { StatusCode::OK };
    match cleanup_page(&st, &me, library, &f, Some(outcome)).await {
        Ok(p) => render_status(status, &p),
        Err(r) => r,
    }
}
