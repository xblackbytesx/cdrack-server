//! Admin pages: libraries (folders, owner, readers, scans, and read-only
//! views of missing tracks, same-audio pairs and album issues) and
//! accounts. Every handler takes an `AdminUser`.
//!
//! A refused form re-renders its page with the reason; a successful one
//! redirects with a fixed notice key (no free text travels in URLs).

use askama::Template;
use axum::extract::{Form, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::session::AdminUser;
use super::{Nav, internal, no_store, render, render_status};
use crate::accounts::{self, AccountError, Listed};
use crate::libraries::{self, Detail, LibraryError, Summary};
use crate::{AppState, scan};

#[derive(Deserialize, Default)]
pub struct Notice {
    done: Option<String>,
}

fn notice(q: &Notice) -> Option<&'static str> {
    Some(match q.done.as_deref()? {
        "library-created" => "Library created. Scan it now, or wait for the scheduled scan.",
        "owner" => "Owner saved.",
        "granted" => "Reader added.",
        "revoked" => "Reader removed.",
        "folder" => "Folder added. The next scan reads it.",
        "scan" => "Scan started. This page refreshes while it runs.",
        "admin" => "Admin rights saved.",
        "disabled" => "Account disabled; its sessions ended.",
        "enabled" => "Account enabled.",
        _ => return None,
    })
}

fn back(to: String, key: &str) -> Response {
    Redirect::to(&format!("{to}?done={key}")).into_response()
}

// ---------------------------------------------------------------------------
// Libraries.

#[derive(Template)]
#[template(path = "admin_libraries.html")]
struct LibrariesPage {
    nav: Option<Nav>,
    libraries: Vec<Summary>,
    notice: Option<&'static str>,
    error: Option<String>,
    name: String,
    folders: String,
}

pub async fn libraries_page(State(st): State<AppState>, AdminUser(me): AdminUser, Query(q): Query<Notice>) -> Response {
    match libraries::list(&st.pool).await {
        Ok(libraries) => render(&LibrariesPage {
            nav: Nav::of(&me.user),
            libraries,
            notice: notice(&q),
            error: None,
            name: String::new(),
            folders: String::new(),
        }),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
pub struct NewLibrary {
    name: String,
    folders: String,
}

pub async fn create_library(
    State(st): State<AppState>,
    AdminUser(me): AdminUser,
    Form(f): Form<NewLibrary>,
) -> Response {
    let folders: Vec<&str> = f.folders.lines().collect();
    match libraries::create(&st.pool, &st.scan.cache_dir, &f.name, &folders).await {
        Ok(id) => back(format!("/admin/libraries/{id}"), "library-created"),
        Err(LibraryError::Db(e)) => internal(e),
        Err(e) => match libraries::list(&st.pool).await {
            Ok(libraries) => render_status(
                StatusCode::UNPROCESSABLE_ENTITY,
                &LibrariesPage {
                    nav: Nav::of(&me.user),
                    libraries,
                    notice: None,
                    error: Some(e.to_string()),
                    name: f.name,
                    folders: f.folders,
                },
            ),
            Err(e) => internal(e),
        },
    }
}

#[derive(Template)]
#[template(path = "admin_library.html")]
struct LibraryPage {
    nav: Option<Nav>,
    d: Detail,
    users: Vec<Listed>,
    notice: Option<&'static str>,
    error: Option<String>,
    rg: crate::jobs::Progress,
}

impl LibraryPage {
    fn is_owner(&self, id: &i64) -> bool {
        self.d.summary.owner_id == Some(*id)
    }

    /// Accounts that could get a grant: not the owner, not a reader yet.
    fn grantable(&self) -> Vec<&Listed> {
        self.users
            .iter()
            .filter(|u| self.d.summary.owner_id != Some(u.id) && !self.d.grantees.iter().any(|g| g.id == u.id))
            .collect()
    }
}

async fn library_view(
    st: &AppState,
    me: &crate::web::session::WebUser,
    id: i64,
    notice: Option<&'static str>,
    error: Option<String>,
) -> Response {
    let d = match libraries::detail(&st.pool, id).await {
        Ok(d) => d,
        Err(LibraryError::NotFound) => {
            return super::error_page(StatusCode::NOT_FOUND, Nav::of(&me.user), "Not here", "No such library.");
        }
        Err(e) => return internal(e),
    };
    let users = match accounts::list(&st.pool).await {
        Ok(u) => u,
        Err(e) => return internal(e),
    };
    let rg = match crate::jobs::progress(&st.pool, id).await {
        Ok(p) => p,
        Err(e) => return internal(e),
    };
    let status = if error.is_some() { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::OK };
    render_status(status, &LibraryPage { nav: Nav::of(&me.user), d, users, notice, error, rg })
}

pub async fn library_page(
    State(st): State<AppState>,
    AdminUser(me): AdminUser,
    Path(id): Path<i64>,
    Query(q): Query<Notice>,
) -> Response {
    library_view(&st, &me, id, notice(&q), None).await
}

/// The outcome of a library form: back to the page, or the page with why.
async fn library_result(
    st: &AppState,
    me: &crate::web::session::WebUser,
    id: i64,
    r: Result<(), LibraryError>,
    key: &str,
) -> Response {
    match r {
        Ok(()) => back(format!("/admin/libraries/{id}"), key),
        Err(LibraryError::Db(e)) => internal(e),
        Err(e) => library_view(st, me, id, None, Some(e.to_string())).await,
    }
}

#[derive(Deserialize)]
pub struct OwnerForm {
    /// An account id, or empty for no owner.
    owner: String,
}

pub async fn set_owner(
    State(st): State<AppState>,
    AdminUser(me): AdminUser,
    Path(id): Path<i64>,
    Form(f): Form<OwnerForm>,
) -> Response {
    let owner = if f.owner.is_empty() { None } else { f.owner.parse().ok() };
    let r = match (f.owner.is_empty(), owner) {
        (false, None) => Err(LibraryError::NotFound),
        _ => libraries::set_owner(&st.pool, id, owner).await,
    };
    library_result(&st, &me, id, r, "owner").await
}

#[derive(Deserialize)]
pub struct UserForm {
    user: i64,
}

pub async fn grant(
    State(st): State<AppState>,
    AdminUser(me): AdminUser,
    Path(id): Path<i64>,
    Form(f): Form<UserForm>,
) -> Response {
    let r = libraries::grant(&st.pool, id, f.user).await;
    library_result(&st, &me, id, r, "granted").await
}

pub async fn revoke(
    State(st): State<AppState>,
    AdminUser(me): AdminUser,
    Path((id, user)): Path<(i64, i64)>,
) -> Response {
    let r = libraries::revoke(&st.pool, id, user).await;
    library_result(&st, &me, id, r, "revoked").await
}

#[derive(Deserialize)]
pub struct FolderForm {
    folder: String,
}

pub async fn add_folder(
    State(st): State<AppState>,
    AdminUser(me): AdminUser,
    Path(id): Path<i64>,
    Form(f): Form<FolderForm>,
) -> Response {
    let r = libraries::add_folder(&st.pool, &st.scan.cache_dir, id, &f.folder).await;
    library_result(&st, &me, id, r, "folder").await
}

/// Start a scan in the background; the library page follows its progress.
pub async fn scan_now(State(st): State<AppState>, AdminUser(me): AdminUser, Path(id): Path<i64>) -> Response {
    let exists: Result<Option<i64>, _> =
        sqlx::query_scalar("SELECT id FROM libraries WHERE id = $1").bind(id).fetch_optional(&st.pool).await;
    match exists {
        Ok(Some(_)) => {}
        Ok(None) => return super::error_page(StatusCode::NOT_FOUND, Nav::of(&me.user), "Not here", "No such library."),
        Err(e) => return internal(e),
    }
    let (pool, settings) = (st.pool.clone(), st.scan.clone());
    tokio::spawn(async move {
        match scan::scan_library(&pool, id, &settings).await {
            Ok(o) => tracing::info!(library = id, ?o, "scan from the admin page"),
            Err(e) => tracing::warn!(library = id, error = %format!("{e:#}"), "scan from the admin page failed"),
        }
    });
    back(format!("/admin/libraries/{id}"), "scan")
}

// ---------------------------------------------------------------------------
// Accounts.

#[derive(Template)]
#[template(path = "admin_users.html")]
struct UsersPage {
    nav: Option<Nav>,
    me: i64,
    users: Vec<Listed>,
    notice: Option<&'static str>,
    error: Option<String>,
    name: String,
    display_name: String,
}

async fn users_view(
    st: &AppState,
    me: &crate::web::session::WebUser,
    notice: Option<&'static str>,
    error: Option<String>,
    name: String,
    display_name: String,
) -> Response {
    match accounts::list(&st.pool).await {
        Ok(users) => {
            let status = if error.is_some() { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::OK };
            render_status(
                status,
                &UsersPage { nav: Nav::of(&me.user), me: me.user.id, users, notice, error, name, display_name },
            )
        }
        Err(e) => internal(e),
    }
}

pub async fn users_page(State(st): State<AppState>, AdminUser(me): AdminUser, Query(q): Query<Notice>) -> Response {
    users_view(&st, &me, notice(&q), None, String::new(), String::new()).await
}

#[derive(Template)]
#[template(path = "issued.html")]
struct IssuedPage {
    nav: Option<Nav>,
    name: String,
    passphrase: String,
    created: bool,
}

#[derive(Deserialize)]
pub struct NewUser {
    name: String,
    display_name: String,
    admin: Option<String>,
}

pub async fn create_user(State(st): State<AppState>, AdminUser(me): AdminUser, Form(f): Form<NewUser>) -> Response {
    match accounts::create(&st.pool, &f.name, &f.display_name, f.admin.is_some()).await {
        Ok((u, passphrase)) => {
            no_store(render(&IssuedPage { nav: Nav::of(&me.user), name: u.name, passphrase, created: true }))
        }
        Err(AccountError::Db(e)) => internal(e),
        Err(e) => users_view(&st, &me, None, Some(e.to_string()), f.name, f.display_name).await,
    }
}

pub async fn reset_user(State(st): State<AppState>, AdminUser(me): AdminUser, Path(id): Path<i64>) -> Response {
    let name: Option<String> =
        match sqlx::query_scalar("SELECT name FROM users WHERE id = $1").bind(id).fetch_optional(&st.pool).await {
            Ok(n) => n,
            Err(e) => return internal(e),
        };
    let Some(name) = name else {
        return super::error_page(StatusCode::NOT_FOUND, Nav::of(&me.user), "Not here", "No such account.");
    };
    match accounts::reset_passphrase(&st.pool, id).await {
        Ok(passphrase) => no_store(render(&IssuedPage { nav: Nav::of(&me.user), name, passphrase, created: false })),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
pub struct SwitchForm {
    value: String,
}

pub async fn set_admin(
    State(st): State<AppState>,
    AdminUser(me): AdminUser,
    Path(id): Path<i64>,
    Form(f): Form<SwitchForm>,
) -> Response {
    match accounts::set_admin(&st.pool, me.user.id, id, f.value == "on").await {
        Ok(()) => back("/admin/users".into(), "admin"),
        Err(AccountError::Db(e)) => internal(e),
        Err(e) => users_view(&st, &me, None, Some(e.to_string()), String::new(), String::new()).await,
    }
}

pub async fn set_disabled(
    State(st): State<AppState>,
    AdminUser(me): AdminUser,
    Path(id): Path<i64>,
    Form(f): Form<SwitchForm>,
) -> Response {
    let disable = f.value == "on";
    match accounts::set_disabled(&st.pool, me.user.id, id, disable).await {
        Ok(()) => back("/admin/users".into(), if disable { "disabled" } else { "enabled" }),
        Err(AccountError::Db(e)) => internal(e),
        Err(e) => users_view(&st, &me, None, Some(e.to_string()), String::new(), String::new()).await,
    }
}

/// "3 min ago", "just now": how long since `t`.
fn ago(t: std::time::SystemTime) -> String {
    let s = t.elapsed().map(|d| d.as_secs()).unwrap_or(0);
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86_399 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86_400),
    }
}

#[derive(Template)]
#[template(path = "admin_lyrics.html")]
struct LyricsPage {
    nav: Option<Nav>,
    job: crate::lyrics::JobStatus,
    url: String,
    o: crate::lyrics::Overview,
    last_answer: String,
    last_error: Option<(String, String)>,
}

/// The lyrics lookups at LRCLIB (decision 86): what is waiting, what came
/// back lately, the job's last error. Admins only: it lists every library.
pub async fn lyrics_page(State(st): State<AppState>, AdminUser(me): AdminUser) -> Response {
    let job = crate::lyrics::job_status();
    let o = match crate::lyrics::overview(&st.pool, &st.timezone).await {
        Ok(o) => o,
        Err(e) => return internal(e),
    };
    render(&LyricsPage {
        nav: Nav::of(&me.user),
        url: if job.url.is_empty() { "lrclib.net".into() } else { job.url.clone() },
        last_answer: job.last_answer.map(ago).unwrap_or_else(|| "none since the server started".into()),
        last_error: job.last_error.clone().map(|(t, e)| (ago(t), e)),
        job,
        o,
    })
}
