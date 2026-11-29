//! The lookup jobs when the services are busy or refuse a song (decision
//! 98): a busy answer (503, 429) is asked again within the same lookup; a
//! song LRCLIB refuses (400) does not hold up the songs after it; a song
//! LRCLIB cannot take (over an hour) is never asked about.

mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use axum::response::IntoResponse;
use cdrack_server::musicbrainz::{self, MusicBrainz};
use cdrack_server::scan::{self, Outcome, Settings};
use cdrack_server::{libraries, lyrics};
use common::audio;

/// Requests seen, by URL path and query.
type Seen = Arc<Mutex<HashMap<String, u32>>>;

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn setup(db: &common::Db, songs: &[(&str, &str)]) -> (Dir, i64) {
    let base = std::env::temp_dir().join(format!("cdrack-busy-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    std::fs::create_dir_all(music.join("A")).unwrap();
    std::fs::create_dir_all(base.join("cache")).unwrap();
    for (i, (artist, title)) in songs.iter().enumerate() {
        let tags = [("TITLE", *title), ("ARTIST", *artist), ("ALBUM", "Rec")];
        std::fs::write(music.join(format!("A/{i:02}.flac")), audio::flac(i as u32 + 1, 44_100, &tags, None)).unwrap();
    }
    let library =
        libraries::create(&db.pool, &db.state().scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    let settings = Settings { cache_dir: base.join("cache"), workers: 2 };
    assert!(matches!(scan::scan_library(&db.pool, library, &settings).await.unwrap(), Outcome::Done(_)));
    (Dir(base), library)
}

async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// How often this request was seen, this one included.
fn count(seen: &Seen, key: String) -> u32 {
    let mut s = seen.lock().unwrap();
    let n = s.entry(key).or_default();
    *n += 1;
    *n
}

fn busy() -> axum::response::Response {
    (StatusCode::SERVICE_UNAVAILABLE, axum::Json(serde_json::json!({ "error": "busy" }))).into_response()
}

const ID: &str = "11111111-1111-4111-8111-111111111111";

/// MusicBrainz busy twice for every request, then answering; "Always busy"
/// never gets an answer.
async fn mb_stand_in() -> (String, Seen) {
    use axum::extract::{Query, State};
    type Q = Query<HashMap<String, String>>;
    let seen: Seen = Arc::default();
    let app = axum::Router::new()
        .route(
            "/ws/2/artist",
            axum::routing::get(|State(seen): State<Seen>, Query(q): Q| async move {
                let query = q.get("query").cloned().unwrap_or_default();
                if query.contains("Always busy") {
                    count(&seen, "always".into());
                    return busy();
                }
                if count(&seen, format!("artist {query}")) <= 2 {
                    return busy();
                }
                axum::Json(serde_json::json!({ "artists": [{ "id": ID, "name": "Artist A" }] })).into_response()
            }),
        )
        .route(
            "/ws/2/release-group",
            axum::routing::get(|State(seen): State<Seen>, Query(q): Q| async move {
                if count(&seen, format!("groups {}", q.get("artist").cloned().unwrap_or_default())) <= 2 {
                    return busy();
                }
                axum::Json(serde_json::json!({ "release-groups": [{ "title": "Rec" }] })).into_response()
            }),
        )
        .with_state(seen.clone());
    (serve(app).await, seen)
}

#[tokio::test]
async fn musicbrainz_busy_answers_are_asked_again() {
    let Some(db) = common::Db::new().await else { return };
    let (_dir, library) = setup(&db, &[("Artist A", "One"), ("Always busy", "Two")]).await;
    let (url, seen) = mb_stand_in().await;
    let mb = MusicBrainz::new(&url, std::time::Duration::ZERO).unwrap();
    musicbrainz::sync(&db.pool, library).await.unwrap();
    let state = |name: &'static str| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT m.state FROM artist_matches m JOIN artists a ON a.id = m.artist_id WHERE a.name = $1",
            )
            .bind(name)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    // One lookup each, in whichever order the scan saved them.
    let first = musicbrainz::match_next(&db.pool, &mb).await;
    let second = musicbrainz::match_next(&db.pool, &mb).await;
    let (ok, err): (Vec<_>, Vec<_>) = [first, second].into_iter().partition(|r| r.is_ok());
    assert_eq!((ok.len(), err.len()), (1, 1));
    // "Artist A": the two busy answers per request are waited out, and it
    // is matched for certain.
    assert_eq!(state("Artist A").await, "certain");
    // "Always busy": the lookup gives up after the tries, stays waiting
    // with the error, and was asked exactly that often.
    let e = err.into_iter().next().unwrap().unwrap_err();
    assert!(format!("{e:#}").contains("503"), "{e:#}");
    assert_eq!(state("Always busy").await, "waiting");
    assert_eq!(seen.lock().unwrap()["always"], musicbrainz::BUSY_TRIES);
    db.drop().await;
}

/// LRCLIB: "Refused" gets a 400 with LRCLIB's reason, "Busy" a 503 the
/// first time, "Known" lyrics; anything else is not found. Records the
/// titles asked about.
async fn lrclib_stand_in() -> (String, Arc<Mutex<Vec<String>>>) {
    use axum::extract::{Query, State};
    type Asked = Arc<Mutex<Vec<String>>>;
    let asked: Asked = Arc::default();
    let app = axum::Router::new()
        .route(
            "/api/get",
            axum::routing::get(|State(asked): State<Asked>, Query(q): Query<HashMap<String, String>>| async move {
                let title = q.get("track_name").cloned().unwrap_or_default();
                let before = {
                    let mut a = asked.lock().unwrap();
                    let before = a.iter().filter(|t| **t == title).count();
                    a.push(title.clone());
                    before
                };
                match title.as_str() {
                    "Refused" => (
                        StatusCode::BAD_REQUEST,
                        axum::Json(serde_json::json!({ "message": "album_name: is weird", "statusCode": 400 })),
                    )
                        .into_response(),
                    "Busy" if before == 0 => busy(),
                    "Busy" | "Known" => {
                        axum::Json(serde_json::json!({ "plainLyrics": format!("{title} lyrics") })).into_response()
                    }
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            }),
        )
        .with_state(asked.clone());
    (serve(app).await, asked)
}

#[tokio::test]
async fn lrclib_moves_on_past_refused_and_busy_songs() {
    let Some(db) = common::Db::new().await else { return };
    let songs = [("Artist A", "Refused"), ("Artist A", "Busy"), ("Artist A", "Long"), ("Artist A", "Known")];
    let (_dir, _library) = setup(&db, &songs).await;
    // "Long" is over an hour: LRCLIB only has songs up to 3600 s.
    sqlx::query("UPDATE tracks SET duration_ms = 3_700_000 WHERE title = 'Long'").execute(&db.pool).await.unwrap();
    let (url, asked) = lrclib_stand_in().await;
    let lr = lyrics::Lrclib::new(&url, std::time::Duration::ZERO).unwrap();
    let mut n = 0;
    while lyrics::lookup_next(&db.pool, &lr).await.unwrap() {
        n += 1;
        assert!(n < 10, "runs away");
    }
    assert_eq!(n, 3, "every song LRCLIB can take, once");
    assert_eq!(*asked.lock().unwrap(), ["Refused", "Busy", "Busy", "Known"]);
    let row = |title: &'static str| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_as::<_, (Option<String>, bool)>(
                "SELECT l.text, coalesce(l.retry_after > now() + interval '29 days', false) FROM lyrics l \
                 JOIN tracks t ON t.id = l.track_id WHERE t.title = $1 AND l.source = 'lrclib'",
            )
            .bind(title)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    // Refused counts as not found: asked again in 30 days.
    assert_eq!(row("Refused").await, (None, true));
    assert_eq!(row("Busy").await.0.as_deref(), Some("Busy lyrics"));
    assert_eq!(row("Known").await.0.as_deref(), Some("Known lyrics"));
    // A lookup by hand says why, without asking.
    let long: i64 = sqlx::query_scalar("SELECT id FROM tracks WHERE title = 'Long'").fetch_one(&db.pool).await.unwrap();
    let e = lyrics::lookup_track(&db.pool, &lr, long).await.unwrap_err();
    assert!(matches!(e, lyrics::LookupError::Length), "{e}");
    assert_eq!(asked.lock().unwrap().len(), 4);
    db.drop().await;
}
