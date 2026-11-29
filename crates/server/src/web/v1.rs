//! `/api/v1`, the phone's API (decisions 60 and 61). Authenticated by a
//! device's bearer token only: cookies are never read here, so the
//! Origin check of the pages (decision 30) does not apply (a token is not
//! sent by a browser on its own). Answers are JSON, refusals
//! `cdrack_core::api::ApiError`. Types live in `cdrack_core::api`;
//! `docs/api-v1.md` describes them.

use std::time::Instant;

use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequestParts, Path, Query, Request, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, WWW_AUTHENTICATE};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use cdrack_core::api::{self, ApiError, PairingRequest, PollRequest};

use crate::AppState;
use crate::devices::{self, DeviceError, DeviceUser};

/// Codes a client address may ask for per throttle window (15 minutes).
pub const PAIRINGS_PER_ADDRESS: u32 = 10;

/// The JSON calls (compressed by the caller's layer).
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/pairings", post(start_pairing))
        .route("/api/v1/pairings/poll", post(poll))
        .route("/api/v1/me", get(me))
        .route("/api/v1/me/unpair", post(unpair))
        .route("/api/v1/sync", get(sync))
        .route("/api/v1/likes", get(likes).post(like))
        .route("/api/v1/playlists", post(create_playlist))
        .route("/api/v1/playlists/{id}", get(playlist))
        .route("/api/v1/playlists/{id}/tracks", post(add_tracks))
        .route("/api/v1/playlists/{id}/rename", post(rename_playlist))
        .route("/api/v1/playlists/{id}/delete", post(delete_playlist))
        .route("/api/v1/playlists/{id}/entries/{entry}/remove", post(remove_entry))
        .route("/api/v1/playlists/{id}/entries/{entry}/move", post(move_entry))
        .route("/api/v1/search", get(search))
        .route("/api/v1/recent", get(recent))
        .route("/api/v1/recommendations", get(recommendations))
        .route("/api/v1/listens", post(listens))
        .route("/api/v1/now-playing", post(now_playing))
        .route("/api/v1/lyrics/{id}", get(lyrics))
        .route("/api/v1/lyrics/{id}/lookup", post(lyrics_lookup))
        .route("/api/v1/tracks/{id}/file/{quality}", get(file))
        .route("/api/v1/wrapped", get(wrapped_years))
        .route("/api/v1/wrapped/{year}", get(wrapped_year))
        .route("/api/v1/wrapped/{year}/playlist", post(wrapped_playlist))
        .route("/api/v1/{*rest}", axum::routing::any(no_such))
        // Listen batches of 500 fit.
        .layer(axum::extract::DefaultBodyLimit::max(256 * 1024))
        .layer(middleware::from_fn(headers))
}

/// Audio and covers: never compressed (ranges stay byte-exact).
pub fn media_routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/tracks/{id}/stream/{quality}", get(stream))
        .route("/api/v1/art/{hash}/{size}", get(art))
        .route("/api/v1/wrapped/{year}/summary.png", get(wrapped_image))
        .layer(middleware::from_fn(media_headers))
}

async fn media_headers(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("x-robots-tag", HeaderValue::from_static("noindex, nofollow"));
    resp
}

/// Nothing here is cached or sniffed.
async fn headers(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("x-robots-tag", HeaderValue::from_static("noindex, nofollow"));
    resp
}

pub fn refuse(status: StatusCode, error: &str, message: &str) -> Response {
    (status, Json(ApiError { error: error.into(), message: message.into() })).into_response()
}

fn fail(e: impl std::fmt::Display) -> Response {
    tracing::error!(error = %e, "api v1");
    refuse(StatusCode::INTERNAL_SERVER_ERROR, "internal", "Something went wrong. Try again in a moment.")
}

fn bad_json(e: JsonRejection) -> Response {
    refuse(StatusCode::BAD_REQUEST, "bad_request", &e.body_text())
}

async fn no_such() -> Response {
    refuse(StatusCode::NOT_FOUND, "not_found", "There is no such API call.")
}

/// A request with a device's token. Anything else is 401.
pub struct Device(pub DeviceUser);

pub struct Unauthorized;

impl IntoResponse for Unauthorized {
    fn into_response(self) -> Response {
        let mut r = refuse(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "This device is not paired, or was removed. Pair it again.",
        );
        r.headers_mut().insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        r
    }
}

impl FromRequestParts<AppState> for Device {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, Self::Rejection> {
        let token = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
            .ok_or_else(|| Unauthorized.into_response())?;
        match devices::authenticate(&st.pool, token).await {
            Ok(Some(d)) => Ok(Device(d)),
            Ok(None) => Err(Unauthorized.into_response()),
            Err(e) => Err(fail(e)),
        }
    }
}

async fn start_pairing(State(st): State<AppState>, req: axum::extract::Request) -> Response {
    let (parts, body) = req.into_parts();
    let addr = format!("pair-ask:{}", super::client_addr(&st, &parts.headers, &parts.extensions));
    let now = Instant::now();
    if st.throttle.blocked(&addr, PAIRINGS_PER_ADDRESS, now) {
        return refuse(StatusCode::TOO_MANY_REQUESTS, "throttled", "Too many codes asked for. Try again later.");
    }
    let req = axum::extract::Request::from_parts(parts, body);
    let f: PairingRequest =
        match <Json<PairingRequest> as axum::extract::FromRequest<AppState>>::from_request(req, &st).await {
            Ok(Json(f)) => f,
            Err(e) => return bad_json(e),
        };
    // Every code asked for counts, not only failures.
    st.throttle.fail(&addr, now);
    match devices::start(&st.pool, &f.device_name).await {
        Ok(started) => (StatusCode::CREATED, Json(started)).into_response(),
        Err(e @ DeviceError::BadName) => refuse(StatusCode::UNPROCESSABLE_ENTITY, "bad_name", &e.to_string()),
        Err(e) => fail(e),
    }
}

async fn poll(State(st): State<AppState>, body: Result<Json<PollRequest>, JsonRejection>) -> Response {
    let Json(f) = match body {
        Ok(b) => b,
        Err(e) => return bad_json(e),
    };
    match devices::poll(&st.pool, &f.poll).await {
        Ok(answer) => Json(answer).into_response(),
        Err(e) => fail(e),
    }
}

async fn me(Device(d): Device) -> Response {
    Json(d.me()).into_response()
}

/// The phone forgets the server: its device goes, as if revoked.
async fn unpair(State(st): State<AppState>, Device(d): Device) -> Response {
    match devices::revoke(&st.pool, d.user.id, d.device.id).await {
        Ok(()) | Err(DeviceError::NotFound) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => fail(e),
    }
}

/// The libraries the account reads; the error is the response to send.
fn readable_or_fail(r: Result<Vec<i64>, crate::libraries::LibraryError>) -> Result<Vec<i64>, Box<Response>> {
    r.map_err(|e| Box::new(fail(e)))
}

fn not_found(what: &str) -> Response {
    refuse(StatusCode::NOT_FOUND, "not_found", what)
}

#[derive(serde::Deserialize, Default)]
pub struct SyncQuery {
    #[serde(default)]
    cursor: String,
}

/// One page of catalog changes (decision 59).
async fn sync(State(st): State<AppState>, Device(d): Device, Query(q): Query<SyncQuery>) -> Response {
    match crate::sync::page(&st.pool, d.user.id, &q.cursor, crate::sync::PAGE).await {
        Ok(p) => Json(p).into_response(),
        Err(e) => fail(e),
    }
}

async fn likes(State(st): State<AppState>, Device(d): Device) -> Response {
    let libs = match readable_or_fail(crate::libraries::readable(&st.pool, d.user.id).await) {
        Ok(l) => l,
        Err(r) => return *r,
    };
    let rows: Result<Vec<(Option<i64>, Option<i64>)>, _> = sqlx::query_as(
        "SELECT l.track_id, l.album_id FROM likes l \
         LEFT JOIN tracks t ON t.id = l.track_id LEFT JOIN albums a ON a.id = l.album_id \
         WHERE l.user_id = $1 AND coalesce(t.library_id, a.library_id) = ANY($2) ORDER BY l.created_at DESC",
    )
    .bind(d.user.id)
    .bind(&libs)
    .fetch_all(&st.pool)
    .await;
    match rows {
        Ok(rows) => Json(api::Likes {
            tracks: rows.iter().filter_map(|r| r.0).collect(),
            albums: rows.iter().filter_map(|r| r.1).collect(),
        })
        .into_response(),
        Err(e) => fail(e),
    }
}

async fn like(State(st): State<AppState>, Device(d): Device, body: Result<Json<api::Like>, JsonRejection>) -> Response {
    let Json(b) = match body {
        Ok(b) => b,
        Err(e) => return bad_json(e),
    };
    let target = match (b.track, b.album) {
        (Some(t), None) => crate::likes::Target::Track(t),
        (None, Some(a)) => crate::likes::Target::Album(a),
        _ => return refuse(StatusCode::BAD_REQUEST, "bad_request", "Name a track or an album."),
    };
    let libs = match readable_or_fail(crate::libraries::readable(&st.pool, d.user.id).await) {
        Ok(l) => l,
        Err(r) => return *r,
    };
    match crate::likes::set(&st.pool, d.user.id, &libs, target, b.liked).await {
        Ok(Some(liked)) => Json(serde_json::json!({ "liked": liked })).into_response(),
        Ok(None) => not_found("No such track or album."),
        Err(e) => fail(e),
    }
}

fn playlist_error(e: crate::playlists::PlaylistError) -> Response {
    use crate::playlists::PlaylistError as P;
    match e {
        P::Db(e) => fail(e),
        P::NotFound => not_found(&e.to_string()),
        P::NotOwner | P::ReadOnly | P::Smart => refuse(StatusCode::FORBIDDEN, "forbidden", &e.to_string()),
        e => refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid", &e.to_string()),
    }
}

/// A playlist's songs for this account: hidden entries are never sent
/// (decision 46); a smart playlist's songs as of now.
async fn playlist(State(st): State<AppState>, Device(d): Device, Path(id): Path<i64>) -> Response {
    let libs = match readable_or_fail(crate::libraries::readable(&st.pool, d.user.id).await) {
        Ok(l) => l,
        Err(r) => return *r,
    };
    match crate::playlists::detail(&st.pool, d.user.id, &libs, id).await {
        Ok(p) => Json(api::PlaylistEntries {
            id,
            entries: p
                .entries
                .iter()
                .map(|e| api::PlaylistEntry { entry: e.entry, track: e.track_id, added_by: e.added_by.clone() })
                .collect(),
            hidden: p.hidden,
        })
        .into_response(),
        Err(e) => playlist_error(e),
    }
}

#[derive(serde::Deserialize)]
pub struct NewPlaylist {
    name: String,
}

async fn create_playlist(
    State(st): State<AppState>,
    Device(d): Device,
    body: Result<Json<NewPlaylist>, JsonRejection>,
) -> Response {
    let Json(b) = match body {
        Ok(b) => b,
        Err(e) => return bad_json(e),
    };
    match crate::playlists::create(&st.pool, d.user.id, &b.name).await {
        Ok(id) => (StatusCode::CREATED, Json(serde_json::json!({ "id": id }))).into_response(),
        Err(e) => playlist_error(e),
    }
}

#[derive(serde::Deserialize)]
pub struct AddTracks {
    tracks: Vec<i64>,
}

/// Append tracks (only those the account may read are added).
async fn add_tracks(
    State(st): State<AppState>,
    Device(d): Device,
    Path(id): Path<i64>,
    body: Result<Json<AddTracks>, JsonRejection>,
) -> Response {
    let Json(b) = match body {
        Ok(b) => b,
        Err(e) => return bad_json(e),
    };
    let libs = match readable_or_fail(crate::libraries::readable(&st.pool, d.user.id).await) {
        Ok(l) => l,
        Err(r) => return *r,
    };
    match crate::playlists::add(&st.pool, d.user.id, &libs, id, &b.tracks).await {
        Ok(n) => Json(serde_json::json!({ "added": n })).into_response(),
        Err(e) => playlist_error(e),
    }
}

async fn remove_entry(State(st): State<AppState>, Device(d): Device, Path((id, entry)): Path<(i64, i64)>) -> Response {
    match crate::playlists::remove(&st.pool, d.user.id, id, entry).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => playlist_error(e),
    }
}

#[derive(serde::Deserialize)]
pub struct MoveTo {
    /// The entry whose place it takes (named, not an index: decision 46).
    to: i64,
}

async fn move_entry(
    State(st): State<AppState>,
    Device(d): Device,
    Path((id, entry)): Path<(i64, i64)>,
    body: Result<Json<MoveTo>, JsonRejection>,
) -> Response {
    let Json(b) = match body {
        Ok(b) => b,
        Err(e) => return bad_json(e),
    };
    match crate::playlists::move_entry(&st.pool, d.user.id, id, entry, b.to).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => playlist_error(e),
    }
}

/// Name and description, the owner only (as on the web).
async fn rename_playlist(
    State(st): State<AppState>,
    Device(d): Device,
    Path(id): Path<i64>,
    body: Result<Json<api::RenamePlaylist>, JsonRejection>,
) -> Response {
    let Json(b) = match body {
        Ok(b) => b,
        Err(e) => return bad_json(e),
    };
    match crate::playlists::rename(&st.pool, d.user.id, id, &b.name, b.description.as_deref().unwrap_or("")).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => playlist_error(e),
    }
}

async fn delete_playlist(State(st): State<AppState>, Device(d): Device, Path(id): Path<i64>) -> Response {
    match crate::playlists::delete(&st.pool, d.user.id, id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => playlist_error(e),
    }
}

/// The albums this account played last, newest first ("Jump back in",
/// the web's home shelf), as ids the phone shows from its store.
async fn recent(State(st): State<AppState>, Device(d): Device) -> Response {
    let libs = match readable_or_fail(crate::libraries::readable(&st.pool, d.user.id).await) {
        Ok(l) => l,
        Err(r) => return *r,
    };
    match crate::listens::recently_played(&st.pool, d.user.id, &libs, 24).await {
        Ok(a) => Json(api::Recent { albums: a.iter().map(|a| a.id).collect() }).into_response(),
        Err(e) => fail(e),
    }
}

/// Home's recommendations for the phone (decision 97), as on the web.
async fn recommendations(State(st): State<AppState>, Device(d): Device) -> Response {
    let libs = match readable_or_fail(crate::libraries::readable(&st.pool, d.user.id).await) {
        Ok(l) => l,
        Err(r) => return *r,
    };
    let base =
        st.musicbrainz.as_ref().map(|m| m.base().to_string()).unwrap_or_else(|| "https://musicbrainz.org".into());
    match crate::recommend::for_person(&st.pool, d.user.id, &libs, d.user.recommend_outside).await {
        Ok(r) => Json(api::Recommendations {
            shelves: r
                .shelves
                .into_iter()
                .map(|s| api::RecommendedShelf { because: s.because, albums: s.albums.iter().map(|a| a.id).collect() })
                .collect(),
            outside: r
                .outside
                .into_iter()
                .map(|o| api::OutsideArtist {
                    link: format!("{base}/artist/{}", o.mbid),
                    mbid: o.mbid,
                    name: o.name,
                    comment: o.comment,
                    because: o.because,
                })
                .collect(),
        })
        .into_response(),
        Err(e) => fail(e),
    }
}

#[derive(serde::Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    q: String,
}

/// The web's search (typo tolerant, decision 32), as ids.
async fn search(State(st): State<AppState>, Device(d): Device, Query(q): Query<SearchQuery>) -> Response {
    let libs = match readable_or_fail(crate::libraries::readable(&st.pool, d.user.id).await) {
        Ok(l) => l,
        Err(r) => return *r,
    };
    match crate::browse::search(&st.pool, &libs, q.q.chars().take(200).collect::<String>().as_str()).await {
        Ok(r) => Json(api::SearchResults {
            artists: r.artists.iter().map(|a| a.id).collect(),
            albums: r.albums.iter().map(|a| a.id).collect(),
            tracks: r.tracks.iter().map(|t| t.id).collect(),
        })
        .into_response(),
        Err(e) => fail(e),
    }
}

/// Listens from the phone's queue (decisions 44, 45 and 67).
async fn listens(
    State(st): State<AppState>,
    Device(d): Device,
    body: Result<Json<api::Listens>, JsonRejection>,
) -> Response {
    let Json(b) = match body {
        Ok(b) => b,
        Err(e) => return bad_json(e),
    };
    let reports: Vec<crate::listens::Report> = b
        .listens
        .into_iter()
        .map(|l| crate::listens::Report { id: l.id, track: l.track, started_at: l.started_at, played_ms: l.played_ms })
        .collect();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    match crate::listens::record(&st.pool, d.user.id, "android", &reports, now_ms).await {
        Ok(o) => {
            if o.accepted > 0
                && let Some(lf) = &st.lastfm
            {
                lf.wake.notify_one();
            }
            Json(api::ListensAnswer {
                accepted: o.accepted,
                duplicates: o.duplicates,
                refused: o.refused.into_iter().map(|(id, reason)| api::Refused { id, reason: reason.into() }).collect(),
            })
            .into_response()
        }
        Err(e) => fail(e),
    }
}

#[derive(serde::Deserialize)]
pub struct NowPlaying {
    track: i64,
}

async fn now_playing(
    State(st): State<AppState>,
    Device(d): Device,
    body: Result<Json<NowPlaying>, JsonRejection>,
) -> Response {
    let Json(b) = match body {
        Ok(b) => b,
        Err(e) => return bad_json(e),
    };
    if let Some(lf) = st.lastfm.clone() {
        let pool = st.pool.clone();
        let user = d.user.id;
        tokio::spawn(async move {
            if let Err(e) = crate::lastfm::now_playing(&pool, &lf, user, b.track).await {
                tracing::warn!(error = %format!("{e:#}"), "Last.fm now playing");
            }
        });
    }
    StatusCode::NO_CONTENT.into_response()
}

/// A track's lyrics as the web shows them (decision 43).
async fn lyrics(State(st): State<AppState>, Device(d): Device, Path(id): Path<i64>) -> Response {
    let libs = match readable_or_fail(crate::libraries::readable(&st.pool, d.user.id).await) {
        Ok(l) => l,
        Err(r) => return *r,
    };
    let found: Result<Option<i64>, _> =
        sqlx::query_scalar("SELECT id FROM tracks WHERE id = $1 AND library_id = ANY($2)")
            .bind(id)
            .bind(&libs)
            .fetch_optional(&st.pool)
            .await;
    match found {
        Ok(Some(_)) => {}
        Ok(None) => return not_found("No such track."),
        Err(e) => return fail(e),
    }
    let can = match crate::lyrics::access(&st.pool, &d.user, id).await {
        Ok(a) => a.is_some() && st.lrclib.is_some(),
        Err(e) => return fail(e),
    };
    match lyrics_of(&st, id, can).await {
        Ok(l) => Json(l).into_response(),
        Err(e) => fail(e),
    }
}

/// What a song shows, as the phone gets it.
async fn lyrics_of(st: &AppState, id: i64, can_look_up: bool) -> sqlx::Result<api::Lyrics> {
    let shown = crate::lyrics::shown(&st.pool, id).await?;
    Ok(match shown {
        Some(s) => api::Lyrics {
            source: Some(s.source.to_string()),
            synced: s.parsed.synced,
            lines: s.parsed.lines.into_iter().map(|l| api::LyricLine { ms: l.ms, text: l.text }).collect(),
            can_look_up,
        },
        None => api::Lyrics { source: None, synced: false, lines: Vec::new(), can_look_up },
    })
}

/// Ask LRCLIB about a song now (decision 89): its library's owner or an
/// admin, for a song the account may read.
async fn lyrics_lookup(State(st): State<AppState>, Device(d): Device, Path(id): Path<i64>) -> Response {
    let libs = match readable_or_fail(crate::libraries::readable(&st.pool, d.user.id).await) {
        Ok(l) => l,
        Err(r) => return *r,
    };
    let readable: Result<bool, _> =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tracks WHERE id = $1 AND library_id = ANY($2))")
            .bind(id)
            .bind(&libs)
            .fetch_one(&st.pool)
            .await;
    match readable {
        Ok(true) => {}
        Ok(false) => return not_found("No such track."),
        Err(e) => return fail(e),
    }
    match crate::lyrics::access(&st.pool, &d.user, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return refuse(StatusCode::FORBIDDEN, "forbidden", "Only the library's owner or an admin."),
        Err(e) => return fail(e),
    }
    let Some(lr) = st.lrclib.as_deref() else {
        return refuse(StatusCode::CONFLICT, "lookups_off", "Lookups at LRCLIB are off on this server.");
    };
    let l = match crate::lyrics::lookup_track(&st.pool, lr, id).await {
        Ok(l) => l,
        Err(crate::lyrics::LookupError::Db(e)) => return fail(e),
        Err(crate::lyrics::LookupError::NotFound) => return not_found("No such track."),
        Err(e @ (crate::lyrics::LookupError::Untagged | crate::lyrics::LookupError::Length)) => {
            return refuse(StatusCode::UNPROCESSABLE_ENTITY, "untagged", &e.to_string());
        }
        Err(crate::lyrics::LookupError::Lrclib(e)) => {
            return refuse(StatusCode::BAD_GATEWAY, "lrclib", &crate::lyrics::failure(&e));
        }
    };
    match lyrics_of(&st, id, true).await {
        Ok(lyrics) => {
            let key = crate::lyrics::outcome(&l, lyrics.source.as_deref());
            Json(api::LyricsLookup { lyrics, message: crate::lyrics::outcome_line(Some(key)).to_string() })
                .into_response()
        }
        Err(e) => fail(e),
    }
}

/// A complete file's length and hash, ready to download (decision 63).
async fn file(State(st): State<AppState>, Device(d): Device, Path((id, quality)): Path<(i64, String)>) -> Response {
    match super::stream::file_info(&st, d.user.id, id, &quality).await {
        Ok(info) => Json(info).into_response(),
        Err(r) => r,
    }
}

/// The years with a Wrapped open, and the one home announces (decisions
/// 74 and 77). The phone shows its own Wrapped only.
async fn wrapped_years(State(st): State<AppState>, Device(d): Device) -> Response {
    let me = d.user.id;
    let (years, announce) = tokio::join!(
        crate::wrapped::years(&st.pool, me, me, &st.timezone),
        crate::wrapped::banner(&st.pool, me, &st.timezone)
    );
    match (years, announce) {
        (Ok(years), Ok(announce)) => Json(api::WrappedYears { years, announce }).into_response(),
        (Err(e), _) | (_, Err(e)) => fail(e),
    }
}

/// A year's Wrapped as `api::Wrapped`; a year too thin or not open yet is
/// refused with `not_enough` or `not_yet` and the sentence the web shows.
async fn wrapped_year(State(st): State<AppState>, Device(d): Device, Path(year): Path<i32>) -> Response {
    use crate::wrapped::{self, Outcome};
    let libs = match readable_or_fail(crate::libraries::readable(&st.pool, d.user.id).await) {
        Ok(l) => l,
        Err(r) => return *r,
    };
    match wrapped::wrapped(&st.pool, d.user.id, &libs, d.user.id, year, &st.timezone).await {
        Ok(Outcome::Ready(w)) => Json(*w).into_response(),
        Ok(Outcome::NotEnough { listens, ms }) => {
            refuse(StatusCode::NOT_FOUND, "not_enough", &wrapped::not_enough_text(year, listens, ms))
        }
        Ok(Outcome::NotYet { .. }) => refuse(StatusCode::NOT_FOUND, "not_yet", wrapped::not_yet_text()),
        Ok(Outcome::NotFound) => not_found("No Wrapped for that year."),
        Err(e) => fail(e),
    }
}

/// The summary image (decision 79): the phone's share sheet.
async fn wrapped_image(State(st): State<AppState>, Device(d): Device, Path(year): Path<i32>) -> Response {
    use crate::wrapped::{self, Outcome};
    let libs = match readable_or_fail(crate::libraries::readable(&st.pool, d.user.id).await) {
        Ok(l) => l,
        Err(r) => return *r,
    };
    let w = match wrapped::wrapped(&st.pool, d.user.id, &libs, d.user.id, year, &st.timezone).await {
        Ok(Outcome::Ready(w)) => w,
        Ok(_) => return not_found("No Wrapped for that year."),
        Err(e) => return fail(e),
    };
    match tokio::task::spawn_blocking(move || crate::wrapped_image::summary_png(&w)).await {
        Ok(Ok(png)) => (
            [
                (axum::http::header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
                (CACHE_CONTROL, HeaderValue::from_static("private, no-store")),
            ],
            png,
        )
            .into_response(),
        Ok(Err(e)) => fail(e),
        Err(e) => fail(e),
    }
}

/// "Save as playlist" (decision 80); the phone syncs right after.
async fn wrapped_playlist(State(st): State<AppState>, Device(d): Device, Path(year): Path<i32>) -> Response {
    let me = d.user.id;
    let libs = match readable_or_fail(crate::libraries::readable(&st.pool, me).await) {
        Ok(l) => l,
        Err(r) => return *r,
    };
    match crate::wrapped::years(&st.pool, me, me, &st.timezone).await {
        Ok(y) if y.contains(&year) => {}
        Ok(_) => return not_found("No Wrapped for that year."),
        Err(e) => return fail(e),
    }
    match crate::wrapped::save_playlist(&st.pool, me, &libs, year, &st.timezone).await {
        Ok(Some(id)) => Json(api::WrappedSaved { playlist: id }).into_response(),
        Ok(None) => refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "nothing_to_save",
            "None of this year's songs can be played here any more.",
        ),
        Err(e) => fail(e),
    }
}

/// The audio, with ranges (a download resumes; Media3 seeks).
async fn stream(
    State(st): State<AppState>,
    Device(d): Device,
    Path((id, quality)): Path<(i64, String)>,
    req: Request,
) -> Response {
    if quality == "player" {
        return not_found("No such quality.");
    }
    super::stream::serve(&st, d.user.id, id, &quality, req).await
}

/// A cover thumbnail of an album the account may read.
async fn art(State(st): State<AppState>, Device(d): Device, Path((hash, size)): Path<(String, u32)>) -> Response {
    super::browse::cover_for(&st, d.user.id, &hash, size).await
}
