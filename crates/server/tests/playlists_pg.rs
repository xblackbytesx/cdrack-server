//! Manual playlists end to end (phase 3 step 3): create, add (an album,
//! single songs, repeats), reorder by entry, remove, rename, delete; a
//! private playlist is nobody else's; entries of libraries a viewer cannot
//! read stay, hidden; a missing file shows greyed.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cdrack_server::scan::{self, Outcome, Settings};
use cdrack_server::{accounts, libraries};
use common::audio;
use common::web::Browser;
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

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

async fn titles(db: &common::Db, playlist: i64) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT t.title FROM playlist_tracks e JOIN tracks t ON t.id = e.track_id WHERE e.playlist_id = $1 ORDER BY e.position",
    )
    .bind(playlist)
    .fetch_all(&db.pool)
    .await
    .unwrap()
}

async fn entries(db: &common::Db, playlist: i64) -> Vec<i64> {
    sqlx::query_scalar("SELECT id FROM playlist_tracks WHERE playlist_id = $1 ORDER BY position")
        .bind(playlist)
        .fetch_all(&db.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn make_fill_reorder_and_share_nothing_by_default() {
    let Some(db) = common::Db::new().await else { return };
    let base = std::env::temp_dir().join(format!("cdrack-playlists-{}", uuid::Uuid::new_v4().simple()));
    let (mine, theirs) = (base.join("mine"), base.join("theirs"));
    for (dir, album, seed) in [(&mine, "Rec", 1u32), (&theirs, "Other", 10)] {
        std::fs::create_dir_all(dir.join("A")).unwrap();
        for (i, t) in ["One", "Two", "Three"].iter().enumerate() {
            let n = (i + 1).to_string();
            let tags = [("TITLE", *t), ("ARTIST", "A"), ("ALBUM", album), ("TRACKNUMBER", n.as_str())];
            let bytes = audio::flac(seed + i as u32, 44_100, &tags, None);
            std::fs::write(dir.join(format!("A/0{n}.flac")), bytes).unwrap();
        }
    }
    std::fs::create_dir_all(base.join("cache")).unwrap();
    let settings = Settings { cache_dir: base.join("cache"), workers: 2 };
    let cache = db.state().scan.cache_dir;
    let lib_mine = libraries::create(&db.pool, &cache, "Mine", &[mine.to_str().unwrap()]).await.unwrap();
    let lib_theirs = libraries::create(&db.pool, &cache, "Theirs", &[theirs.to_str().unwrap()]).await.unwrap();
    let (kim, kim_pass) = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap();
    let (sam, sam_pass) = accounts::create(&db.pool, "sam", "Sam", false).await.unwrap();
    libraries::set_owner(&db.pool, lib_mine, Some(kim.id)).await.unwrap();
    libraries::set_owner(&db.pool, lib_theirs, Some(sam.id)).await.unwrap();
    libraries::grant(&db.pool, lib_theirs, kim.id).await.unwrap();
    for lib in [lib_mine, lib_theirs] {
        assert!(matches!(scan::scan_library(&db.pool, lib, &settings).await.unwrap(), Outcome::Done(_)));
    }
    let id = |lib: i64, n: &'static str| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT id FROM tracks WHERE library_id = $1 AND path = $2")
                .bind(lib)
                .bind(format!("A/0{n}.flac"))
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let (one, two, three) = (id(lib_mine, "1").await, id(lib_mine, "2").await, id(lib_mine, "3").await);
    let other = id(lib_theirs, "1").await;

    let mut k = Browser::new(db.app());
    k.sign_in("kim", &kim_pass).await;
    // Create from the dialog with songs, then add more, repeats allowed.
    let (s, v) =
        post_json(&k, "/api/playlists", &serde_json::json!({ "name": " Road trip ", "tracks": [one, two] })).await;
    assert_eq!((s, v["added"].as_u64()), (StatusCode::OK, Some(2)), "{v}");
    let p = v["playlist"].as_i64().unwrap();
    let (_, v) =
        post_json(&k, &format!("/api/playlists/{p}/tracks"), &serde_json::json!({ "tracks": [three, one, other] }))
            .await;
    assert_eq!(v["added"].as_u64(), Some(3));
    assert_eq!(titles(&db, p).await, ["One", "Two", "Three", "One", "One"]);
    let page = k.get(&format!("/playlists/{p}")).await.body;
    assert!(page.contains("Road trip") && page.contains("5 songs"), "{page}");
    let listed = k.get("/api/playlists").await.body;
    assert!(listed.contains("Road trip"));

    // Move the second entry to the fourth's place (down), then the last up
    // to the first's place.
    let e = entries(&db, p).await;
    let r = k.post(&format!("/playlists/{p}/entries/{}/move", e[1]), &[("to", &e[3].to_string())]).await;
    assert_eq!(r.location(), Some(format!("/playlists/{p}")));
    assert_eq!(titles(&db, p).await, ["One", "Three", "One", "Two", "One"]);
    let e = entries(&db, p).await;
    k.post(&format!("/playlists/{p}/entries/{}/move", e[4]), &[("to", &e[0].to_string())]).await;
    assert_eq!(titles(&db, p).await, ["One", "One", "Three", "One", "Two"]);
    let e = entries(&db, p).await;
    // The first entry now is Sam's song; remove the second.
    k.post(&format!("/playlists/{p}/entries/{}/remove", e[1]), &[]).await;
    assert_eq!(titles(&db, p).await, ["One", "Three", "One", "Two"]);

    // Private: Sam sees nothing of it and cannot add to it.
    let mut s_ = Browser::new(db.app());
    s_.sign_in("sam", &sam_pass).await;
    assert_eq!(s_.get(&format!("/playlists/{p}")).await.status, StatusCode::NOT_FOUND);
    let (status, _) =
        post_json(&s_, &format!("/api/playlists/{p}/tracks"), &serde_json::json!({ "tracks": [other] })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(s_.post(&format!("/playlists/{p}/delete"), &[]).await.status, StatusCode::NOT_FOUND);
    assert!(!s_.get("/api/playlists").await.body.contains("Road trip"));

    // Kim loses the grant: the song from that library stays, hidden.
    libraries::revoke(&db.pool, lib_theirs, kim.id).await.unwrap();
    let page = k.get(&format!("/playlists/{p}")).await.body;
    assert!(page.contains("3 songs") && page.contains("1 from libraries you cannot read"), "{page}");
    assert_eq!(titles(&db, p).await.len(), 4, "kept in the playlist");

    // A missing file shows greyed and is left out of play.
    std::fs::remove_file(mine.join("A/03.flac")).unwrap();
    scan::scan_library(&db.pool, lib_mine, &settings).await.unwrap();
    let page = k.get(&format!("/playlists/{p}")).await.body;
    assert!(page.contains(r#"data-state="missing""#), "{page}");
    assert!(page.contains(&format!(r#"data-play-tracks="{one},{two}""#)), "{page}");

    // Rename (a bad name is refused), then delete.
    let r = k.post(&format!("/playlists/{p}/rename"), &[("name", "  "), ("description", "")]).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    k.post(&format!("/playlists/{p}/rename"), &[("name", "Summer"), ("description", "Windows down")]).await;
    let page = k.get(&format!("/playlists/{p}")).await.body;
    assert!(page.contains("Summer") && page.contains("Windows down"));
    let r = k.post("/playlists", &[("name", "Second")]).await;
    assert!(r.location().unwrap().starts_with("/playlists/"));
    assert!(k.get("/playlists").await.body.contains("Second"));
    k.post(&format!("/playlists/{p}/delete"), &[]).await;
    assert_eq!(k.get(&format!("/playlists/{p}")).await.status, StatusCode::NOT_FOUND);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM playlist_tracks").fetch_one(&db.pool).await.unwrap();
    assert_eq!(left, 0);
    let _ = std::fs::remove_dir_all(&base);
    db.drop().await;
}
