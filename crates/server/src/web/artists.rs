//! Manage, Artists (phase 6 step 1, decisions 92 to 95): which MusicBrainz
//! artist each of the library's artists is. The owner reviews what was not
//! certain, picks or types an id, and stages the confirmed ids into the
//! draft. Only the library's owner gets in.

use askama::Template;
use axum::extract::{Form, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::session::WebUser;
use super::{Nav, error_page, internal, render};
use crate::AppState;
use crate::musicbrainz::{self, Counts, Diff, MatchError, Part, Row};

fn not_here(me: &WebUser) -> Response {
    error_page(StatusCode::NOT_FOUND, Nav::of(&me.user), "Not here", "No such library among those you own.")
}

fn failure(me: &WebUser, e: MatchError) -> Response {
    match e {
        MatchError::NotFound => not_here(me),
        MatchError::BadId => {
            error_page(StatusCode::UNPROCESSABLE_ENTITY, Nav::of(&me.user), "Not an id", &e.to_string())
        }
        MatchError::Db(e) => internal(e),
        MatchError::Changeset(e) => internal(e),
    }
}

#[derive(Template)]
#[template(path = "manage_artists.html")]
struct ArtistsTab {
    nav: Option<Nav>,
    notice: Option<String>,
    library: i64,
    name: String,
    c: Counts,
    on: bool,
    base: String,
    show: &'static str,
    rows: Vec<Row>,
    /// The Differences view (step 2, decision 96).
    diffs: Vec<Diff>,
    page: i64,
    pager: super::browse::Pager,
}

impl ArtistsTab {
    fn link(&self, show: &str) -> String {
        format!("/libraries/{}/artists?show={show}", self.library)
    }

    /// The artist's page at MusicBrainz (built here: templates hold no
    /// outside addresses).
    fn mb(&self, id: &str) -> String {
        format!("{}/artist/{id}", self.base)
    }

    fn state_label(&self, state: &str) -> &'static str {
        match state {
            "files" => "From your files",
            "certain" => "Matched for certain",
            "owner" => "Picked by you",
            "review" => "To review",
            "none" => "None of these, you said",
            "not_found" => "Not found at MusicBrainz",
            _ => "Waiting to be looked up",
        }
    }
}

#[derive(Deserialize, Default)]
pub struct TabQuery {
    show: Option<String>,
    page: Option<i64>,
    done: Option<String>,
    n: Option<usize>,
    left: Option<usize>,
}

pub async fn page(
    State(st): State<AppState>,
    me: WebUser,
    Path(library): Path<i64>,
    Query(q): Query<TabQuery>,
) -> Response {
    let name = match crate::issues::owned(&st.pool, me.user.id, library).await {
        Ok(n) => n,
        Err(_) => return not_here(&me),
    };
    if let Err(e) = musicbrainz::sync(&st.pool, library).await {
        return internal(e);
    }
    let c = match musicbrainz::counts(&st.pool, library).await {
        Ok(c) => c,
        Err(e) => return internal(e),
    };
    let show: &'static str = match q.show.as_deref() {
        Some("review") => "review",
        Some("matched") => "matched",
        Some("other") => "other",
        Some("diffs") => "diffs",
        _ if c.review > 0 => "review",
        _ => "matched",
    };
    let states: &[&str] = match show {
        "review" => &["review"],
        "matched" => &["files", "certain", "owner"],
        _ => &["none", "not_found", "waiting"],
    };
    let page = q.page.unwrap_or(1).max(1);
    let (rows, diffs, total) = if show == "diffs" {
        match musicbrainz::diffs(&st.pool, library, page).await {
            Ok((d, n)) => (Vec::new(), d, n),
            Err(e) => return internal(e),
        }
    } else {
        match musicbrainz::rows(&st.pool, library, states, page).await {
            Ok((r, n)) => (r, Vec::new(), n),
            Err(e) => return internal(e),
        }
    };
    let notice = match q.done.as_deref() {
        Some("picked") => Some("Saved. Add the ids to your draft when you are done reviewing.".to_string()),
        Some("none") => Some("Saved: none of these.".to_string()),
        Some("again") => Some("It is looked up again in a moment.".to_string()),
        Some("used") => Some(match q.n.unwrap_or(0) {
            0 => "Nothing to add: no track spells it differently.".to_string(),
            1 => "Added 1 change to your draft.".to_string(),
            n => format!("Added {n} changes to your draft."),
        }),
        Some("kept") => Some("Kept yours.".to_string()),
        Some("staged") => Some(match (q.n.unwrap_or(0), q.left.unwrap_or(0)) {
            (0, 0) => "Nothing to add: your tracks carry these ids already.".to_string(),
            (0, left) => format!("Nothing to add yet: {left} tracks wait for an artist without an id."),
            (n, 0) => format!("Added {n} changes to your draft."),
            (n, left) => format!("Added {n} changes to your draft; {left} tracks wait for an artist without an id."),
        }),
        _ => None,
    };
    let base =
        st.musicbrainz.as_ref().map(|m| m.base().to_string()).unwrap_or_else(|| "https://musicbrainz.org".into());
    let pager = super::browse::Pager::paged(
        &format!("/libraries/{library}/artists"),
        &[("show", show.to_string())],
        page,
        total,
        musicbrainz::PAGE,
    );
    render(&ArtistsTab {
        nav: Nav::of(&me.user),
        notice,
        library,
        name,
        c,
        on: st.musicbrainz.is_some(),
        base,
        show,
        rows,
        diffs,
        page,
        pager,
    })
}

#[derive(Deserialize)]
pub struct PickForm {
    /// An id or link; absent with `none`.
    mbid: Option<String>,
    none: Option<String>,
    show: Option<String>,
    page: Option<i64>,
}

pub async fn pick(
    State(st): State<AppState>,
    me: WebUser,
    Path((library, artist)): Path<(i64, i64)>,
    Form(f): Form<PickForm>,
) -> Response {
    let pick = if f.none.is_some() { None } else { Some(f.mbid.as_deref().unwrap_or("")) };
    if let Err(e) = musicbrainz::decide(&st.pool, me.user.id, library, artist, pick).await {
        return failure(&me, e);
    }
    let done = if pick.is_some() { "picked" } else { "none" };
    let show = f.show.as_deref().filter(|s| ["review", "matched", "other", "diffs"].contains(s)).unwrap_or("review");
    let page = f.page.unwrap_or(1).max(1);
    Redirect::to(&format!("/libraries/{library}/artists?show={show}&page={page}&done={done}")).into_response()
}

pub async fn again(State(st): State<AppState>, me: WebUser, Path((library, artist)): Path<(i64, i64)>) -> Response {
    match musicbrainz::again(&st.pool, st.musicbrainz.as_deref(), me.user.id, library, artist).await {
        Ok(()) => Redirect::to(&format!("/libraries/{library}/artists?show=other&done=again")).into_response(),
        Err(e) => failure(&me, e),
    }
}

/// Stage the confirmed ids into the draft (decision 94).
pub async fn stage(State(st): State<AppState>, me: WebUser, Path(library): Path<i64>) -> Response {
    match musicbrainz::stage(&st.pool, me.user.id, library).await {
        Ok(s) => match s.draft.filter(|_| s.changes > 0) {
            Some(d) => Redirect::to(&format!("/changesets/{d}")).into_response(),
            None => Redirect::to(&format!(
                "/libraries/{library}/artists?show=matched&done=staged&n=0&left={}",
                s.incomplete
            ))
            .into_response(),
        },
        Err(e) => failure(&me, e),
    }
}

#[derive(Deserialize)]
pub struct PartForm {
    /// `name` or `sort`.
    part: String,
    page: Option<i64>,
}

fn part(f: &PartForm) -> Part {
    if f.part == "sort" { Part::Sort } else { Part::Name }
}

/// "Use MusicBrainz's" name or sort name: staged in the draft (decision 96).
pub async fn use_theirs(
    State(st): State<AppState>,
    me: WebUser,
    Path((library, artist)): Path<(i64, i64)>,
    Form(f): Form<PartForm>,
) -> Response {
    match musicbrainz::use_theirs(&st.pool, me.user.id, library, artist, part(&f)).await {
        Ok((_, n)) => {
            let page = f.page.unwrap_or(1).max(1);
            Redirect::to(&format!("/libraries/{library}/artists?show=diffs&page={page}&done=used&n={n}"))
                .into_response()
        }
        Err(e) => failure(&me, e),
    }
}

/// "Keep ours": the suggestion goes (decision 96).
pub async fn keep(
    State(st): State<AppState>,
    me: WebUser,
    Path((library, artist)): Path<(i64, i64)>,
    Form(f): Form<PartForm>,
) -> Response {
    match musicbrainz::keep(&st.pool, me.user.id, library, artist, part(&f)).await {
        Ok(()) => {
            let page = f.page.unwrap_or(1).max(1);
            Redirect::to(&format!("/libraries/{library}/artists?show=diffs&page={page}&done=kept")).into_response()
        }
        Err(e) => failure(&me, e),
    }
}
