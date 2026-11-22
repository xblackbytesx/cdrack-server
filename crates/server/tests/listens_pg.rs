//! The listen log end to end (phase 3 step 1): the rule at its edges, one
//! listen per client id, batches, access, play counts, "Jump back in", and
//! a listen that outlives its track.

mod common;

use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cdrack_server::scan::{self, Outcome, Settings};
use cdrack_server::{accounts, issues, libraries};
use common::audio;
use common::web::Browser;
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

struct Fixture {
    base: PathBuf,
    music: PathBuf,
    settings: Settings,
    library: i64,
    owner: i64,
    pass: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

async fn setup(db: &common::Db) -> Fixture {
    let base = std::env::temp_dir().join(format!("cdrack-listens-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    let cache = base.join("cache");
    std::fs::create_dir_all(music.join("A/Rec")).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    let tags = |t: &'static str, n: &'static str| [("TITLE", t), ("ARTIST", "A"), ("ALBUM", "Rec"), ("TRACKNUMBER", n)];
    // 40 s: counts after 20 s. 10 s: never counts.
    std::fs::write(music.join("A/Rec/01.flac"), audio::flac(1, 44_100 * 40, &tags("Long", "1"), None)).unwrap();
    std::fs::write(music.join("A/Rec/02.flac"), audio::flac(2, 44_100 * 10, &tags("Short", "2"), None)).unwrap();
    let settings = Settings { cache_dir: cache, workers: 2 };
    let library =
        libraries::create(&db.pool, &db.state().scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    let (o, pass) = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap();
    libraries::set_owner(&db.pool, library, Some(o.id)).await.unwrap();
    assert!(matches!(scan::scan_library(&db.pool, library, &settings).await.unwrap(), Outcome::Done(_)));
    Fixture { base, music, settings, library, owner: o.id, pass }
}

/// A JSON post as the player sends it (same origin, the session cookie).
async fn post_json(b: &Browser, path: &str, body: &serde_json::Value) -> (StatusCode, serde_json::Value) {
    let mut req = Request::builder()
        .method("POST")
        .uri(path)
        .header("host", "music.example")
        .header("origin", "https://music.example")
        .header("content-type", "application/json");
    if let Some(c) = &b.cookie {
        req = req.header("cookie", c);
    }
    let res = b.app.clone().oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

fn listen(id: &str, track: i64, played_ms: i64) -> serde_json::Value {
    serde_json::json!({ "id": id, "track": track, "started_at": 1_763_000_000_000_i64, "played_ms": played_ms })
}

async fn id_of(db: &common::Db, path: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM tracks WHERE path = $1").bind(path).fetch_one(&db.pool).await.unwrap()
}

#[tokio::test]
async fn listens_follow_the_rule_and_are_kept_once() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let (long, short) = (id_of(&db, "A/Rec/01.flac").await, id_of(&db, "A/Rec/02.flac").await);
    let mut b = Browser::new(db.app());
    b.sign_in("kim", &f.pass).await;
    assert!(b.get("/").await.body.contains("Albums you play will show up here"));

    let ids: Vec<String> = (0..8).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    let body = serde_json::json!({ "listens": [
        listen(&ids[0], long, 20_000),     // exactly half: counts
        listen(&ids[1], long, 19_999),     // just short of it
        listen(&ids[2], short, 10_000),    // under 30 s: never
        listen("not-a-uuid", long, 30_000),
        { "id": ids[3], "track": long, "started_at": 4_000_000_000_000_i64, "played_ms": 30_000 },
        listen(&ids[4], long + 999, 30_000),
        listen(&ids[5], long, 40_000),     // a second listen of the same track
    ]});
    let (status, out) = post_json(&b, "/api/listens", &body).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!((out["accepted"].as_u64(), out["duplicates"].as_u64()), (Some(2), Some(0)), "{out}");
    let reasons: Vec<&str> = out["refused"].as_array().unwrap().iter().map(|r| r[1].as_str().unwrap()).collect();
    assert_eq!(reasons.len(), 5, "{out}");
    assert!(reasons.iter().any(|r| r.contains("UUID")) && reasons.iter().any(|r| r.contains("plausible")));

    // Sent again (a retry after a reload): kept once.
    let (_, out) =
        post_json(&b, "/api/listens", &serde_json::json!({ "listens": [listen(&ids[0], long, 20_000)] })).await;
    assert_eq!((out["accepted"].as_u64(), out["duplicates"].as_u64()), (Some(0), Some(1)));

    let (count, title): (i32, String) = sqlx::query_as(
        "SELECT p.count, l.title FROM plays p JOIN listens l ON l.track_id = p.track_id WHERE p.track_id = $1 LIMIT 1",
    )
    .bind(long)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!((count, title.as_str()), (2, "Long"));
    assert!(b.get("/").await.body.contains("Jump back in") && !b.get("/").await.body.contains("Albums you play"));

    // Not signed in, or from another site: refused.
    let anon = Browser::new(db.app());
    let (status, _) = post_json(&anon, "/api/listens", &body).await;
    assert_ne!(status, StatusCode::OK);

    // The track is purged: the listen stays, with what was played.
    std::fs::remove_file(f.music.join("A/Rec/01.flac")).unwrap();
    scan::scan_library(&db.pool, f.library, &f.settings).await.unwrap();
    issues::purge(&db.pool, &f.settings, f.owner, f.library, long).await.unwrap();
    let kept: Vec<(Option<i64>, String, String)> =
        sqlx::query_as("SELECT track_id, title, album FROM listens ORDER BY id").fetch_all(&db.pool).await.unwrap();
    assert_eq!(kept.len(), 2);
    assert!(kept.iter().all(|(t, title, album)| t.is_none() && title == "Long" && album == "Rec"), "{kept:?}");
    db.drop().await;
}

#[tokio::test]
async fn a_track_in_a_library_you_cannot_read_is_refused() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let long = id_of(&db, "A/Rec/01.flac").await;
    let (_, pass) = accounts::create(&db.pool, "sam", "Sam", false).await.unwrap();
    let mut sam = Browser::new(db.app());
    sam.sign_in("sam", &pass).await;
    let id = uuid::Uuid::new_v4().to_string();
    let (status, out) =
        post_json(&sam, "/api/listens", &serde_json::json!({ "listens": [listen(&id, long, 30_000)] })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["accepted"].as_u64(), Some(0), "{out}");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM listens").fetch_one(&db.pool).await.unwrap();
    assert_eq!(n, 0);
    let _ = f.owner;
    db.drop().await;
}
