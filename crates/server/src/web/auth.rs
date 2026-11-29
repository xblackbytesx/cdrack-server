//! Sign-in, sign-out, the home page and the passphrase setting.

use std::time::Instant;

use askama::Template;
use axum::extract::{Form, Query, State};
use axum::http::header::{LOCATION, SET_COOKIE};
use axum::http::{Extensions, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::session::{self, WebUser};
use super::{Nav, client_addr, internal, render, render_status};
use crate::throttle::{PER_ACCOUNT, PER_ADDRESS};
use crate::{AppState, accounts};

#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage {
    nav: Option<Nav>,
    name: String,
    error: Option<String>,
}

pub async fn login_page(user: Option<WebUser>) -> Response {
    if user.is_some() {
        return Redirect::to("/").into_response();
    }
    render(&LoginPage { nav: None, name: String::new(), error: None })
}

#[derive(Deserialize)]
pub struct LoginForm {
    name: String,
    passphrase: String,
}

pub async fn login(
    State(st): State<AppState>,
    headers: HeaderMap,
    ext: Extensions,
    Form(f): Form<LoginForm>,
) -> Response {
    let now = Instant::now();
    let addr_key = format!("addr:{}", client_addr(&st, &headers, &ext));
    let acct_key = format!("acct:{}", f.name.trim().to_ascii_lowercase());
    let refuse = |status: StatusCode, msg: &str| {
        render_status(status, &LoginPage { nav: None, name: f.name.trim().to_string(), error: Some(msg.into()) })
    };
    if st.throttle.blocked(&addr_key, PER_ADDRESS, now) || st.throttle.blocked(&acct_key, PER_ACCOUNT, now) {
        return refuse(StatusCode::TOO_MANY_REQUESTS, "Too many attempts. Wait a quarter of an hour and try again.");
    }
    match accounts::check_login(&st.pool, &f.name, &f.passphrase).await {
        Ok(Some(user)) => {
            st.throttle.clear(&acct_key);
            match accounts::start_session(&st.pool, user.id).await {
                Ok(token) => (
                    StatusCode::SEE_OTHER,
                    [(SET_COOKIE, session::session_cookie(&token, st.cookie_secure)), (LOCATION, "/".to_string())],
                )
                    .into_response(),
                Err(e) => internal(e),
            }
        }
        Ok(None) => {
            st.throttle.fail(&addr_key, now);
            st.throttle.fail(&acct_key, now);
            refuse(StatusCode::UNAUTHORIZED, "That name and passphrase do not match.")
        }
        Err(e) => internal(e),
    }
}

pub async fn logout(State(st): State<AppState>, user: Option<WebUser>) -> Response {
    if let Some(u) = user
        && let Err(e) = accounts::end_session(&st.pool, &u.token).await
    {
        return internal(e);
    }
    (StatusCode::SEE_OTHER, [(SET_COOKIE, session::clear_cookie(st.cookie_secure)), (LOCATION, "/login".to_string())])
        .into_response()
}

const THEMES: &[(&str, &str)] = &[("system", "Follow the system"), ("dark", "Dark"), ("light", "Light")];

const QUALITIES: &[(&str, &str)] = &[
    ("original", "Original (lossless, gapless)"),
    ("opus", "Opus 160 kbps (saves data, not gapless)"),
    ("mp3", "MP3 320 kbps (saves data, not gapless)"),
];
const REPLAY_GAINS: &[(&str, &str)] = &[
    ("off", "Off"),
    ("track", "Track: every track at the same loudness"),
    ("album", "Album: keeps the album's own dynamics"),
    ("auto", "Auto: album when playing an album, else track"),
];

#[derive(Template)]
#[template(path = "settings.html")]
struct SettingsPage {
    nav: Option<Nav>,
    name: String,
    theme: String,
    themes: &'static [(&'static str, &'static str)],
    quality: String,
    qualities: &'static [(&'static str, &'static str)],
    replay_gain: String,
    replay_gains: &'static [(&'static str, &'static str)],
    notice: Option<&'static str>,
    error: Option<String>,
    /// Shown when the server offers Last.fm.
    lastfm: Option<LastfmView>,
    /// Who may open this person's stats dashboard.
    stats_scope: String,
    /// Home greets this person (phase 6 step 0).
    greeting: bool,
    /// The operator turned recommendations on; this person also wants
    /// artists outside their libraries (decision 97).
    recommendations: bool,
    recommend_outside: bool,
}

struct LastfmView {
    connection: Option<crate::lastfm::Connection>,
}

impl SettingsPage {
    fn of(me: &WebUser, notice: Option<&'static str>, error: Option<String>) -> Self {
        SettingsPage {
            nav: Nav::of(&me.user),
            name: me.user.name.clone(),
            theme: me.user.theme.clone(),
            themes: THEMES,
            quality: me.user.quality.clone(),
            qualities: QUALITIES,
            replay_gain: me.user.replay_gain.clone(),
            replay_gains: REPLAY_GAINS,
            notice,
            error,
            lastfm: None,
            stats_scope: me.user.stats_scope.clone(),
            greeting: !me.user.hide_greeting,
            recommendations: true,
            recommend_outside: me.user.recommend_outside,
        }
    }
}

#[derive(Deserialize, Default)]
pub struct Done {
    done: Option<String>,
}

pub async fn settings_page(State(st): State<AppState>, me: WebUser, Query(q): Query<Done>) -> Response {
    let notice = match q.done.as_deref() {
        Some("theme") => Some("Look saved."),
        Some("playback") => Some("Playback saved. It applies to the next track you start."),
        Some("lastfm") => Some("Connected to Last.fm. What you play from now on is sent."),
        Some("lastfm-off") => Some("Disconnected from Last.fm. Nothing more is sent."),
        Some("stats") => Some("Saved who may see your stats."),
        Some("recommendations") => Some("Recommendations saved."),
        _ => None,
    };
    let mut page = SettingsPage::of(&me, notice, None);
    page.recommendations = st.recommendations;
    if st.lastfm.is_some() {
        match crate::lastfm::connection(&st.pool, me.user.id).await {
            Ok(connection) => page.lastfm = Some(LastfmView { connection }),
            Err(e) => return internal(e),
        }
    }
    render(&page)
}

#[derive(Deserialize)]
pub struct RecommendForm {
    /// The "Not in your library" box: present when ticked.
    outside: Option<String>,
}

/// The person's opt-in for artists outside their libraries (decision 97).
pub async fn set_recommendations(State(st): State<AppState>, me: WebUser, Form(f): Form<RecommendForm>) -> Response {
    match crate::recommend::set_outside(&st.pool, me.user.id, f.outside.is_some()).await {
        Ok(()) => Redirect::to("/settings?done=recommendations").into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
pub struct ThemeForm {
    theme: String,
    /// The "Greet me on Home" box: present when ticked.
    greeting: Option<String>,
}

pub async fn set_theme(State(st): State<AppState>, me: WebUser, Form(f): Form<ThemeForm>) -> Response {
    let saved = match accounts::set_theme(&st.pool, me.user.id, &f.theme).await {
        Ok(()) => accounts::set_greeting(&st.pool, me.user.id, f.greeting.is_some()).await,
        Err(e) => Err(e),
    };
    match saved {
        Ok(()) => Redirect::to("/settings?done=theme").into_response(),
        Err(accounts::AccountError::Db(e)) => internal(e),
        Err(_) => render_status(
            StatusCode::UNPROCESSABLE_ENTITY,
            &SettingsPage::of(&me, None, Some("Pick one of the themes.".into())),
        ),
    }
}

#[derive(Deserialize)]
pub struct PlaybackForm {
    quality: String,
    replay_gain: String,
}

pub async fn set_playback(State(st): State<AppState>, me: WebUser, Form(f): Form<PlaybackForm>) -> Response {
    match accounts::set_playback(&st.pool, me.user.id, &f.quality, &f.replay_gain).await {
        // The form posts without htmx: a full load, so the player island
        // picks up the new settings.
        Ok(()) => Redirect::to("/settings?done=playback").into_response(),
        Err(accounts::AccountError::Db(e)) => internal(e),
        Err(_) => render_status(
            StatusCode::UNPROCESSABLE_ENTITY,
            &SettingsPage::of(&me, None, Some("Pick one of the choices.".into())),
        ),
    }
}

#[derive(Template)]
#[template(path = "design.html")]
struct DesignPage {
    nav: Option<Nav>,
    roles: &'static [&'static str],
    samples: &'static [(&'static str, &'static str, &'static str)],
    steps: &'static [i32],
}

/// The living reference of decision 18: every role, size and component in
/// the reader's theme.
pub async fn design(me: WebUser) -> Response {
    render(&DesignPage {
        nav: Nav::of(&me.user),
        roles: &[
            "canvas",
            "surface",
            "surface-raised",
            "surface-sunken",
            "text",
            "text-muted",
            "line",
            "brand",
            "focus",
            "positive",
            "danger",
            "accent-wash",
        ],
        samples: &[
            ("#b3261e", "Red Album", "Sample Artist"),
            ("#1b5e20", "Green Fields", "Sample Band"),
            ("#0d47a1", "Blue Hour", "Sample Trio"),
            ("#6a1b9a", "Violet Nights", "Various Artists"),
            ("#8d6e00", "Golden Years", "Sample Singer"),
            ("#37474f", "Grey Matter", "Sample Quartet"),
        ],
        steps: &[5, 4, 3, 2, 1, 0, -1],
    })
}

#[derive(Deserialize)]
pub struct PassphraseForm {
    current: String,
    new: String,
    confirm: String,
}

pub async fn change_passphrase(State(st): State<AppState>, me: WebUser, Form(f): Form<PassphraseForm>) -> Response {
    match accounts::change_passphrase(&st.pool, me.user.id, &me.token, &f.current, &f.new, &f.confirm).await {
        Ok(()) => render(&SettingsPage::of(&me, Some("Passphrase changed."), None)),
        Err(accounts::AccountError::Db(e)) => internal(e),
        Err(e) => render_status(StatusCode::UNPROCESSABLE_ENTITY, &SettingsPage::of(&me, None, Some(e.to_string()))),
    }
}
