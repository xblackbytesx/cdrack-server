//! Streaming (phase 1 step 7): `/stream/{track}/{original|player|opus|mp3}`.
//!
//! The original is the library file as it is, with ranges. The others come
//! from the transcoder: a finished cache file (ranges too) or a job in
//! progress, streamed as it grows. Only readers of the track's library get
//! anything; the file must resolve inside its library folder. Responses are
//! never compressed (audio is compressed already).

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use tokio::io::AsyncReadExt as _;
use tower::ServiceExt as _;
use tower_http::services::ServeFile;

use super::internal;
use super::session::WebUser;
use crate::transcode::{self, JobState, Output, Profile, Source};
use crate::{AppState, libraries};

fn content_type(container: &str, codec: &str) -> &'static str {
    match (container, codec) {
        ("flac", _) => "audio/flac",
        ("mpeg", _) => "audio/mpeg",
        ("ogg", "opus") => "audio/ogg; codecs=opus",
        ("ogg", _) => "audio/ogg",
        ("mp4", _) => "audio/mp4",
        _ => "application/octet-stream",
    }
}

struct Track {
    source: Source,
    root: PathBuf,
    container: String,
}

/// The track, if the reader may have it and it is present.
async fn track(st: &AppState, user: i64, id: i64) -> Result<Option<Track>, Response> {
    let libs = libraries::readable(&st.pool, user).await.map_err(internal)?;
    type Row = (String, String, String, String, Option<String>, Option<i32>);
    let row: Option<Row> = sqlx::query_as(
        "SELECT r.path, t.path, t.identity, t.container, t.codec, t.bitrate_kbps \
         FROM tracks t JOIN library_roots r ON r.id = t.root_id \
         WHERE t.id = $2 AND t.library_id = ANY($1) AND t.missing_since IS NULL",
    )
    .bind(&libs)
    .bind(id)
    .fetch_optional(&st.pool)
    .await
    .map_err(internal)?;
    Ok(row.map(|(root, rel, identity, container, codec, kbps)| {
        let root = PathBuf::from(root);
        Track {
            source: Source { path: root.join(rel), identity, codec: codec.unwrap_or_default(), bitrate_kbps: kbps },
            root,
            container,
        }
    }))
}

/// The real path of the file, if it is still inside its library folder (a
/// symlink put there later must not reach anything else).
fn contained(t: &Track) -> Option<PathBuf> {
    let root = t.root.canonicalize().ok()?;
    let real = t.source.path.canonicalize().ok()?;
    (real.starts_with(&root) && real.is_file()).then_some(real)
}

fn gone() -> Response {
    (StatusCode::NOT_FOUND, "No such track.").into_response()
}

/// A file with ranges and conditional requests.
async fn serve_file(path: PathBuf, mime: &str, req: Request) -> Response {
    let mime: mime::Mime = mime.parse().unwrap_or(mime::APPLICATION_OCTET_STREAM);
    match ServeFile::new_with_mime(path, &mime).oneshot(req).await {
        Ok(res) => {
            let mut res = res.map(Body::new);
            res.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
            res
        }
        Err(e) => internal(e),
    }
}

pub async fn stream(
    State(st): State<AppState>,
    me: WebUser,
    Path((id, kind)): Path<(i64, String)>,
    req: Request,
) -> Response {
    serve(&st, me.user.id, id, &kind, req).await
}

/// `original`, or a transcode profile; None for anything else.
fn kind(kind: &str) -> Option<Option<Profile>> {
    match kind {
        "original" => Some(None),
        other => Profile::parse(other).map(Some),
    }
}

/// A track's audio for `user` (the web's session, the phone's token).
pub async fn serve(st: &AppState, user: i64, id: i64, kind_name: &str, req: Request) -> Response {
    let Some(profile) = kind(kind_name) else { return gone() };
    let t = match track(st, user, id).await {
        Ok(Some(t)) => t,
        Ok(None) => return gone(),
        Err(r) => return r,
    };
    let Some(real) = contained(&t) else {
        tracing::warn!(track = id, "file missing or outside its library folder");
        return gone();
    };
    let profile = match profile {
        Some(p) if !transcode::original_suffices(p, &t.source) => p,
        _ => return serve_file(real, content_type(&t.container, &t.source.codec), req).await,
    };
    if !st.transcoder.enabled.load(std::sync::atomic::Ordering::Relaxed) {
        return (StatusCode::SERVICE_UNAVAILABLE, "Transcoding is unavailable on this server (no ffmpeg).")
            .into_response();
    }
    let src = Source { path: real, ..t.source };
    match st.transcoder.get(profile, &src) {
        Ok(Output::Ready(path)) => serve_file(path, profile.content_type(), req).await,
        Ok(Output::Running(file, state)) => follow(file, state, profile),
        Err(e) => internal(e),
    }
}

/// Stream a file that is still being written, until its job is done.
fn follow(file: std::fs::File, state: tokio::sync::watch::Receiver<JobState>, profile: Profile) -> Response {
    struct S {
        file: tokio::fs::File,
        state: tokio::sync::watch::Receiver<JobState>,
        buf: Vec<u8>,
        /// The job reported done: one more empty read ends the stream (the
        /// last bytes may have landed between our read and the report).
        done_seen: bool,
        finished: bool,
    }
    let s =
        S { file: tokio::fs::File::from_std(file), state, buf: vec![0; 64 * 1024], done_seen: false, finished: false };
    let stream = futures_util::stream::unfold(s, |mut s| async move {
        if s.finished {
            return None;
        }
        loop {
            match s.file.read(&mut s.buf).await {
                Ok(0) => {
                    let state = *s.state.borrow_and_update();
                    match state {
                        JobState::Done if s.done_seen => return None,
                        JobState::Done => s.done_seen = true,
                        JobState::Failed => {
                            s.finished = true;
                            return Some((Err(io::Error::other("transcode failed")), s));
                        }
                        JobState::Running(_) => {
                            let _ = tokio::time::timeout(Duration::from_millis(500), s.state.changed()).await;
                        }
                    }
                }
                Ok(n) => {
                    let chunk = Bytes::copy_from_slice(&s.buf[..n]);
                    return Some((Ok(chunk), s));
                }
                Err(e) => {
                    s.finished = true;
                    return Some((Err(e), s));
                }
            }
        }
    });
    (
        [
            (CONTENT_TYPE, HeaderValue::from_static(profile.content_type())),
            (CACHE_CONTROL, HeaderValue::from_static("private, no-cache")),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

/// What a download needs to know (decision 63): a complete file's
/// length and SHA-256, and for Ogg Opus its exact length and end padding.
/// A transcode is waited for (up to two minutes) so the file is whole.
/// Err is the response to send instead.
pub async fn file_info(
    st: &AppState,
    user: i64,
    id: i64,
    kind_name: &str,
) -> Result<cdrack_core::api::FileInfo, Response> {
    let Some(profile) = kind(kind_name).filter(|p| *p != Some(Profile::Player)) else { return Err(gone()) };
    let t = match track(st, user, id).await? {
        Some(t) => t,
        None => return Err(gone()),
    };
    let Some(real) = contained(&t) else { return Err(gone()) };
    let (path, content_type) = match profile {
        Some(p) if !transcode::original_suffices(p, &t.source) => {
            if !st.transcoder.enabled.load(std::sync::atomic::Ordering::Relaxed) {
                return Err((
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Transcoding is unavailable on this server (no ffmpeg).",
                )
                    .into_response());
            }
            let src = Source { path: real, ..t.source.clone() };
            match st.transcoder.finished(p, &src, Duration::from_secs(120)).await {
                Ok(Some(path)) => (path, p.content_type()),
                Ok(None) => {
                    return Err((StatusCode::SERVICE_UNAVAILABLE, "Still encoding, or the encode failed. Try again.")
                        .into_response());
                }
                Err(e) => return Err(internal(e)),
            }
        }
        _ => (real, content_type(&t.container, &t.source.codec)),
    };
    let opus = content_type.starts_with("audio/ogg; codecs=opus");
    // Bytes, SHA-256, and Ogg Opus's exact length and padding.
    type Facts = (u64, String, Option<(u64, u64)>);
    let facts = tokio::task::spawn_blocking(move || -> io::Result<Facts> {
        use sha2::Digest as _;
        use std::io::Read as _;
        // Hashed in chunks: originals can be hundreds of MB. Ogg Opus
        // files are small and read whole for their pages.
        let mut f = std::fs::File::open(&path)?;
        let mut h = sha2::Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut bytes = 0u64;
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            bytes += n as u64;
        }
        let sha: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let facts = if opus { transcode::ogg_opus_facts(&std::fs::read(&path)?) } else { None };
        Ok((bytes, sha, facts))
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    Ok(cdrack_core::api::FileInfo {
        quality: kind_name.to_string(),
        content_type: content_type.to_string(),
        bytes: facts.0,
        sha256: facts.1,
        opus_samples: facts.2.map(|f| f.0),
        opus_padding: facts.2.map(|f| f.1),
    })
}
