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
async fn track(st: &AppState, me: &WebUser, id: i64) -> Result<Option<Track>, Response> {
    let libs = libraries::readable(&st.pool, me.user.id).await.map_err(internal)?;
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
    let profile = match kind.as_str() {
        "original" => None,
        other => match Profile::parse(other) {
            Some(p) => Some(p),
            None => return gone(),
        },
    };
    let t = match track(&st, &me, id).await {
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
