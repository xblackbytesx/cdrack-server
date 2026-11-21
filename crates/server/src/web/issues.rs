//! The owner's issues pages (phase 2 step 4): albums to look at, albums
//! side by side, the same audio at several paths, and missing tracks with
//! relink and purge. All through `issues`, which checks ownership.

use askama::Template;
use axum::extract::{Form, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::session::WebUser;
use super::{Nav, error_page, internal, render, render_status};
use crate::AppState;
use crate::issues::{self, Candidate, CompareAlbum, IssueError, Issues, MissingTrack};

fn issue_error(me: &WebUser, e: IssueError) -> Response {
    let nav = Nav::of(&me.user);
    match e {
        IssueError::NotFound => error_page(StatusCode::NOT_FOUND, nav, "Not here", &e.to_string()),
        IssueError::Db(e) => internal(e),
        IssueError::Other(e) => internal(e),
        e => error_page(StatusCode::CONFLICT, nav, "Not possible", &e.to_string()),
    }
}

#[derive(Deserialize, Default)]
pub struct Done {
    done: Option<String>,
}

#[derive(Template)]
#[template(path = "issues.html")]
struct IssuesPage {
    nav: Option<Nav>,
    notice: Option<&'static str>,
    library: i64,
    name: String,
    i: Issues,
    rg: crate::jobs::Progress,
    computed: bool,
    measuring: bool,
}

pub async fn page(
    State(st): State<AppState>,
    me: WebUser,
    Path(library): Path<i64>,
    Query(d): Query<Done>,
) -> Response {
    let name = match issues::owned(&st.pool, me.user.id, library).await {
        Ok(n) => n,
        Err(e) => return issue_error(&me, e),
    };
    let notice = match d.done.as_deref() {
        Some("relinked") => Some("Relinked. The track plays from its new file and keeps its edits and history."),
        Some("purged") => Some("Purged."),
        Some("rg-source") => Some("Saved: the player uses that ReplayGain from now on."),
        Some("rg-queued") => Some("Queued. Albums are measured one by one in the background."),
        _ => None,
    };
    let i = match issues::issues(&st.pool, me.user.id, library).await {
        Ok(i) => i,
        Err(e) => return issue_error(&me, e),
    };
    let rg = match crate::jobs::progress(&st.pool, library).await {
        Ok(p) => p,
        Err(e) => return internal(e),
    };
    let computed: bool = match sqlx::query_scalar("SELECT replay_gain_source = 'computed' FROM libraries WHERE id = $1")
        .bind(library)
        .fetch_one(&st.pool)
        .await
    {
        Ok(c) => c,
        Err(e) => return internal(e),
    };
    let measuring = st.jobs_on;
    render(&IssuesPage { nav: Nav::of(&me.user), notice, library, name, i, rg, computed, measuring })
}

#[derive(Deserialize)]
pub struct SourceForm {
    source: String,
}

/// Which ReplayGain the player uses where a file has its own.
pub async fn rg_source(
    State(st): State<AppState>,
    me: WebUser,
    Path(library): Path<i64>,
    Form(f): Form<SourceForm>,
) -> Response {
    match crate::jobs::set_source(&st.pool, me.user.id, library, f.source == "computed").await {
        Ok(true) => Redirect::to(&format!("/libraries/{library}/issues?done=rg-source")).into_response(),
        Ok(false) => issue_error(&me, IssueError::NotFound),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
pub struct MeasureForm {
    all: Option<String>,
}

/// Queue what needs measuring, or (with `all`) everything again.
pub async fn rg_measure(
    State(st): State<AppState>,
    me: WebUser,
    Path(library): Path<i64>,
    Form(f): Form<MeasureForm>,
) -> Response {
    if let Err(e) = issues::owned(&st.pool, me.user.id, library).await {
        return issue_error(&me, e);
    }
    let queued = if f.all.as_deref() == Some("yes") {
        crate::jobs::remeasure(&st.pool, library).await
    } else {
        crate::jobs::enqueue_replay_gain(&st.pool, library).await
    };
    if let Err(e) = queued {
        return internal(e);
    }
    st.jobs.wake.notify_one();
    Redirect::to(&format!("/libraries/{library}/issues?done=rg-queued")).into_response()
}

#[derive(Template)]
#[template(path = "compare.html")]
struct ComparePage {
    nav: Option<Nav>,
    library: i64,
    albums: Vec<CompareAlbum>,
}

pub async fn compare(
    State(st): State<AppState>,
    me: WebUser,
    Path(library): Path<i64>,
    Query(q): Query<Vec<(String, String)>>,
) -> Response {
    let ids: Vec<i64> = q.iter().filter(|(k, _)| k == "album").filter_map(|(_, v)| v.parse().ok()).take(8).collect();
    match issues::compare(&st.pool, me.user.id, library, &ids).await {
        Ok(albums) => render(&ComparePage { nav: Nav::of(&me.user), library, albums }),
        Err(e) => issue_error(&me, e),
    }
}

#[derive(Deserialize, Default)]
pub struct Search {
    q: Option<String>,
}

#[derive(Template)]
#[template(path = "missing.html")]
struct MissingPage {
    nav: Option<Nav>,
    error: Option<String>,
    library: i64,
    m: MissingTrack,
    q: String,
    candidates: Vec<Candidate>,
}

async fn missing_page(
    st: &AppState,
    me: &WebUser,
    library: i64,
    track: i64,
    q: String,
    error: Option<String>,
) -> Result<MissingPage, Response> {
    let m = issues::missing_track(&st.pool, me.user.id, library, track).await.map_err(|e| issue_error(me, e))?;
    let candidates =
        issues::candidates(&st.pool, me.user.id, library, track, &q).await.map_err(|e| issue_error(me, e))?;
    Ok(MissingPage { nav: Nav::of(&me.user), error, library, m, q, candidates })
}

pub async fn missing(
    State(st): State<AppState>,
    me: WebUser,
    Path((library, track)): Path<(i64, i64)>,
    Query(s): Query<Search>,
) -> Response {
    let q: String = s.q.unwrap_or_default().chars().take(200).collect();
    match missing_page(&st, &me, library, track, q, None).await {
        Ok(p) => render(&p),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
pub struct RelinkForm {
    target: i64,
}

pub async fn relink(
    State(st): State<AppState>,
    me: WebUser,
    Path((library, track)): Path<(i64, i64)>,
    Form(f): Form<RelinkForm>,
) -> Response {
    match issues::relink(&st.pool, &st.scan, me.user.id, library, track, f.target).await {
        Ok(()) => Redirect::to(&format!("/libraries/{library}/issues?done=relinked")).into_response(),
        Err(IssueError::NotFound) => issue_error(&me, IssueError::NotFound),
        Err(e @ (IssueError::Refused(_) | IssueError::Busy)) => {
            match missing_page(&st, &me, library, track, String::new(), Some(e.to_string())).await {
                Ok(p) => render_status(StatusCode::CONFLICT, &p),
                Err(r) => r,
            }
        }
        Err(e) => issue_error(&me, e),
    }
}

#[derive(Deserialize)]
pub struct PurgeForm {
    confirm: Option<String>,
}

pub async fn purge(
    State(st): State<AppState>,
    me: WebUser,
    Path((library, track)): Path<(i64, i64)>,
    Form(f): Form<PurgeForm>,
) -> Response {
    if f.confirm.as_deref() != Some("yes") {
        let msg = "Tick the box to confirm: a purge cannot be undone.".to_string();
        return match missing_page(&st, &me, library, track, String::new(), Some(msg)).await {
            Ok(p) => render_status(StatusCode::UNPROCESSABLE_ENTITY, &p),
            Err(r) => r,
        };
    }
    match issues::purge(&st.pool, &st.scan, me.user.id, library, track).await {
        Ok(()) => Redirect::to(&format!("/libraries/{library}/issues?done=purged")).into_response(),
        Err(e @ (IssueError::Refused(_) | IssueError::Busy)) => {
            match missing_page(&st, &me, library, track, String::new(), Some(e.to_string())).await {
                Ok(p) => render_status(StatusCode::CONFLICT, &p),
                Err(r) => r,
            }
        }
        Err(e) => issue_error(&me, e),
    }
}
