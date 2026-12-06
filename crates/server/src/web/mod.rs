//! The web app. Step 4: sign-in, settings, the admin pages, and a home page
//! listing the libraries you read. The design system and the shell with the
//! player arrive in step 5; until then the pages use a small semantic
//! stylesheet.
//!
//! Security: strict CSP (nothing external, no inline script or style),
//! cross-site writes refused, `HttpOnly` `SameSite=Strict` session cookies.

mod admin;
mod api;
mod artists;
mod auth;
mod browse;
mod devices;
mod edit;
mod friends;
mod issues;
mod lastfm;
mod manage;
mod playlists;
pub mod session;
mod smart;
mod song_lyrics;
mod stats;
mod stream;
pub mod v1;
mod wrapped;
mod writes;

use std::net::SocketAddr;
use std::sync::LazyLock;

use askama::Template;
use axum::Router;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ETAG, HOST, IF_NONE_MATCH, ORIGIN};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use sha2::{Digest, Sha256};

use crate::AppState;

pub fn routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/", get(browse::home))
        .route("/albums", get(browse::albums))
        .route("/albums/{id}", get(browse::album))
        .route("/artists", get(browse::artists))
        .route("/artists/{id}", get(browse::artist))
        .route("/search", get(browse::search))
        .route("/login", get(auth::login_page).post(auth::login))
        .route("/logout", post(auth::logout))
        .route("/settings", get(auth::settings_page).post(auth::change_passphrase))
        .route("/settings/theme", post(auth::set_theme))
        .route("/settings/playback", post(auth::set_playback))
        .route("/settings/stats", post(stats::set_scope))
        .route("/settings/recommendations", post(auth::set_recommendations))
        .route("/settings/devices", get(devices::page))
        .route("/settings/devices/code", post(devices::enter))
        .route("/settings/devices/answer", post(devices::answer))
        .route("/settings/devices/{id}/rename", post(devices::rename))
        .route("/settings/devices/{id}/revoke", post(devices::revoke))
        .route("/stats", get(stats::mine))
        .route("/stats/{id}", get(stats::theirs))
        .route("/wrapped", get(wrapped::latest))
        .route("/wrapped/{year}", get(wrapped::mine))
        .route("/wrapped/{year}/playlist", post(wrapped::save))
        .route("/wrapped/{year}/summary.png", get(wrapped::image))
        .route("/wrapped/{year}/{id}", get(wrapped::theirs))
        .route("/settings/lastfm/connect", get(lastfm::connect))
        .route("/settings/lastfm/callback", get(lastfm::callback))
        .route("/settings/lastfm/disconnect", post(lastfm::disconnect))
        .route("/api/queue/album/{id}", get(api::album))
        .route("/api/queue/tracks", get(api::tracks))
        .route("/api/lyrics/{id}", get(api::lyrics))
        .route("/api/listens", post(api::listens))
        .route("/api/now-playing", post(api::now_playing))
        .route("/api/likes", post(api::like))
        .route("/api/likes/track/{id}", get(api::liked_track))
        .route("/liked", get(browse::liked))
        .route("/api/playlists", get(playlists::api_editable).post(playlists::api_create))
        .route("/api/playlists/{id}/tracks", post(playlists::api_add))
        .route("/playlists", get(playlists::list).post(playlists::create))
        .route("/playlists/smart", post(smart::create))
        .route("/playlists/smart/new", get(smart::new))
        .route("/smart/editor", post(smart::redraw))
        .route("/smart/preview", post(smart::preview_part))
        .route("/playlists/{id}/rules", get(smart::edit).post(smart::save))
        .route("/playlists/{id}", get(playlists::show))
        .route("/playlists/{id}/rename", post(playlists::rename))
        .route("/playlists/{id}/share", post(playlists::share))
        .route("/friends", get(friends::page).post(friends::request))
        .route("/friends/{id}/accept", post(friends::accept))
        .route("/friends/{id}/remove", post(friends::remove))
        .route("/playlists/{id}/delete", post(playlists::delete))
        .route("/playlists/{id}/entries/{entry}/remove", post(playlists::remove))
        .route("/playlists/{id}/entries/{entry}/move", post(playlists::move_entry))
        .route("/tracks/{id}/lyrics", get(song_lyrics::page).post(song_lyrics::save))
        .route("/tracks/{id}/lyrics/lookup", post(song_lyrics::lookup))
        .route("/tracks/{id}/lyrics/use", post(song_lyrics::use_match))
        .route("/tracks/{id}/lyrics/forget", post(song_lyrics::forget))
        .route("/api/lyrics/{id}/lookup", post(api::lyrics_lookup))
        .route("/design", get(auth::design))
        .route("/selection", post(edit::select))
        .route("/selection/clear", post(edit::clear_selection))
        .route("/edit", get(edit::edit).post(edit::edit_submit))
        .route("/edit/helpers/{name}", post(edit::helper))
        .route(
            "/edit/cover",
            post(edit::upload_cover)
                .layer(axum::extract::DefaultBodyLimit::max(crate::art::MAX_SOURCE_BYTES + 64 * 1024)),
        )
        .route("/edits", get(manage::old_edits))
        .route("/manage", get(manage::index))
        .route("/libraries/{id}", get(manage::overview))
        .route("/libraries/{id}/edits", get(manage::edits))
        .route("/libraries/{id}/lyrics", get(manage::lyrics))
        .route("/libraries/{id}/lyrics/again", post(manage::lyrics_again))
        .route("/libraries/{id}/replaygain", get(manage::replaygain))
        .route("/libraries/{id}/artists", get(artists::page))
        .route("/libraries/{id}/artists/stage", post(artists::stage))
        .route("/libraries/{id}/artists/{artist}/pick", post(artists::pick))
        .route("/libraries/{id}/artists/{artist}/again", post(artists::again))
        .route("/libraries/{id}/artists/{artist}/use", post(artists::use_theirs))
        .route("/libraries/{id}/artists/{artist}/keep", post(artists::keep))
        .route("/libraries/{id}/issues", get(issues::page))
        .route("/libraries/{id}/compare", get(issues::compare))
        .route("/libraries/{id}/replaygain/source", post(issues::rg_source))
        .route("/libraries/{id}/replaygain/measure", post(issues::rg_measure))
        .route("/libraries/{id}/missing/{track}", get(issues::missing))
        .route("/libraries/{id}/missing/{track}/relink", post(issues::relink))
        .route("/libraries/{id}/missing/{track}/purge", post(issues::purge))
        .route("/libraries/{id}/write", get(writes::show).post(writes::write))
        .route("/libraries/{id}/write/batches/{batch}/undo", post(writes::undo))
        .route("/libraries/{id}/write/lyrics", post(writes::write_lyrics))
        .route("/libraries/{id}/write/runs/{run}/stop", post(writes::stop))
        .route("/libraries/{id}/cleanup", get(writes::cleanup_show).post(writes::cleanup))
        .route("/changesets/{id}", get(edit::changeset))
        .route("/changesets/{id}/apply", post(edit::apply))
        .route("/changesets/{id}/remove", post(edit::remove))
        .route("/changesets/{id}/stale", post(edit::restage))
        .route("/changesets/{id}/discard", post(edit::discard))
        .route("/changesets/{id}/revert", post(edit::revert))
        .route("/admin", get(admin::libraries_page).post(admin::create_library))
        .route("/admin/libraries/{id}", get(admin::library_page))
        .route("/admin/libraries/{id}/owner", post(admin::set_owner))
        .route("/admin/libraries/{id}/grants", post(admin::grant))
        .route("/admin/libraries/{id}/grants/{user}/revoke", post(admin::revoke))
        .route("/admin/libraries/{id}/folders", post(admin::add_folder))
        .route("/admin/libraries/{id}/scan", post(admin::scan_now))
        .route("/admin/users", get(admin::users_page).post(admin::create_user))
        .route("/admin/lyrics", get(admin::lyrics_page))
        .route("/admin/users/{id}/reset", post(admin::reset_user))
        .route("/admin/users/{id}/admin", post(admin::set_admin))
        .route("/admin/users/{id}/disabled", post(admin::set_disabled))
        .route("/static/app.css", get(|h: HeaderMap| asset(h, &CSS, "text/css; charset=utf-8")))
        .route("/static/icon.svg", get(|h: HeaderMap| asset(h, &ICON, "image/svg+xml")))
        .route("/static/app.js", get(|h: HeaderMap| asset(h, &JS, "text/javascript; charset=utf-8")))
        .route("/static/player.js", get(|h: HeaderMap| asset(h, &PLAYER, "text/javascript; charset=utf-8")))
        .route("/static/htmx.min.js", get(|h: HeaderMap| asset(h, &HTMX, "text/javascript; charset=utf-8")))
        .fallback(not_found)
        .layer(axum::extract::DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
}

/// Audio and cover images: the same guard and session, no compression.
pub fn media_routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/art/{hash}/{size}", get(browse::cover))
        .route("/stream/{id}/{kind}", get(stream::stream))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
}

/// An embedded static file with its ETag, computed once.
pub struct Asset {
    body: &'static [u8],
    etag: String,
}

fn embed(body: &'static [u8]) -> Asset {
    let hex: String = Sha256::digest(body).iter().take(8).map(|b| format!("{b:02x}")).collect();
    Asset { body, etag: format!("\"{hex}\"") }
}

static CSS: LazyLock<Asset> = LazyLock::new(|| embed(include_bytes!("../../static/app.css")));
static ICON: LazyLock<Asset> = LazyLock::new(|| embed(include_bytes!("../../static/icon.svg")));
static JS: LazyLock<Asset> = LazyLock::new(|| embed(include_bytes!("../../static/app.js")));
static PLAYER: LazyLock<Asset> = LazyLock::new(|| embed(include_bytes!("../../static/player.js")));
/// htmx 2.0.11, vendored; sha256 in AGENTS.md (decision 31).
static HTMX: LazyLock<Asset> = LazyLock::new(|| embed(include_bytes!("../../static/htmx.min.js")));

async fn not_found(user: Option<session::WebUser>) -> Response {
    let nav = user.as_ref().and_then(|u| Nav::of(&u.user));
    error_page(StatusCode::NOT_FOUND, nav, "Not here", "There is no page at this address.")
}

/// `no-cache` + ETag: a deploy is picked up on the next page view, every
/// other view is a 304.
async fn asset(headers: HeaderMap, a: &Asset, content_type: &'static str) -> Response {
    let etag = HeaderValue::from_str(&a.etag).expect("hex etag");
    let common = [(CACHE_CONTROL, HeaderValue::from_static("no-cache")), (ETAG, etag)];
    if headers.get(IF_NONE_MATCH).is_some_and(|v| v.as_bytes() == a.etag.as_bytes()) {
        return (StatusCode::NOT_MODIFIED, common).into_response();
    }
    (common, [(CONTENT_TYPE, HeaderValue::from_static(content_type))], a.body).into_response()
}

/// Shown under Settings, About.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where the source of this build lives (AGPL section 13: everyone who uses
/// the server over the network is offered its source). A fork that changes
/// the code points this at its own repository.
pub const SOURCE_URL: &str = "https://github.com/xblackbytesx/cdrack-server";

/// The license's text, linked beside the source. Outside addresses live
/// here, not in templates, which the UI rules keep free of them.
pub const LICENSE_URL: &str = "https://www.gnu.org/licenses/agpl-3.0.html";

/// Nothing external: every byte the pages use comes from this server.
pub const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
     media-src 'self' blob:; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'";

/// Whether a write comes from our own pages: the `Origin` must name this
/// host; without an `Origin`, `Sec-Fetch-Site` must say same-origin. A
/// request with neither is refused (every browser sends one of them).
fn same_origin(headers: &HeaderMap) -> bool {
    if let Some(origin) = headers.get(ORIGIN).and_then(|v| v.to_str().ok()) {
        let host = headers.get(HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
        return !host.is_empty() && origin.split_once("://").map(|(_, h)| h) == Some(host);
    }
    matches!(headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()), Some("same-origin" | "none"))
}

/// Refuses cross-site writes (`SameSite=Strict` already stops most CSRF;
/// this is the second lock) and sets the security headers.
async fn guard(State(_): State<AppState>, req: Request, next: Next) -> Response {
    if !matches!(*req.method(), Method::GET | Method::HEAD) && !same_origin(req.headers()) {
        return (StatusCode::FORBIDDEN, "cross-site request refused").into_response();
    }
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert("content-security-policy", HeaderValue::from_static(CSP));
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    // Not `no-referrer`: under it browsers send `Origin: null` on form
    // posts, which the check above refuses.
    h.insert("referrer-policy", HeaderValue::from_static("same-origin"));
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    // Nothing here is public (decision 14): keep it out of search engines.
    h.insert("x-robots-tag", HeaderValue::from_static("noindex, nofollow"));
    resp
}

/// Render a page; a template failure is a logged 500, never a leak.
pub fn render<T: Template>(t: &T) -> Response {
    match t.render() {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "template");
            (StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong.").into_response()
        }
    }
}

/// Render with a status (a refused form).
pub fn render_status<T: Template>(status: StatusCode, t: &T) -> Response {
    let mut r = render(t);
    if r.status() == StatusCode::OK {
        *r.status_mut() = status;
    }
    r
}

/// Pages that show a secret once (an issued passphrase): never cached.
pub fn no_store(mut r: Response) -> Response {
    r.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// An internal failure: logged, and a plain message for the person.
pub fn internal(e: impl std::fmt::Display) -> Response {
    tracing::error!(error = %e, "web");
    error_page(StatusCode::INTERNAL_SERVER_ERROR, None, "Something went wrong", "Try again in a moment.")
}

/// The client's address for login throttling: the connection's peer, or
/// with `CDRACK_BEHIND_PROXY` the right-most `X-Forwarded-For` entry.
pub fn client_addr(st: &AppState, headers: &HeaderMap, extensions: &axum::http::Extensions) -> String {
    if st.behind_proxy
        && let Some(ip) = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit(',').next())
            .map(str::trim)
            .filter(|v| !v.is_empty())
    {
        return ip.to_string();
    }
    extensions.get::<ConnectInfo<SocketAddr>>().map_or_else(|| "unknown".into(), |c| c.0.ip().to_string())
}

/// What the navigation shows.
pub struct Nav {
    pub user_id: i64,
    pub display_name: String,
    pub is_admin: bool,
    /// Owns a library: the editor's pages are in the navigation.
    pub owns_library: bool,
    /// Friend requests waiting (a badge on Friends).
    pub friend_requests: i64,
    /// Connected to Last.fm: the player sends now playing.
    pub lastfm: bool,
    /// `dark` or `light` when the person chose one; None follows the system.
    pub theme: Option<String>,
    /// Playback settings, handed to the player island.
    pub quality: String,
    pub replay_gain: String,
}

impl Nav {
    pub fn of(u: &crate::accounts::User) -> Option<Nav> {
        Some(Nav {
            user_id: u.id,
            display_name: u.display_name.clone(),
            is_admin: u.is_admin,
            owns_library: u.owns_library,
            friend_requests: u.friend_requests,
            lastfm: u.lastfm,
            theme: (u.theme != "system").then(|| u.theme.clone()),
            quality: u.quality.clone(),
            replay_gain: u.replay_gain.clone(),
        })
    }
}

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorPage<'a> {
    nav: Option<Nav>,
    title: &'a str,
    message: &'a str,
}

/// A full page for an error, so a boosted swap always finds `#main`.
pub fn error_page(status: StatusCode, nav: Option<Nav>, title: &str, message: &str) -> Response {
    render_status(status, &ErrorPage { nav, title, message })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.insert(*k, HeaderValue::from_static(v));
        }
        m
    }

    #[test]
    fn origin_rules() {
        assert!(same_origin(&h(&[("host", "music.example"), ("origin", "https://music.example")])));
        assert!(!same_origin(&h(&[("host", "music.example"), ("origin", "https://evil.example")])));
        assert!(!same_origin(&h(&[("host", "music.example"), ("origin", "null")])));
        assert!(same_origin(&h(&[("host", "music.example"), ("sec-fetch-site", "same-origin")])));
        assert!(!same_origin(&h(&[("host", "music.example"), ("sec-fetch-site", "cross-site")])));
        assert!(!same_origin(&h(&[("host", "music.example")])), "neither header: refused");
        assert!(!same_origin(&h(&[("origin", "https://")])));
    }
}
