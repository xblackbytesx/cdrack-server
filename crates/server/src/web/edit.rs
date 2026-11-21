//! The editor's pages (phase 2 step 3): the selection, the batch form and
//! helpers, a changeset's review with Apply, and the history with revert.
//! Only a library's owner gets anywhere: everything goes through
//! `changesets` and `editor`, which check ownership.

use std::collections::HashMap;

use askama::Template;
use axum::extract::{Form, Multipart, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use cdrack_core::editor as core_editor;
use cdrack_core::overlay::Field;
use serde::Deserialize;

use super::session::WebUser;
use super::{Nav, error_page, internal, render, render_status};
use crate::AppState;
use crate::changesets::{self, Applied, ChangesetError, Stale, Summary};
use crate::editor::{self, FieldRow, Helper, Review, Selection, SelectionError};

type Pairs = Vec<(String, String)>;

fn all<'a>(pairs: &'a Pairs, key: &'a str) -> impl Iterator<Item = &'a str> + 'a {
    pairs.iter().filter(move |(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn one<'a>(pairs: &'a Pairs, key: &str) -> Option<&'a str> {
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn ids(pairs: &Pairs, key: &str) -> Vec<i64> {
    all(pairs, key).filter_map(|v| v.parse().ok()).take(editor::MAX_SELECTION as usize).collect()
}

/// A local path to go back to (never another site).
fn local(back: Option<&str>) -> Option<String> {
    back.filter(|b| b.starts_with('/') && !b.starts_with("//") && !b.contains('\\') && b.len() < 600)
        .map(str::to_string)
}

fn is_htmx(h: &HeaderMap) -> bool {
    h.get("hx-request").is_some_and(|v| v == "true")
}

fn changeset_error(me: &WebUser, e: ChangesetError) -> Response {
    let nav = Nav::of(&me.user);
    match e {
        ChangesetError::NotFound => {
            error_page(StatusCode::NOT_FOUND, nav, "Not here", "No such changeset in a library you own.")
        }
        ChangesetError::Db(e) => internal(e),
        ChangesetError::Other(e) => internal(e),
        e => error_page(StatusCode::CONFLICT, nav, "Not possible", &e.to_string()),
    }
}

// ---------------------------------------------------------------------------
// The selection.

#[derive(Template)]
#[template(path = "selection_bar.html")]
struct SelectionBar {
    selection_count: Option<i64>,
    back: String,
}

/// Add, remove or replace tracks in the selection. `one` with `on` is a
/// row's checkbox (on: add, absent: remove); `track` values with `op`
/// (`add`, `remove`, `replace`) are the album and disc buttons. `go=edit`
/// continues to the editor; `back` returns to the page. A checkbox through
/// htmx gets the selection bar back.
pub async fn select(State(st): State<AppState>, me: WebUser, headers: HeaderMap, Form(p): Form<Pairs>) -> Response {
    let user = me.user.id;
    let result = if let Some(track) = one(&p, "one").and_then(|v| v.parse::<i64>().ok()) {
        if one(&p, "on").is_some() {
            editor::select(&st.pool, user, &[track], false).await
        } else {
            editor::deselect(&st.pool, user, &[track]).await
        }
    } else {
        let mut tracks = ids(&p, "track");
        match editor::album_tracks(&st.pool, &ids(&p, "album")).await {
            Ok(more) => tracks.extend(more),
            Err(e) => return internal(e),
        }
        match one(&p, "op") {
            Some("remove") => editor::deselect(&st.pool, user, &tracks).await,
            Some("replace") => editor::select(&st.pool, user, &tracks, true).await,
            _ => editor::select(&st.pool, user, &tracks, false).await,
        }
    };
    let count = match result {
        Ok(n) => n,
        Err(e) => return internal(e),
    };
    let back = local(one(&p, "back")).unwrap_or_else(|| "/edit".into());
    if one(&p, "go") == Some("edit") {
        return Redirect::to("/edit").into_response();
    }
    if is_htmx(&headers) && one(&p, "one").is_some() {
        return render(&SelectionBar { selection_count: Some(count), back });
    }
    Redirect::to(&back).into_response()
}

pub async fn clear_selection(State(st): State<AppState>, me: WebUser, Form(p): Form<Pairs>) -> Response {
    if let Err(e) = editor::clear(&st.pool, me.user.id).await {
        return internal(e);
    }
    Redirect::to(&local(one(&p, "back")).unwrap_or_else(|| "/".into())).into_response()
}

// ---------------------------------------------------------------------------
// The batch form.

/// A form field as shown: the row, what the input holds, and an error.
pub struct FormField {
    pub row: FieldRow,
    pub value: String,
    pub error: Option<String>,
    pub action: String,
}

impl FormField {
    pub fn is_action(&self, a: &str) -> bool {
        self.action == a
    }

    pub fn is_value(&self, v: &str) -> bool {
        self.value == v
    }
}

/// An album in the selection, with its tracks.
pub struct SelectedAlbum {
    pub title: String,
    pub tracks: Vec<(i64, String, String)>,
}

#[derive(Template)]
#[template(path = "edit.html")]
struct EditPage {
    nav: Option<Nav>,
    notice: Option<&'static str>,
    error: Option<String>,
    count: usize,
    albums: Vec<SelectedAlbum>,
    groups: Vec<(&'static str, Vec<FormField>)>,
    draft: Option<i64>,
    /// The covers the selected albums show now.
    covers: Vec<String>,
    /// Some selected track has an uploaded cover.
    cover_edited: bool,
    cover_error: Option<String>,
}

fn group_of(f: Field) -> usize {
    match f {
        Field::Title | Field::Artists | Field::TrackNumber | Field::TrackTotal => 0,
        Field::SortTitle | Field::SortArtist | Field::SortAlbum | Field::SortAlbumArtist => 2,
        _ => 1,
    }
}

fn selected_albums(sel: &Selection) -> Vec<SelectedAlbum> {
    let mut out: Vec<SelectedAlbum> = Vec::new();
    for t in &sel.tracks {
        let title = t.album.clone().unwrap_or_else(|| "No album".into());
        let number = t.now.track_number.map(|n| n.to_string()).unwrap_or_default();
        let row = (t.id, number, t.title().to_string());
        match out.last_mut() {
            Some(a) if a.title == title => a.tracks.push(row),
            _ => out.push(SelectedAlbum { title, tracks: vec![row] }),
        }
    }
    out
}

async fn current_draft(st: &AppState, user: i64, library: i64) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT id FROM changesets WHERE library_id = $1 AND state = 'draft' AND reverts IS NULL \
         AND EXISTS (SELECT 1 FROM libraries l WHERE l.id = $1 AND l.owner_id = $2) ORDER BY id DESC LIMIT 1",
    )
    .bind(library)
    .bind(user)
    .fetch_optional(&st.pool)
    .await
    .ok()
    .flatten()
}

async fn edit_page(
    st: &AppState,
    me: &WebUser,
    sel: &Selection,
    typed: Option<&HashMap<String, String>>,
    errors: &[editor::FormError],
    notice: Option<&'static str>,
    error: Option<String>,
) -> EditPage {
    let mut groups: Vec<(&'static str, Vec<FormField>)> =
        vec![("This track", Vec::new()), ("The album", Vec::new()), ("Sorting", Vec::new())];
    for row in editor::field_rows(sel) {
        let name = row.name();
        let value = typed.and_then(|t| t.get(&format!("v_{name}")).cloned()).unwrap_or_else(|| row.shown.clone());
        let action = typed.and_then(|t| t.get(&format!("a_{name}")).cloned()).unwrap_or_default();
        let error = errors.iter().find(|e| e.field == row.field).map(|e| e.message.clone());
        let g = group_of(row.field);
        groups[g].1.push(FormField { row, value, error, action });
    }
    EditPage {
        nav: Nav::of(&me.user),
        notice,
        error,
        count: sel.tracks.len(),
        albums: selected_albums(sel),
        groups,
        draft: current_draft(st, me.user.id, sel.library).await,
        covers: editor::selection_covers(&st.pool, sel).await.unwrap_or_default(),
        cover_edited: sel.tracks.iter().any(|t| t.overlay.get(Field::Cover).is_some()),
        cover_error: None,
    }
}

#[derive(Template)]
#[template(path = "edit_empty.html")]
struct EditEmpty {
    nav: Option<Nav>,
    message: String,
}

fn empty(me: &WebUser, e: SelectionError) -> Response {
    match e {
        SelectionError::Db(e) => internal(e),
        e => render(&EditEmpty { nav: Nav::of(&me.user), message: e.to_string() }),
    }
}

pub async fn edit(State(st): State<AppState>, me: WebUser) -> Response {
    match editor::load_selection(&st.pool, me.user.id).await {
        Ok(sel) => render(&edit_page(&st, &me, &sel, None, &[], None, None).await),
        Err(e) => empty(&me, e),
    }
}

async fn stage_into_draft(
    st: &AppState,
    me: &WebUser,
    library: i64,
    changes: &[(i64, Field, cdrack_core::overlay::FieldEdit)],
) -> Result<i64, Response> {
    let draft = editor::open_draft(&st.pool, me.user.id, library).await.map_err(|e| changeset_error(me, e))?;
    changesets::stage(&st.pool, me.user.id, draft, changes).await.map_err(|e| changeset_error(me, e))?;
    Ok(draft)
}

pub async fn edit_submit(State(st): State<AppState>, me: WebUser, Form(p): Form<Pairs>) -> Response {
    let sel = match editor::load_selection(&st.pool, me.user.id).await {
        Ok(s) => s,
        Err(e) => return empty(&me, e),
    };
    let form: HashMap<String, String> = p.into_iter().collect();
    match editor::form_changes(&sel, &form) {
        Err(errors) => {
            let page =
                edit_page(&st, &me, &sel, Some(&form), &errors, None, Some("Some fields need a look.".into())).await;
            render_status(StatusCode::UNPROCESSABLE_ENTITY, &page)
        }
        Ok(changes) if changes.is_empty() => {
            let msg = "Nothing changed: type a new value, or pick Clear or the file's value.";
            render(&edit_page(&st, &me, &sel, Some(&form), &[], Some(msg), None).await)
        }
        Ok(changes) => match stage_into_draft(&st, &me, sel.library, &changes).await {
            Ok(draft) => Redirect::to(&format!("/changesets/{draft}")).into_response(),
            Err(r) => r,
        },
    }
}

pub async fn helper(State(st): State<AppState>, me: WebUser, Path(name): Path<String>) -> Response {
    let Some(helper) = Helper::parse(&name) else {
        return error_page(StatusCode::NOT_FOUND, Nav::of(&me.user), "Not here", "No such helper.");
    };
    let sel = match editor::load_selection(&st.pool, me.user.id).await {
        Ok(s) => s,
        Err(e) => return empty(&me, e),
    };
    let changes = editor::helper_changes(&sel, helper);
    if changes.is_empty() {
        let msg = match helper {
            Helper::TitlesFromFileNames => "Every selected track has a title tag already.",
            Helper::AlbumArtistFromArtist => "Every selected track has an album artist already.",
            Helper::NumberByOrder => "Nothing to number.",
            Helper::CoverFromFiles => "No selected track has an uploaded cover.",
        };
        return render(&edit_page(&st, &me, &sel, None, &[], Some(msg), None).await);
    }
    match stage_into_draft(&st, &me, sel.library, &changes).await {
        Ok(draft) => Redirect::to(&format!("/changesets/{draft}")).into_response(),
        Err(r) => r,
    }
}

/// Upload a cover for the selection: stored, then staged on every selected
/// track. The body limit for this route is the scan's cover limit.
pub async fn upload_cover(State(st): State<AppState>, me: WebUser, mut parts: Multipart) -> Response {
    let sel = match editor::load_selection(&st.pool, me.user.id).await {
        Ok(s) => s,
        Err(e) => return empty(&me, e),
    };
    let mut bytes = None;
    loop {
        match parts.next_field().await {
            Ok(Some(field)) if field.name() == Some("cover") => match field.bytes().await {
                Ok(b) => bytes = Some(b.to_vec()),
                Err(_) => break,
            },
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    let refused = |page: &mut EditPage, msg: String| {
        page.cover_error = Some(msg);
    };
    let Some(bytes) = bytes.filter(|b| !b.is_empty()) else {
        let mut page = edit_page(&st, &me, &sel, None, &[], None, None).await;
        refused(&mut page, "Choose an image to upload.".into());
        return render_status(StatusCode::UNPROCESSABLE_ENTITY, &page);
    };
    let hash = match editor::upload_cover(&st.pool, &st.scan.cache_dir, me.user.id, bytes).await {
        Ok(h) => h,
        Err(editor::UploadError::Db(e)) => return internal(e),
        Err(e) => {
            let mut page = edit_page(&st, &me, &sel, None, &[], None, None).await;
            refused(&mut page, e.to_string());
            return render_status(StatusCode::UNPROCESSABLE_ENTITY, &page);
        }
    };
    match stage_into_draft(&st, &me, sel.library, &editor::cover_changes(&sel, &hash)).await {
        Ok(draft) => Redirect::to(&format!("/changesets/{draft}")).into_response(),
        Err(r) => r,
    }
}

// ---------------------------------------------------------------------------
// Review, apply, history.

#[derive(Deserialize, Default)]
pub struct Done {
    done: Option<String>,
    skipped: Option<usize>,
}

fn done_notice(d: &Done) -> Option<&'static str> {
    Some(match d.done.as_deref()? {
        "applied" => "Applied. The catalog shows the new values now.",
        "removed" => "Change removed.",
        "restaged" => "Staged again against the current values. Review and apply.",
        "dropped" => "Those changes are gone from the draft.",
        "nothing-to-revert" => "Nothing to revert: every field changed again later, or its file is missing.",
        _ => return None,
    })
}

/// A stale change as the page shows it.
pub struct StaleRow {
    pub key: String,
    pub track: String,
    pub label: &'static str,
    pub before: String,
    pub now: String,
    pub missing: bool,
}

#[derive(Template)]
#[template(path = "changeset.html")]
struct ChangesetPage {
    nav: Option<Nav>,
    notice: Option<&'static str>,
    error: Option<String>,
    r: Review,
    stale: Vec<StaleRow>,
    skipped: Option<usize>,
}

impl ChangesetPage {
    fn is_draft(&self) -> bool {
        self.r.changeset.state == "draft"
    }
}

fn stale_rows(r: &Review, stale: &[Stale]) -> Vec<StaleRow> {
    let show = |v: &Option<cdrack_core::overlay::Value>| v.as_ref().map(core_editor::show).unwrap_or_default();
    stale
        .iter()
        .map(|s| StaleRow {
            key: format!("{}:{}", s.track_id, s.field.name()),
            track: r
                .tracks
                .iter()
                .find(|t| t.id == s.track_id)
                .map_or_else(|| "A missing file".into(), |t| t.title.clone()),
            label: core_editor::label(s.field),
            before: show(&s.before),
            now: show(&s.now),
            missing: s.missing,
        })
        .collect()
}

pub async fn changeset(
    State(st): State<AppState>,
    me: WebUser,
    Path(id): Path<i64>,
    Query(d): Query<Done>,
) -> Response {
    match editor::review(&st.pool, me.user.id, id).await {
        Ok(r) => render(&ChangesetPage {
            nav: Nav::of(&me.user),
            notice: done_notice(&d),
            error: None,
            r,
            stale: Vec::new(),
            skipped: d.skipped.filter(|n| *n > 0),
        }),
        Err(e) => changeset_error(&me, e),
    }
}

pub async fn apply(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>) -> Response {
    let outcome = match changesets::apply(&st.pool, &st.scan, me.user.id, id).await {
        Ok(o) => o,
        Err(e) => return changeset_error(&me, e),
    };
    if matches!(outcome, Applied::Applied { .. }) {
        return Redirect::to(&format!("/changesets/{id}?done=applied")).into_response();
    }
    let r = match editor::review(&st.pool, me.user.id, id).await {
        Ok(r) => r,
        Err(e) => return changeset_error(&me, e),
    };
    let (stale, error) = match outcome {
        Applied::Stale(s) => (
            stale_rows(&r, &s),
            "Nothing was applied: some values changed since you staged them. Stage them again against the \
             current values, or drop them."
                .to_string(),
        ),
        _ => (Vec::new(), "A scan or another edit is running in this library. Try again in a moment.".to_string()),
    };
    render_status(
        StatusCode::CONFLICT,
        &ChangesetPage { nav: Nav::of(&me.user), notice: None, error: Some(error), r, stale, skipped: None },
    )
}

fn keys(p: &Pairs) -> Vec<(i64, Field)> {
    all(p, "change")
        .filter_map(|k| {
            let (t, f) = k.split_once(':')?;
            Some((t.parse().ok()?, Field::from_name(f)?))
        })
        .collect()
}

pub async fn remove(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>, Form(p): Form<Pairs>) -> Response {
    match changesets::unstage_many(&st.pool, me.user.id, id, &keys(&p)).await {
        Ok(()) => Redirect::to(&format!("/changesets/{id}?done=removed")).into_response(),
        Err(e) => changeset_error(&me, e),
    }
}

pub async fn restage(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>, Form(p): Form<Pairs>) -> Response {
    let which = keys(&p);
    let result = if one(&p, "op") == Some("drop") {
        changesets::unstage_many(&st.pool, me.user.id, id, &which).await.map(|()| "dropped")
    } else {
        changesets::restage(&st.pool, me.user.id, id, &which).await.map(|_| "restaged")
    };
    match result {
        Ok(key) => Redirect::to(&format!("/changesets/{id}?done={key}")).into_response(),
        Err(e) => changeset_error(&me, e),
    }
}

pub async fn discard(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>) -> Response {
    match changesets::discard(&st.pool, me.user.id, id).await {
        Ok(()) => Redirect::to("/edits?done=discarded").into_response(),
        Err(e) => changeset_error(&me, e),
    }
}

pub async fn revert(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>) -> Response {
    match changesets::revert(&st.pool, me.user.id, id).await {
        Ok(r) => {
            let skipped = r.skipped.len();
            match r.draft {
                Some(d) => Redirect::to(&format!("/changesets/{d}?skipped={skipped}")).into_response(),
                None => Redirect::to(&format!("/changesets/{id}?done=nothing-to-revert")).into_response(),
            }
        }
        Err(e) => changeset_error(&me, e),
    }
}

pub struct LibraryEdits {
    pub id: i64,
    pub name: String,
    pub changesets: Vec<Summary>,
}

#[derive(Template)]
#[template(path = "edits.html")]
struct EditsPage {
    nav: Option<Nav>,
    notice: Option<&'static str>,
    libraries: Vec<LibraryEdits>,
}

pub async fn edits(State(st): State<AppState>, me: WebUser, Query(d): Query<Done>) -> Response {
    let libs: Vec<(i64, String)> =
        match sqlx::query_as("SELECT id, name FROM libraries WHERE owner_id = $1 ORDER BY name")
            .bind(me.user.id)
            .fetch_all(&st.pool)
            .await
        {
            Ok(l) => l,
            Err(e) => return internal(e),
        };
    let mut libraries = Vec::with_capacity(libs.len());
    for (id, name) in libs {
        match changesets::list(&st.pool, me.user.id, id).await {
            Ok(changesets) => libraries.push(LibraryEdits { id, name, changesets }),
            Err(e) => return changeset_error(&me, e),
        }
    }
    let notice = match d.done.as_deref() {
        Some("discarded") => Some("Draft discarded."),
        _ => None,
    };
    render(&EditsPage { nav: Nav::of(&me.user), notice, libraries })
}

// ---------------------------------------------------------------------------
// A track's lyrics, for the owner (phase 2 step 7).

#[derive(Template)]
#[template(path = "lyrics.html")]
struct LyricsPage {
    nav: Option<Nav>,
    notice: Option<&'static str>,
    error: Option<String>,
    track: i64,
    title: String,
    album: Option<i64>,
    source: Option<&'static str>,
    text: String,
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

/// The track, when the user owns its library: title and album.
async fn owned_track(st: &AppState, user: i64, track: i64) -> Result<(String, Option<i64>), sqlx::Error> {
    let row: Option<(Option<String>, Option<i64>)> = sqlx::query_as(
        "SELECT t.title, t.album_id FROM tracks t JOIN libraries l ON l.id = t.library_id \
         WHERE t.id = $1 AND l.owner_id = $2",
    )
    .bind(track)
    .bind(user)
    .fetch_optional(&st.pool)
    .await?;
    row.map(|(t, a)| (t.unwrap_or_else(|| "Untitled".into()), a)).ok_or(sqlx::Error::RowNotFound)
}

async fn lyrics_view(
    st: &AppState,
    me: &WebUser,
    track: i64,
    notice: Option<&'static str>,
    error: Option<String>,
    typed: Option<String>,
) -> Response {
    let (title, album) = match owned_track(st, me.user.id, track).await {
        Ok(x) => x,
        Err(sqlx::Error::RowNotFound) => {
            return error_page(
                StatusCode::NOT_FOUND,
                Nav::of(&me.user),
                "Not here",
                "No such track in a library you own.",
            );
        }
        Err(e) => return internal(e),
    };
    let shown = match crate::lyrics::shown(&st.pool, track).await {
        Ok(s) => s,
        Err(e) => return internal(e),
    };
    let status = if error.is_some() { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::OK };
    let page = LyricsPage {
        nav: Nav::of(&me.user),
        notice,
        error,
        track,
        title,
        album,
        source: shown.as_ref().map(|s| s.source),
        text: typed.unwrap_or_else(|| shown.map(|s| s.raw).unwrap_or_default()),
    };
    render_status(status, &page)
}

pub async fn lyrics_page(
    State(st): State<AppState>,
    me: WebUser,
    Path(track): Path<i64>,
    Query(d): Query<Done>,
) -> Response {
    let notice = match d.done.as_deref() {
        Some("saved") => Some("Saved. The player shows your text."),
        Some("removed") => Some("Removed. The player shows no lyrics for this track."),
        Some("reset") => Some("Back to the lyrics from the files (or LRCLIB)."),
        _ => None,
    };
    lyrics_view(&st, &me, track, notice, None, None).await
}

#[derive(Deserialize)]
pub struct LyricsForm {
    action: String,
    text: Option<String>,
}

pub async fn lyrics_save(
    State(st): State<AppState>,
    me: WebUser,
    Path(track): Path<i64>,
    Form(f): Form<LyricsForm>,
) -> Response {
    match owned_track(&st, me.user.id, track).await {
        Ok(_) => {}
        Err(sqlx::Error::RowNotFound) => {
            return error_page(
                StatusCode::NOT_FOUND,
                Nav::of(&me.user),
                "Not here",
                "No such track in a library you own.",
            );
        }
        Err(e) => return internal(e),
    }
    let text = f.text.unwrap_or_default().replace("\r\n", "\n");
    let result = match f.action.as_str() {
        "save" if text.trim().is_empty() => {
            let msg = "There is no text. To show no lyrics, use Remove.".to_string();
            return lyrics_view(&st, &me, track, None, Some(msg), Some(text)).await;
        }
        "save" if text.len() > crate::lyrics::MAX_TEXT => {
            let msg = "That is too long for lyrics (256 KB at most).".to_string();
            return lyrics_view(&st, &me, track, None, Some(msg), None).await;
        }
        "save" => crate::lyrics::set_owner_text(&st.pool, track, Some(&text)).await.map(|()| "saved"),
        "remove" => crate::lyrics::set_owner_text(&st.pool, track, None).await.map(|()| "removed"),
        _ => crate::lyrics::reset_owner(&st.pool, track).await.map(|()| "reset"),
    };
    match result {
        Ok(key) => Redirect::to(&format!("/tracks/{track}/lyrics?done={key}")).into_response(),
        Err(e) => internal(e),
    }
}
