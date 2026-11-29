//! Manage (decision 90): the owner's tools for one library on one page
//! with tabs. Overview (what needs doing, in the order it is done), Edits
//! (the draft and the history), Issues, Lyrics, ReplayGain, Files (writing
//! to files and the leftover tag cleanup). Only the library's owner gets
//! in; `/manage` lists the owner's libraries (or opens the only one).

use askama::Template;
use axum::extract::{Form, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::session::WebUser;
use super::{Nav, error_page, internal, render};
use crate::AppState;
use crate::changesets::{self, Summary};

fn not_here(me: &WebUser) -> Response {
    error_page(StatusCode::NOT_FOUND, Nav::of(&me.user), "Not here", "No such library among those you own.")
}

async fn owned(st: &AppState, me: &WebUser, library: i64) -> Result<String, Response> {
    match crate::issues::owned(&st.pool, me.user.id, library).await {
        Ok(name) => Ok(name),
        Err(crate::issues::IssueError::NotFound) => Err(not_here(me)),
        Err(e) => Err(internal(e)),
    }
}

// ---------------------------------------------------------------------------
// `/manage`: the owner's libraries.

#[derive(Template)]
#[template(path = "manage.html")]
struct ManagePage {
    nav: Option<Nav>,
    notice: Option<&'static str>,
    libraries: Vec<(i64, String)>,
}

#[derive(Deserialize, Default)]
pub struct Done {
    done: Option<String>,
}

pub async fn index(State(st): State<AppState>, me: WebUser, Query(d): Query<Done>) -> Response {
    let libraries: Vec<(i64, String)> =
        match sqlx::query_as("SELECT id, name FROM libraries WHERE owner_id = $1 ORDER BY name")
            .bind(me.user.id)
            .fetch_all(&st.pool)
            .await
        {
            Ok(l) => l,
            Err(e) => return internal(e),
        };
    if let [(id, _)] = libraries.as_slice() {
        let q = d.done.as_deref().map(|k| format!("?done={k}")).unwrap_or_default();
        return Redirect::to(&format!("/libraries/{id}{q}")).into_response();
    }
    let notice = match d.done.as_deref() {
        Some("discarded") => Some("Draft discarded."),
        _ => None,
    };
    render(&ManagePage { nav: Nav::of(&me.user), notice, libraries })
}

/// The old address of the editor's history.
pub async fn old_edits(Query(d): Query<Done>) -> Response {
    let q = d.done.as_deref().map(|k| format!("?done={k}")).unwrap_or_default();
    Redirect::to(&format!("/manage{q}")).into_response()
}

// ---------------------------------------------------------------------------
// Overview.

#[derive(Template)]
#[template(path = "manage_overview.html")]
struct OverviewPage {
    nav: Option<Nav>,
    notice: Option<&'static str>,
    library: i64,
    name: String,
    draft: Option<Summary>,
    applied: usize,
    writes_on: bool,
    to_write: usize,
    lyric_files: usize,
    albums: usize,
    same_title: usize,
    same_audio: usize,
    missing: usize,
    rg: crate::jobs::Progress,
    lyrics: crate::lyrics::Counts,
    artists: crate::musicbrainz::Counts,
    lrclib_on: bool,
}

impl OverviewPage {
    fn found(&self) -> usize {
        self.albums + self.same_title + self.missing
    }

    /// Measured tracks, whole percent (rounded down: 100 only when done).
    fn rg_percent(&self) -> i64 {
        if self.rg.tracks == 0 { 100 } else { self.rg.measured * 100 / self.rg.tracks }
    }
}

pub async fn overview(
    State(st): State<AppState>,
    me: WebUser,
    Path(library): Path<i64>,
    Query(d): Query<Done>,
) -> Response {
    let name = match owned(&st, &me, library).await {
        Ok(n) => n,
        Err(r) => return r,
    };
    let list = match changesets::list(&st.pool, me.user.id, library).await {
        Ok(l) => l,
        Err(e) => return internal(e),
    };
    let applied = list.iter().filter(|c| c.state == "applied").count();
    let draft = list.into_iter().find(|c| c.state == "draft" && c.changes > 0);
    let to_write = match crate::writeback::pending(&st.pool, me.user.id, library, crate::writeback::Scope::All).await {
        Ok(p) => p.iter().filter(|f| f.refusal.is_none()).count(),
        Err(e) => return internal(e),
    };
    let lyric_files = match crate::lyric_files::pending(&st.pool, library).await {
        Ok(p) => p.len(),
        Err(e) => return internal(e),
    };
    let i = match crate::issues::issues(&st.pool, me.user.id, library).await {
        Ok(i) => i,
        Err(e) => return internal(e),
    };
    let rg = match crate::jobs::progress(&st.pool, library).await {
        Ok(p) => p,
        Err(e) => return internal(e),
    };
    if let Err(e) = crate::musicbrainz::sync(&st.pool, library).await {
        return internal(e);
    }
    let artists = match crate::musicbrainz::counts(&st.pool, library).await {
        Ok(c) => c,
        Err(e) => return internal(e),
    };
    let lyrics = match crate::lyrics::counts(&st.pool, library).await {
        Ok(c) => c,
        Err(e) => return internal(e),
    };
    let notice = match d.done.as_deref() {
        Some("discarded") => Some("Draft discarded."),
        _ => None,
    };
    render(&OverviewPage {
        nav: Nav::of(&me.user),
        notice,
        library,
        name,
        draft,
        applied,
        writes_on: st.allow_file_writes,
        to_write,
        lyric_files,
        albums: i.albums.len(),
        same_title: i.same_title.len(),
        same_audio: i.same_audio.len(),
        missing: i.missing.len(),
        rg,
        lyrics,
        artists,
        lrclib_on: st.lrclib.is_some(),
    })
}

// ---------------------------------------------------------------------------
// Edits: the draft and the history.

#[derive(Template)]
#[template(path = "manage_edits.html")]
struct EditsPage {
    nav: Option<Nav>,
    notice: Option<&'static str>,
    library: i64,
    name: String,
    changesets: Vec<Summary>,
}

pub async fn edits(
    State(st): State<AppState>,
    me: WebUser,
    Path(library): Path<i64>,
    Query(d): Query<Done>,
) -> Response {
    let name = match owned(&st, &me, library).await {
        Ok(n) => n,
        Err(r) => return r,
    };
    let changesets = match changesets::list(&st.pool, me.user.id, library).await {
        Ok(l) => l,
        Err(e) => return internal(e),
    };
    let notice = match d.done.as_deref() {
        Some("discarded") => Some("Draft discarded."),
        _ => None,
    };
    render(&EditsPage { nav: Nav::of(&me.user), notice, library, name, changesets })
}

// ---------------------------------------------------------------------------
// ReplayGain.

#[derive(Template)]
#[template(path = "manage_replaygain.html")]
struct ReplayGainPage {
    nav: Option<Nav>,
    notice: Option<&'static str>,
    library: i64,
    name: String,
    rg: crate::jobs::Progress,
    computed: bool,
    measuring: bool,
}

pub async fn replaygain(
    State(st): State<AppState>,
    me: WebUser,
    Path(library): Path<i64>,
    Query(d): Query<Done>,
) -> Response {
    let name = match owned(&st, &me, library).await {
        Ok(n) => n,
        Err(r) => return r,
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
    let notice = match d.done.as_deref() {
        Some("rg-source") => Some("Saved: the player uses that ReplayGain from now on."),
        Some("rg-queued") => Some("Queued. Albums are measured one by one in the background."),
        _ => None,
    };
    render(&ReplayGainPage { nav: Nav::of(&me.user), notice, library, name, rg, computed, measuring: st.jobs_on })
}

// ---------------------------------------------------------------------------
// Lyrics.

#[derive(Template)]
#[template(path = "manage_lyrics.html")]
struct LyricsTab {
    nav: Option<Nav>,
    notice: Option<String>,
    library: i64,
    name: String,
    c: crate::lyrics::Counts,
    lyric_files: usize,
    lrclib_on: bool,
    lrclib_url: String,
    last_answer: String,
    last_error: Option<(String, String)>,
    show: &'static str,
    songs: Vec<crate::lyrics::Song>,
    page: i64,
    pager: super::browse::Pager,
}

impl LyricsTab {
    fn link(&self, show: &str) -> String {
        format!("/libraries/{}/lyrics?show={show}", self.library)
    }

    fn status(&self, s: &crate::lyrics::Song) -> String {
        let from = match s.source.as_str() {
            "owner" => "your text",
            "files" => "the files",
            "lrclib" => "LRCLIB",
            _ => "",
        };
        match s.kind.as_str() {
            "synced" => format!("Synced, from {from}"),
            "plain" => format!("Plain, from {from}"),
            "removed" => "You removed them".into(),
            _ if !s.lookable => "LRCLIB needs a title, artist and length".into(),
            _ if s.due => "Asked about soon".into(),
            _ if s.asked => match s.retry.as_deref() {
                Some("never") => "Not found; not asked again".into(),
                Some(d) => format!("Not found; asked again from {d}"),
                None => "Not found".into(),
            },
            _ if self.lrclib_on => "Waiting for LRCLIB".into(),
            _ => "None".into(),
        }
    }
}

#[derive(Deserialize, Default)]
pub struct LyricsQuery {
    show: Option<String>,
    page: Option<i64>,
    done: Option<String>,
    n: Option<u64>,
    looked: Option<i64>,
    result: Option<String>,
}

fn ago(t: std::time::SystemTime) -> String {
    let s = t.elapsed().map(|d| d.as_secs()).unwrap_or(0);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86400 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86400),
    }
}

pub async fn lyrics(
    State(st): State<AppState>,
    me: WebUser,
    Path(library): Path<i64>,
    Query(q): Query<LyricsQuery>,
) -> Response {
    let name = match owned(&st, &me, library).await {
        Ok(n) => n,
        Err(r) => return r,
    };
    let show: &'static str = match q.show.as_deref() {
        Some("plain") => "plain",
        Some("synced") => "synced",
        _ => "none",
    };
    let page = q.page.unwrap_or(1).max(1);
    let c = match crate::lyrics::counts(&st.pool, library).await {
        Ok(c) => c,
        Err(e) => return internal(e),
    };
    let (songs, total) = match crate::lyrics::songs(&st.pool, library, show, page, &st.timezone).await {
        Ok(x) => x,
        Err(e) => return internal(e),
    };
    let lyric_files = match crate::lyric_files::pending(&st.pool, library).await {
        Ok(p) => p.len(),
        Err(e) => return internal(e),
    };
    let notice = match (q.done.as_deref(), q.looked) {
        (Some("queued"), _) => Some(match q.n.unwrap_or(0) {
            0 => "Nothing to ask about.".to_string(),
            1 => "Queued 1 song: LRCLIB is asked about it in a moment.".to_string(),
            n => format!("Queued {n} songs: LRCLIB is asked about them one a second."),
        }),
        (_, Some(track)) => {
            let title: Option<Option<String>> =
                sqlx::query_scalar("SELECT title FROM tracks WHERE id = $1 AND library_id = $2")
                    .bind(track)
                    .bind(library)
                    .fetch_optional(&st.pool)
                    .await
                    .ok()
                    .flatten();
            let title = title.flatten().unwrap_or_else(|| "The song".into());
            Some(format!("{title}: {}", crate::lyrics::outcome_line(q.result.as_deref())))
        }
        _ => None,
    };
    let job = crate::lyrics::job_status();
    let pager = super::browse::Pager::paged(
        &format!("/libraries/{library}/lyrics"),
        &[("show", show.to_string())],
        page,
        total,
        crate::lyrics::PAGE,
    );
    render(&LyricsTab {
        nav: Nav::of(&me.user),
        notice,
        library,
        name,
        c,
        lyric_files,
        lrclib_on: st.lrclib.is_some(),
        lrclib_url: st.lrclib.as_ref().map(|l| l.base().to_string()).unwrap_or_default(),
        last_answer: job.last_answer.map(ago).unwrap_or_else(|| "none since the server started".into()),
        last_error: job.last_error.map(|(t, e)| (ago(t), e)),
        show,
        songs,
        page,
        pager,
    })
}

#[derive(Deserialize)]
pub struct AgainForm {
    what: String,
}

/// Ask LRCLIB again about the songs it had nothing for, or for synced
/// lyrics where songs show plain ones.
pub async fn lyrics_again(
    State(st): State<AppState>,
    me: WebUser,
    Path(library): Path<i64>,
    Form(f): Form<AgainForm>,
) -> Response {
    if let Err(r) = owned(&st, &me, library).await {
        return r;
    }
    let Some(lr) = st.lrclib.as_deref() else {
        return error_page(StatusCode::CONFLICT, Nav::of(&me.user), "Not possible", "Lookups at LRCLIB are off.");
    };
    let (what, show) = match f.what.as_str() {
        "plain" => (crate::lyrics::AskAgain::Plain, "plain"),
        _ => (crate::lyrics::AskAgain::NotFound, "none"),
    };
    match crate::lyrics::ask_again(&st.pool, Some(lr), library, what).await {
        Ok(n) => Redirect::to(&format!("/libraries/{library}/lyrics?show={show}&done=queued&n={n}")).into_response(),
        Err(e) => internal(e),
    }
}
