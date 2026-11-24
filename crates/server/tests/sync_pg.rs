//! The phone's side of the server (phase 4 step 2): catalog sync with
//! change numbers and tombstones, grants, owner edits and rescans flowing
//! in, playlists without hidden entries (decision 46), likes, search,
//! listens, and streams and downloads with a device token.

mod common;

use std::path::PathBuf;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use cdrack_core::overlay::{Field, FieldEdit, Value};
use cdrack_server::scan::{self, Outcome, Settings};
use cdrack_server::{accounts, changesets, libraries, playlists, sync};
use common::audio;
use http_body_util::BodyExt as _;
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt as _;

struct Fx {
    db: common::Db,
    app: Router,
    base: PathBuf,
    settings: Settings,
    main: i64,
    other: i64,
    kim: i64,
    sam: i64,
    eve: i64,
}

fn flac(dir: &std::path::Path, name: &str, seed: u32, tags: &[(&str, &str)]) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(name), audio::flac(seed, 44_100, tags, None)).unwrap();
}

async fn setup() -> Option<Fx> {
    let db = common::Db::new().await?;
    let base = std::env::temp_dir().join(format!("cdrack-sync-{}", uuid::Uuid::new_v4().simple()));
    let (music, more) = (base.join("music"), base.join("more"));
    for (n, t) in [("1", "One"), ("2", "Two")] {
        flac(
            &music.join("A"),
            &format!("0{n}.flac"),
            n.parse().unwrap(),
            &[("TITLE", t), ("ARTIST", "Ann"), ("ALBUM", "First"), ("TRACKNUMBER", n)],
        );
    }
    flac(
        &music.join("B"),
        "01.flac",
        3,
        &[("TITLE", "Three"), ("ARTIST", "Bo"), ("ALBUM", "Second"), ("TRACKNUMBER", "1")],
    );
    flac(
        &more.join("C"),
        "01.flac",
        4,
        &[("TITLE", "Private"), ("ARTIST", "Cy"), ("ALBUM", "Mine"), ("TRACKNUMBER", "1")],
    );
    std::fs::create_dir_all(base.join("cache")).unwrap();
    let settings = Settings { cache_dir: base.join("cache"), workers: 2 };
    let st = db.state();
    let main = libraries::create(&db.pool, &st.scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    let other = libraries::create(&db.pool, &st.scan.cache_dir, "Kim's", &[more.to_str().unwrap()]).await.unwrap();
    let mut ids = Vec::new();
    for n in ["kim", "sam", "eve"] {
        ids.push(accounts::create(&db.pool, n, &n.to_uppercase(), false).await.unwrap().0.id);
    }
    let (kim, sam, eve) = (ids[0], ids[1], ids[2]);
    libraries::set_owner(&db.pool, main, Some(kim)).await.unwrap();
    libraries::set_owner(&db.pool, other, Some(kim)).await.unwrap();
    libraries::grant(&db.pool, main, sam).await.unwrap();
    for l in [main, other] {
        assert!(matches!(scan::scan_library(&db.pool, l, &settings).await.unwrap(), Outcome::Done(_)));
    }
    let app = db.app();
    Some(Fx { db, app, base, settings, main, other, kim, sam, eve })
}

/// A paired device for `user`, made directly (pairing is devices_pg's).
async fn token(db: &common::Db, user: i64) -> String {
    let t = format!("{:0>43}", uuid::Uuid::new_v4().simple().to_string());
    sqlx::query("INSERT INTO devices (user_id, name, token_sha256) VALUES ($1, 'Phone', $2)")
        .bind(user)
        .bind(Sha256::digest(t.as_bytes()).to_vec())
        .execute(&db.pool)
        .await
        .unwrap();
    t
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    token: &str,
    body: Option<Json>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut b = Request::builder().method(method).uri(path).header("host", "music.test");
    if !token.is_empty() {
        b = b.header("authorization", format!("Bearer {token}"));
    }
    let req = match body {
        Some(j) => b.header("content-type", "application/json").body(Body::from(j.to_string())),
        None => b.body(Body::empty()),
    }
    .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    (status, headers, res.into_body().collect().await.unwrap().to_bytes().to_vec())
}

async fn get(app: &Router, path: &str, token: &str) -> Json {
    let (st, _, body) = call(app, "GET", path, token, None).await;
    assert_eq!(st, StatusCode::OK, "{path}: {}", String::from_utf8_lossy(&body));
    if path.starts_with("/api/v1/sync") {
        // The page reads as the shared contract, every payload included.
        let p: cdrack_core::api::SyncPage = serde_json::from_slice(&body).unwrap();
        for c in &p.changes {
            match (c.kind, &c.data) {
                (cdrack_core::api::Kind::Album, Some(d)) => {
                    drop(serde_json::from_value::<cdrack_core::api::Album>(d.clone()).unwrap())
                }
                (cdrack_core::api::Kind::Track, Some(d)) => {
                    drop(serde_json::from_value::<cdrack_core::api::Track>(d.clone()).unwrap())
                }
                (_, None) => assert!(c.gone),
            }
        }
    }
    serde_json::from_slice(&body).unwrap()
}

/// Every page from `cursor`: the changes and the last page.
async fn sync_all(app: &Router, token: &str, cursor: &str) -> (Vec<Json>, Json) {
    let mut cursor = cursor.to_string();
    let mut changes = Vec::new();
    loop {
        let p = get(app, &format!("/api/v1/sync?cursor={cursor}"), token).await;
        changes.extend(p["changes"].as_array().unwrap().iter().cloned());
        cursor = p["cursor"].as_str().unwrap().to_string();
        if !p["more"].as_bool().unwrap() {
            return (changes, p);
        }
    }
}

fn titles(changes: &[Json], kind: &str) -> Vec<String> {
    let mut v: Vec<String> = changes
        .iter()
        .filter(|c| c["kind"] == kind && !c["gone"].as_bool().unwrap())
        .map(|c| c["data"]["title"].as_str().unwrap_or("").to_string())
        .collect();
    v.sort();
    v
}

async fn track_id(db: &common::Db, title: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM tracks WHERE title = $1").bind(title).fetch_one(&db.pool).await.unwrap()
}

#[tokio::test]
async fn catalog_sync() {
    let Some(f) = setup().await else { return };
    let (sam, eve) = (token(&f.db, f.sam).await, token(&f.db, f.eve).await);

    // First sync: Sam reads one library, whole; Kim's own stays out.
    let (changes, last) = sync_all(&f.app, &sam, "").await;
    assert_eq!(titles(&changes, "track"), ["One", "Three", "Two"]);
    assert_eq!(titles(&changes, "album"), ["First", "Second"]);
    assert_eq!(last["libraries"], json!([{ "id": f.main, "name": "Music" }]));
    let one = changes.iter().find(|c| c["data"]["title"] == "One").unwrap();
    let t: cdrack_core::api::Track = serde_json::from_value(one["data"].clone()).unwrap();
    assert_eq!((t.track_number, t.artists.len(), t.missing), (Some(1), 1, false));
    assert!(t.audio_id.starts_with("flac-md5:") && t.samples == Some(44_100));
    let first: cdrack_core::api::Album =
        serde_json::from_value(changes.iter().find(|c| c["data"]["title"] == "First").unwrap()["data"].clone())
            .unwrap();
    assert_eq!((first.track_count, first.artist.as_deref()), (2, Some("Ann")));
    let cursor = last["cursor"].as_str().unwrap().to_string();

    // Pages: two changes at a time give the same set.
    let mut c = String::new();
    let mut paged = Vec::new();
    loop {
        let p = sync::page(&f.db.pool, f.sam, &c, 2).await.unwrap();
        assert!(p.changes.len() <= 2);
        paged.extend(p.changes.iter().map(|c| c.id));
        c = p.cursor;
        if !p.more {
            break;
        }
    }
    assert_eq!(paged.len(), 5);

    // Nothing changed: nothing comes; a rescan that finds nothing new
    // changes nothing either.
    assert!(sync_all(&f.app, &sam, &cursor).await.0.is_empty());
    assert!(matches!(scan::scan_library(&f.db.pool, f.main, &f.settings).await.unwrap(), Outcome::Done(_)));
    let (none, last) = sync_all(&f.app, &sam, &cursor).await;
    assert!(none.is_empty(), "{none:?}");
    assert_eq!(last["cursor"].as_str().unwrap(), cursor);

    // An owner's edit: just that track.
    let two = track_id(&f.db, "Two").await;
    let cs = changesets::create(&f.db.pool, f.kim, f.main, None).await.unwrap();
    changesets::stage(&f.db.pool, f.kim, cs, &[(two, Field::Title, FieldEdit::Set(Value::Text("Deux".into())))])
        .await
        .unwrap();
    changesets::apply(&f.db.pool, &f.settings, f.kim, cs).await.unwrap();
    let (changes, last) = sync_all(&f.app, &sam, &cursor).await;
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0]["data"]["title"], "Deux");
    let cursor = last["cursor"].as_str().unwrap().to_string();

    // Computed ReplayGain reaches the track (the trigger by track id).
    let identity: String =
        sqlx::query_scalar("SELECT identity FROM tracks WHERE id = $1").bind(two).fetch_one(&f.db.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO replay_gain (track_id, identity, track_gain, track_peak, album_tracks, algorithm) \
         VALUES ($1, $2, -6.5, 0.9, '{}', 'test')",
    )
    .bind(two)
    .bind(identity)
    .execute(&f.db.pool)
    .await
    .unwrap();
    let (changes, last) = sync_all(&f.app, &sam, &cursor).await;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["data"]["rg_track_gain"], -6.5);
    let cursor = last["cursor"].as_str().unwrap().to_string();

    // A file gone: the track says missing; purged, a tombstone.
    let three = track_id(&f.db, "Three").await;
    std::fs::remove_dir_all(f.base.join("music/B")).unwrap();
    assert!(matches!(scan::scan_library(&f.db.pool, f.main, &f.settings).await.unwrap(), Outcome::Done(_)));
    let (changes, last) = sync_all(&f.app, &sam, &cursor).await;
    let three_change = changes.iter().find(|c| c["id"] == three && c["kind"] == "track").unwrap();
    assert_eq!(three_change["data"]["missing"], true);
    let cursor = last["cursor"].as_str().unwrap().to_string();
    cdrack_server::issues::purge(&f.db.pool, &f.settings, f.kim, f.main, three).await.unwrap();
    let (changes, last) = sync_all(&f.app, &sam, &cursor).await;
    let gone: Vec<_> =
        changes.iter().filter(|c| c["gone"] == true).map(|c| (c["kind"].clone(), c["id"].clone())).collect();
    assert!(gone.contains(&(json!("track"), json!(three))), "{changes:?}");
    assert!(changes.iter().all(|c| c["data"].is_null() == c["gone"].as_bool().unwrap()));
    let cursor = last["cursor"].as_str().unwrap().to_string();

    // Grants: Eve gets the whole library once granted; Sam loses it.
    assert!(sync_all(&f.app, &eve, "").await.0.is_empty());
    libraries::grant(&f.db.pool, f.main, f.eve).await.unwrap();
    let (changes, _) = sync_all(&f.app, &eve, "").await;
    assert_eq!(titles(&changes, "track"), ["Deux", "One"]);
    libraries::revoke(&f.db.pool, f.main, f.sam).await.unwrap();
    let (changes, last) = sync_all(&f.app, &sam, &cursor).await;
    assert!(changes.is_empty());
    assert_eq!(last["libraries"], json!([]));
    assert_eq!(last["cursor"], "", "the library leaves the cursor");
    // Granted again later: it arrives whole (the phone dropped it).
    libraries::grant(&f.db.pool, f.main, f.sam).await.unwrap();
    let (changes, _) = sync_all(&f.app, &sam, "").await;
    assert_eq!(titles(&changes, "track"), ["Deux", "One"]);

    // Kim reads both libraries.
    let kim = token(&f.db, f.kim).await;
    let (changes, last) = sync_all(&f.app, &kim, "").await;
    assert!(titles(&changes, "track").contains(&"Private".to_string()));
    assert_eq!(last["libraries"].as_array().unwrap().len(), 2);

    // Unauthenticated, or a cookie: refused.
    assert_eq!(call(&f.app, "GET", "/api/v1/sync", "", None).await.0, StatusCode::UNAUTHORIZED);

    std::fs::remove_dir_all(&f.base).ok();
    f.db.drop().await;
}

#[tokio::test]
async fn playlists_likes_search_listens() {
    let Some(f) = setup().await else { return };
    let (kim, sam) = (token(&f.db, f.kim).await, token(&f.db, f.sam).await);
    let (one, private) = (track_id(&f.db, "One").await, track_id(&f.db, "Private").await);

    // Kim's playlist holds a song Sam cannot read; shared with everyone.
    let (st, _, body) = call(&f.app, "POST", "/api/v1/playlists", &kim, Some(json!({ "name": "Mix" }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let pl = serde_json::from_slice::<Json>(&body).unwrap()["id"].as_i64().unwrap();
    let (st, _, body) = call(
        &f.app,
        "POST",
        &format!("/api/v1/playlists/{pl}/tracks"),
        &kim,
        Some(json!({ "tracks": [one, private] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    playlists::share(&f.db.pool, f.kim, pl, "everyone", false).await.unwrap();

    let p = get(&f.app, "/api/v1/sync", &sam).await;
    let summary = p["playlists"].as_array().unwrap().iter().find(|p| p["id"] == pl).unwrap().clone();
    assert_eq!(
        (summary["entries"].clone(), summary["mine"].clone(), summary["editable"].clone()),
        (json!(1), json!(false), json!(false))
    );
    assert_eq!(summary["owner"]["name"], "kim");
    let entries = get(&f.app, &format!("/api/v1/playlists/{pl}"), &sam).await;
    assert_eq!(entries["entries"].as_array().unwrap().len(), 1, "the hidden entry is never sent");
    assert_eq!(entries["entries"][0]["track"], one);
    assert_eq!(entries["hidden"], 1);
    let full = get(&f.app, &format!("/api/v1/playlists/{pl}"), &kim).await;
    assert_eq!(full["entries"].as_array().unwrap().len(), 2);

    // The version moves when what Sam sees changes, not otherwise.
    let v1 = summary["version"].clone();
    let two = track_id(&f.db, "Two").await;
    call(&f.app, "POST", &format!("/api/v1/playlists/{pl}/tracks"), &kim, Some(json!({ "tracks": [two] }))).await;
    let v2 = get(&f.app, "/api/v1/sync", &sam).await["playlists"][0]["version"].clone();
    assert_ne!(v1, v2);
    // Sam cannot edit it; a move by Kim works by entry.
    let (st, _, _) =
        call(&f.app, "POST", &format!("/api/v1/playlists/{pl}/tracks"), &sam, Some(json!({ "tracks": [one] }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let e: Vec<i64> = full["entries"].as_array().unwrap().iter().map(|e| e["entry"].as_i64().unwrap()).collect();
    let (st, _, _) = call(
        &f.app,
        "POST",
        &format!("/api/v1/playlists/{pl}/entries/{}/move", e[1]),
        &kim,
        Some(json!({ "to": e[0] })),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _, _) = call(&f.app, "POST", &format!("/api/v1/playlists/{pl}/entries/{}/remove", e[0]), &kim, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    // Rename and delete: the owner only.
    let rename = |name: &str| Some(json!({ "name": name, "description": "Long drives" }));
    let path = format!("/api/v1/playlists/{pl}/rename");
    assert_eq!(call(&f.app, "POST", &path, &sam, rename("Mine now")).await.0, StatusCode::FORBIDDEN);
    assert_eq!(call(&f.app, "POST", &path, &kim, rename("   ")).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(call(&f.app, "POST", &path, &kim, rename("Road mix")).await.0, StatusCode::NO_CONTENT);
    let summary = get(&f.app, "/api/v1/sync", &sam).await["playlists"][0].clone();
    assert_eq!((summary["name"].clone(), summary["description"].clone()), (json!("Road mix"), json!("Long drives")));
    assert_eq!(
        call(&f.app, "POST", &format!("/api/v1/playlists/{pl}/delete"), &sam, None).await.0,
        StatusCode::FORBIDDEN
    );
    // Private again: gone from Sam's list, not found by id.
    playlists::share(&f.db.pool, f.kim, pl, "private", false).await.unwrap();
    let p = get(&f.app, "/api/v1/sync", &sam).await;
    assert!(p["playlists"].as_array().unwrap().is_empty());
    assert_eq!(call(&f.app, "GET", &format!("/api/v1/playlists/{pl}"), &sam, None).await.0, StatusCode::NOT_FOUND);

    // Likes: the version follows; only readable things.
    let before = p["likes_version"].clone();
    let (st, _, _) = call(&f.app, "POST", "/api/v1/likes", &sam, Some(json!({ "track": one, "liked": true }))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        call(&f.app, "POST", "/api/v1/likes", &sam, Some(json!({ "track": private, "liked": true }))).await.0,
        StatusCode::NOT_FOUND
    );
    assert_ne!(get(&f.app, "/api/v1/sync", &sam).await["likes_version"], before);
    assert_eq!(get(&f.app, "/api/v1/likes", &sam).await, json!({ "tracks": [one], "albums": [] }));

    // Search: ids, readable only.
    let r = get(&f.app, "/api/v1/search?q=priv", &sam).await;
    assert_eq!(r["tracks"], json!([]));
    let r = get(&f.app, "/api/v1/search?q=one", &sam).await;
    assert_eq!(r["tracks"], json!([one]));

    // Listens from the phone, kept once, marked as Android's.
    let id = uuid::Uuid::new_v4().to_string();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let body = json!({ "listens": [{ "id": id, "track": one, "started_at": now - 5_000, "played_ms": 1_000 },
                                    { "id": id, "track": one, "started_at": now - 5_000, "played_ms": 1_000 }] });
    let (st, _, body) = call(&f.app, "POST", "/api/v1/listens", &sam, Some(body)).await;
    assert_eq!(st, StatusCode::OK);
    let a: cdrack_core::api::ListensAnswer = serde_json::from_slice(&body).unwrap();
    // One second of a one-second track: the 30 s rule refuses it.
    assert_eq!((a.accepted, a.refused.len()), (0, 2), "{a:?}");
    assert_eq!(
        call(&f.app, "POST", "/api/v1/now-playing", &sam, Some(json!({ "track": one }))).await.0,
        StatusCode::NO_CONTENT
    );

    // Jump back in: nothing counted yet.
    assert_eq!(get(&f.app, "/api/v1/recent", &sam).await, json!({ "albums": [] }));
    // Kim deletes the playlist: gone for her too.
    assert_eq!(
        call(&f.app, "POST", &format!("/api/v1/playlists/{pl}/delete"), &kim, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(call(&f.app, "GET", &format!("/api/v1/playlists/{pl}"), &kim, None).await.0, StatusCode::NOT_FOUND);

    // Lyrics: none, but the call answers for a readable track only.
    assert_eq!(get(&f.app, &format!("/api/v1/lyrics/{one}"), &sam).await["lines"], json!([]));
    assert_eq!(call(&f.app, "GET", &format!("/api/v1/lyrics/{private}"), &sam, None).await.0, StatusCode::NOT_FOUND);

    std::fs::remove_dir_all(&f.base).ok();
    f.db.drop().await;
}

#[tokio::test]
async fn streams_and_downloads() {
    let Some(f) = setup().await else { return };
    let sam = token(&f.db, f.sam).await;
    let (one, private) = (track_id(&f.db, "One").await, track_id(&f.db, "Private").await);
    let original = std::fs::read(f.base.join("music/A/01.flac")).unwrap();

    // The original: its length and hash, then the bytes with ranges.
    let info = get(&f.app, &format!("/api/v1/tracks/{one}/file/original"), &sam).await;
    let hex: String = Sha256::digest(&original).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!((info["bytes"].as_u64(), info["sha256"].as_str()), (Some(original.len() as u64), Some(hex.as_str())));
    assert_eq!(info["content_type"], "audio/flac");
    let (st, h, body) = call(&f.app, "GET", &format!("/api/v1/tracks/{one}/stream/original"), &sam, None).await;
    assert_eq!((st, body == original), (StatusCode::OK, true));
    assert!(h.get("content-encoding").is_none(), "audio is never compressed");
    let mut req = Request::get(format!("/api/v1/tracks/{one}/stream/original"))
        .header("host", "music.test")
        .header("authorization", format!("Bearer {sam}"))
        .header("range", "bytes=10-19");
    req = req.header("accept-encoding", "gzip");
    let res = f.app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT, "a download resumes");
    let part = res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&part[..], &original[10..20]);

    // Not readable, not a quality, no token: refused.
    assert_eq!(
        call(&f.app, "GET", &format!("/api/v1/tracks/{private}/file/original"), &sam, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&f.app, "GET", &format!("/api/v1/tracks/{one}/file/player"), &sam, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&f.app, "GET", &format!("/api/v1/tracks/{one}/stream/original"), "", None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&f.app, "GET", &format!("/api/v1/art/{}/256", "0".repeat(64)), &sam, None).await.0,
        StatusCode::NOT_FOUND
    );

    // A transcode: waited for, complete, its Opus facts given.
    if std::env::var("CDRACK_FFMPEG").is_ok() {
        let info = get(&f.app, &format!("/api/v1/tracks/{one}/file/opus"), &sam).await;
        let (_, _, body) = call(&f.app, "GET", &format!("/api/v1/tracks/{one}/stream/opus"), &sam, None).await;
        let hex: String = Sha256::digest(&body).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!((info["bytes"].as_u64(), info["sha256"].as_str()), (Some(body.len() as u64), Some(hex.as_str())));
        assert_eq!(info["content_type"], "audio/ogg; codecs=opus");
        assert_eq!(info["opus_samples"], 48_000, "one second, exactly");
        assert!(info["opus_padding"].as_u64().unwrap() < 960);
        let mp3 = get(&f.app, &format!("/api/v1/tracks/{one}/file/mp3"), &sam).await;
        assert!(mp3["opus_samples"].is_null() && mp3["bytes"].as_u64().unwrap() > 0);
    } else {
        eprintln!("SKIP transcodes: CDRACK_FFMPEG unset");
    }

    std::fs::remove_dir_all(&f.base).ok();
    f.db.drop().await;
}

#[tokio::test]
async fn refresh_waits_for_writers_and_numbers_only_changes() {
    let Some(f) = setup().await else { return };
    let max = || async {
        sqlx::query_scalar::<_, i64>("SELECT max(seq) FROM sync_rows").fetch_one(&f.db.pool).await.unwrap()
    };
    sync::refresh_dirty(&f.db.pool, std::time::Duration::from_secs(1)).await.unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM sync_rows").fetch_one(&f.db.pool).await.unwrap();
    assert_eq!(rows, 7, "4 tracks and 3 albums, each once");
    let before = max().await;

    // A dirty library with a write in flight: the refresh waits for the
    // writer (here it gives up after 100 ms and leaves the library dirty);
    // after the commit both changes are numbered. (A library whose
    // committed state is clean is not waited for: the writer's own mark
    // lands when it commits.)
    sqlx::query("UPDATE tracks SET title = 'Uno' WHERE title = 'One'").execute(&f.db.pool).await.unwrap();
    let mut tx = f.db.pool.begin().await.unwrap();
    sqlx::query("UPDATE tracks SET title = 'Dos' WHERE title = 'Two'").execute(&mut *tx).await.unwrap();
    assert!(!sync::refresh(&f.db.pool, f.main, std::time::Duration::from_millis(100)).await.unwrap());
    tx.commit().await.unwrap();
    let dirty: bool = sqlx::query_scalar("SELECT dirty FROM sync_state WHERE library_id = $1")
        .bind(f.main)
        .fetch_one(&f.db.pool)
        .await
        .unwrap();
    assert!(dirty);
    assert!(sync::refresh(&f.db.pool, f.main, std::time::Duration::from_millis(100)).await.unwrap());
    let changed: i64 = sqlx::query_scalar("SELECT count(*) FROM sync_rows WHERE seq > $1")
        .bind(before)
        .fetch_one(&f.db.pool)
        .await
        .unwrap();
    assert_eq!(changed, 2, "only the two retitled tracks");

    // Another refresh computing (its advisory lock held): this one steps
    // aside and leaves the library dirty for the next round.
    sqlx::query("UPDATE tracks SET title = 'Tres' WHERE title = 'Three'").execute(&f.db.pool).await.unwrap();
    let mut other = f.db.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('cdrack-sync'), $1::int)")
        .bind(f.main as i32)
        .execute(&mut *other)
        .await
        .unwrap();
    assert!(!sync::refresh(&f.db.pool, f.main, std::time::Duration::from_millis(100)).await.unwrap());
    other.rollback().await.unwrap();
    let dirty: bool = sqlx::query_scalar("SELECT dirty FROM sync_state WHERE library_id = $1")
        .bind(f.main)
        .fetch_one(&f.db.pool)
        .await
        .unwrap();
    assert!(dirty, "left for the next round");
    assert!(sync::refresh(&f.db.pool, f.main, std::time::Duration::from_millis(100)).await.unwrap());
    let _ = f.other;
    std::fs::remove_dir_all(&f.base).ok();
    f.db.drop().await;
}
