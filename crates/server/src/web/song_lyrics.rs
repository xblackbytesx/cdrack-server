//! One song's lyrics page (decisions 43 and 89): what it shows and from
//! where, a lookup at LRCLIB now with LRCLIB's other matches to pick from,
//! and the owner's own text. The library's owner gets all of it; an admin
//! gets the lookups only. Reached from the now-playing panel and from the
//! library's Lyrics tab.

use askama::Template;
use axum::extract::{Form, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::session::WebUser;
use super::{Nav, error_page, internal, render_status};
use crate::AppState;
use crate::lyrics::{self, Access, LookupError, Match};

#[derive(Template)]
#[template(path = "lyrics.html")]
struct LyricsPage {
    nav: Option<Nav>,
    notice: Option<String>,
    error: Option<String>,
    track: i64,
    a: Access,
    source: Option<&'static str>,
    synced: bool,
    text: String,
    lrclib_on: bool,
    /// LRCLIB gave this song lyrics (shown or not).
    has_lrclib: bool,
    /// A lookup ran: its matches are listed (maybe none).
    looked: bool,
    matches: Vec<Match>,
}

impl LyricsPage {
    fn source_label(&self) -> &'static str {
        match self.source {
            Some("owner") => "your text",
            Some("embedded") => "the file's tags",
            Some("sidecar") => "the .lrc file beside it",
            Some("lrclib") => "LRCLIB",
            _ => "none",
        }
    }
}

fn not_here(me: &WebUser) -> Response {
    error_page(StatusCode::NOT_FOUND, Nav::of(&me.user), "Not here", "No such track in a library you own.")
}

async fn access(st: &AppState, me: &WebUser, track: i64) -> Result<Access, Response> {
    match lyrics::access(&st.pool, &me.user, track).await {
        Ok(Some(a)) => Ok(a),
        Ok(None) => Err(not_here(me)),
        Err(e) => Err(internal(e)),
    }
}

/// What a page shows besides the request's own parts.
struct View {
    notice: Option<String>,
    error: Option<String>,
    typed: Option<String>,
    looked: bool,
    matches: Vec<Match>,
}

impl View {
    fn notice(n: Option<String>) -> Self {
        View { notice: n, error: None, typed: None, looked: false, matches: Vec::new() }
    }
}

async fn view(st: &AppState, me: &WebUser, track: i64, a: Access, v: View) -> Response {
    let shown = match lyrics::shown(&st.pool, track).await {
        Ok(s) => s,
        Err(e) => return internal(e),
    };
    let has_lrclib: bool = match sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM lyrics WHERE track_id = $1 AND source = 'lrclib' AND text IS NOT NULL)",
    )
    .bind(track)
    .fetch_one(&st.pool)
    .await
    {
        Ok(h) => h,
        Err(e) => return internal(e),
    };
    let status = if v.error.is_some() { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::OK };
    let page = LyricsPage {
        nav: Nav::of(&me.user),
        notice: v.notice,
        error: v.error,
        track,
        a,
        source: shown.as_ref().map(|s| s.source),
        synced: shown.as_ref().is_some_and(|s| s.parsed.synced),
        text: v.typed.unwrap_or_else(|| shown.map(|s| s.raw).unwrap_or_default()),
        lrclib_on: st.lrclib.is_some(),
        has_lrclib,
        looked: v.looked,
        matches: v.matches,
    };
    render_status(status, &page)
}

#[derive(Deserialize, Default)]
pub struct Done {
    done: Option<String>,
    result: Option<String>,
}

pub async fn page(State(st): State<AppState>, me: WebUser, Path(track): Path<i64>, Query(d): Query<Done>) -> Response {
    let a = match access(&st, &me, track).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let notice = match d.done.as_deref() {
        Some("saved") => Some("Saved. The player shows your text.".to_string()),
        Some("removed") => Some("Removed. The player shows no lyrics for this track.".to_string()),
        Some("reset") => Some("Back to the lyrics from the files (or LRCLIB).".to_string()),
        Some("used") => Some(lyrics::outcome_line(d.result.as_deref()).to_string()),
        Some("gone") => Some("LRCLIB no longer has those lyrics; nothing changed.".to_string()),
        Some("forgot") => Some("LRCLIB's lyrics are gone, and it is not asked about this song again.".to_string()),
        _ => None,
    };
    view(&st, &me, track, a, View::notice(notice)).await
}

#[derive(Deserialize)]
pub struct SaveForm {
    action: String,
    text: Option<String>,
}

/// The owner's own text: save, remove (show none), or back to the files'.
pub async fn save(
    State(st): State<AppState>,
    me: WebUser,
    Path(track): Path<i64>,
    Form(f): Form<SaveForm>,
) -> Response {
    let a = match access(&st, &me, track).await {
        Ok(a) if a.owner => a,
        Ok(_) => return not_here(&me),
        Err(r) => return r,
    };
    let text = f.text.unwrap_or_default().replace("\r\n", "\n");
    let refuse = |msg: &str, typed: Option<String>| View {
        notice: None,
        error: Some(msg.to_string()),
        typed,
        looked: false,
        matches: Vec::new(),
    };
    let result = match f.action.as_str() {
        "save" if text.trim().is_empty() => {
            let v = refuse("There is no text. To show no lyrics, use Remove.", Some(text));
            return view(&st, &me, track, a, v).await;
        }
        "save" if text.len() > lyrics::MAX_TEXT => {
            let v = refuse("That is too long for lyrics (256 KB at most).", None);
            return view(&st, &me, track, a, v).await;
        }
        "save" => lyrics::set_owner_text(&st.pool, track, Some(&text)).await.map(|()| "saved"),
        "remove" => lyrics::set_owner_text(&st.pool, track, None).await.map(|()| "removed"),
        _ => lyrics::reset_owner(&st.pool, track).await.map(|()| "reset"),
    };
    match result {
        Ok(key) => Redirect::to(&format!("/tracks/{track}/lyrics?done={key}")).into_response(),
        Err(e) => internal(e),
    }
}

fn lrclib_off(me: &WebUser) -> Response {
    error_page(
        StatusCode::CONFLICT,
        Nav::of(&me.user),
        "Not possible",
        "Lookups at LRCLIB are off. The operator turns them on with CDRACK_LRCLIB=on.",
    )
}

#[derive(Deserialize, Default)]
pub struct LookupForm {
    /// `tab`: back to the library's Lyrics tab (its `show` and `page`).
    from: Option<String>,
    show: Option<String>,
    page: Option<i64>,
}

/// Look the song up at LRCLIB now (decision 89).
pub async fn lookup(
    State(st): State<AppState>,
    me: WebUser,
    Path(track): Path<i64>,
    Form(f): Form<LookupForm>,
) -> Response {
    let a = match access(&st, &me, track).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let Some(lr) = st.lrclib.as_deref() else { return lrclib_off(&me) };
    let found = lyrics::lookup_track(&st.pool, lr, track).await;
    let to_tab = f.from.as_deref() == Some("tab") && a.owner;
    let l = match found {
        Ok(l) => l,
        Err(LookupError::Db(e)) => return internal(e),
        Err(LookupError::NotFound) => return not_here(&me),
        Err(e) => {
            let msg = match e {
                LookupError::Lrclib(e) => lyrics::failure(&e),
                e => e.to_string(),
            };
            let v = View { notice: None, error: Some(msg), typed: None, looked: false, matches: Vec::new() };
            return view(&st, &me, track, a, v).await;
        }
    };
    let shown = match lyrics::shown(&st.pool, track).await {
        Ok(s) => s,
        Err(e) => return internal(e),
    };
    let key = lyrics::outcome(&l, shown.as_ref().map(|s| s.source));
    if to_tab {
        let show = match f.show.as_deref() {
            Some("plain") => "plain",
            Some("synced") => "synced",
            _ => "none",
        };
        let page = f.page.unwrap_or(1).max(1);
        return Redirect::to(&format!(
            "/libraries/{}/lyrics?show={show}&page={page}&looked={track}&result={key}",
            a.library
        ))
        .into_response();
    }
    let v = View {
        notice: Some(lyrics::outcome_line(Some(key)).to_string()),
        error: None,
        typed: None,
        looked: true,
        matches: l.matches,
    };
    view(&st, &me, track, a, v).await
}

#[derive(Deserialize)]
pub struct UseForm {
    id: i64,
}

/// Pick one of LRCLIB's matches.
pub async fn use_match(
    State(st): State<AppState>,
    me: WebUser,
    Path(track): Path<i64>,
    Form(f): Form<UseForm>,
) -> Response {
    let a = match access(&st, &me, track).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let Some(lr) = st.lrclib.as_deref() else { return lrclib_off(&me) };
    match lyrics::use_match(&st.pool, lr, track, f.id).await {
        Ok(Some(picked)) => {
            let shown = match lyrics::shown(&st.pool, track).await {
                Ok(s) => s,
                Err(e) => return internal(e),
            };
            let key = match (shown.as_ref().map(|s| s.source) == Some("lrclib"), picked) {
                (true, "synced") => "synced",
                (true, _) => "plain",
                (false, "synced") => "synced-hidden",
                (false, _) => "plain-hidden",
            };
            Redirect::to(&format!("/tracks/{track}/lyrics?done=used&result={key}")).into_response()
        }
        Ok(None) => Redirect::to(&format!("/tracks/{track}/lyrics?done=gone")).into_response(),
        Err(LookupError::Db(e)) => internal(e),
        Err(e) => {
            let v = View {
                notice: None,
                error: Some(match e {
                    LookupError::Lrclib(e) => lyrics::failure(&e),
                    e => e.to_string(),
                }),
                typed: None,
                looked: false,
                matches: Vec::new(),
            };
            view(&st, &me, track, a, v).await
        }
    }
}

/// Drop what LRCLIB gave the song (a wrong match).
pub async fn forget(State(st): State<AppState>, me: WebUser, Path(track): Path<i64>) -> Response {
    if let Err(r) = access(&st, &me, track).await {
        return r;
    }
    match lyrics::forget(&st.pool, track).await {
        Ok(()) => Redirect::to(&format!("/tracks/{track}/lyrics?done=forgot")).into_response(),
        Err(e) => internal(e),
    }
}
