//! Friends and sharing end to end (phase 3 step 4): requests by name,
//! accept, crossed requests, refusals, remove; playlists shared with
//! friends or everyone, read-only or collaborative; only the owner changes
//! the sharing; entries a viewer cannot read stay hidden for them.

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

async fn signed_in(db: &common::Db, name: &str) -> Browser {
    let (_, pass) = accounts::create(&db.pool, name, &name.to_uppercase(), false).await.unwrap();
    let mut b = Browser::new(db.app());
    b.sign_in(name, &pass).await;
    b
}

async fn uid(db: &common::Db, name: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM users WHERE name = $1").bind(name).fetch_one(&db.pool).await.unwrap()
}

#[tokio::test]
async fn requests_and_shared_playlists() {
    let Some(db) = common::Db::new().await else { return };
    let base = std::env::temp_dir().join(format!("cdrack-friends-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    std::fs::create_dir_all(music.join("A")).unwrap();
    std::fs::create_dir_all(base.join("cache")).unwrap();
    for (n, t) in [("1", "One"), ("2", "Two")] {
        let bytes = audio::flac(
            n.parse().unwrap(),
            44_100,
            &[("TITLE", t), ("ARTIST", "A"), ("ALBUM", "Rec"), ("TRACKNUMBER", n)],
            None,
        );
        std::fs::write(music.join(format!("A/0{n}.flac")), bytes).unwrap();
    }
    let settings = Settings { cache_dir: base.join("cache"), workers: 2 };
    let library =
        libraries::create(&db.pool, &db.state().scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    let mut kim = signed_in(&db, "kim").await;
    let mut sam = signed_in(&db, "sam").await;
    let mut eve = signed_in(&db, "eve").await;
    libraries::set_owner(&db.pool, library, Some(uid(&db, "kim").await)).await.unwrap();
    // Sam reads Kim's library; Eve does not.
    libraries::grant(&db.pool, library, uid(&db, "sam").await).await.unwrap();
    assert!(matches!(scan::scan_library(&db.pool, library, &settings).await.unwrap(), Outcome::Done(_)));
    let tracks: Vec<i64> = sqlx::query_scalar("SELECT id FROM tracks ORDER BY path").fetch_all(&db.pool).await.unwrap();

    // Requests: by name (any case), refusals named.
    assert_eq!(kim.post("/friends", &[("name", " SAM ")]).await.location().as_deref(), Some("/friends?done=sent"));
    for (name, why) in [("sam", "You asked already"), ("kim", "That is you"), ("nobody", "No account by that name")] {
        let r = kim.post("/friends", &[("name", name)]).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{name}");
        assert!(r.body.contains(why), "{name}: {}", r.body);
    }
    let page = sam.get("/friends").await.body;
    assert!(page.contains("Asking to be your friend") && page.contains("nav-badge"), "{page}");
    let id: i64 = sqlx::query_scalar("SELECT id FROM friendships").fetch_one(&db.pool).await.unwrap();
    assert_eq!(
        kim.post(&format!("/friends/{id}/accept"), &[]).await.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "not theirs to accept"
    );
    assert_eq!(
        sam.post(&format!("/friends/{id}/accept"), &[]).await.location().as_deref(),
        Some("/friends?done=accepted")
    );
    assert!(kim.get("/friends").await.body.contains("Your friends (1)"));
    assert!(kim.post("/friends", &[("name", "sam")]).await.body.contains("You are friends already"));
    // Crossed: Eve asked Kim, Kim asks Eve: friends at once.
    eve.post("/friends", &[("name", "kim")]).await;
    assert_eq!(kim.post("/friends", &[("name", "eve")]).await.location().as_deref(), Some("/friends?done=friends"));

    // A playlist: private first.
    let (_, v) =
        post_json(&kim, "/api/playlists", &serde_json::json!({ "name": "Shared mix", "tracks": [tracks[0]] })).await;
    let p = v["playlist"].as_i64().unwrap();
    assert_eq!(sam.get(&format!("/playlists/{p}")).await.status, StatusCode::NOT_FOUND);

    // Friends, read-only: Sam sees it, cannot change it.
    let r = kim.post(&format!("/playlists/{p}/share"), &[("scope", "friends")]).await;
    assert_eq!(r.location(), Some(format!("/playlists/{p}?done=shared")));
    assert!(sam.get("/playlists").await.body.contains("Shared mix"));
    let page = sam.get(&format!("/playlists/{p}")).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Shared playlist by KIM") && !page.body.contains("data-editable"), "{}", page.body);
    let (status, _) =
        post_json(&sam, &format!("/api/playlists/{p}/tracks"), &serde_json::json!({ "tracks": [tracks[1]] })).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!sam.get("/api/playlists").await.body.contains("Shared mix"), "not offered to add to");

    // Collaborative: Sam adds, and it shows who added it; the owner's
    // things stay the owner's.
    kim.post(&format!("/playlists/{p}/share"), &[("scope", "friends"), ("collaborative", "on")]).await;
    assert!(sam.get("/api/playlists").await.body.contains("Shared mix"));
    let (status, v) =
        post_json(&sam, &format!("/api/playlists/{p}/tracks"), &serde_json::json!({ "tracks": [tracks[1]] })).await;
    assert_eq!((status, v["added"].as_u64()), (StatusCode::OK, Some(1)));
    assert!(kim.get(&format!("/playlists/{p}")).await.body.contains("added by SAM"));
    for action in ["rename", "share", "delete"] {
        let r = sam.post(&format!("/playlists/{p}/{action}"), &[("name", "Mine now"), ("scope", "everyone")]).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{action}");
    }

    // Eve is a friend but cannot read the library: the songs stay hidden.
    let page = eve.get(&format!("/playlists/{p}")).await.body;
    assert!(page.contains("0 songs") && page.contains("2 from libraries you cannot read"), "{page}");

    // The friendship ends: Sam's access goes with it.
    let id: i64 = sqlx::query_scalar(
        "SELECT id FROM friendships WHERE least(requester, addressee) = least($1::bigint, $2::bigint) \
         AND greatest(requester, addressee) = greatest($1::bigint, $2::bigint)",
    )
    .bind(uid(&db, "kim").await)
    .bind(uid(&db, "sam").await)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    sam.post(&format!("/friends/{id}/remove"), &[]).await;
    assert_eq!(sam.get(&format!("/playlists/{p}")).await.status, StatusCode::NOT_FOUND);

    // Everyone here: friend or not.
    kim.post(&format!("/playlists/{p}/share"), &[("scope", "everyone")]).await;
    assert_eq!(sam.get(&format!("/playlists/{p}")).await.status, StatusCode::OK);
    // Private and collaborative cannot be: collaboration needs someone.
    kim.post(&format!("/playlists/{p}/share"), &[("scope", "private"), ("collaborative", "on")]).await;
    let collab: bool = sqlx::query_scalar("SELECT collaborative FROM playlists WHERE id = $1")
        .bind(p)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert!(!collab);
    assert_eq!(sam.get(&format!("/playlists/{p}")).await.status, StatusCode::NOT_FOUND);
    let r = kim.post(&format!("/playlists/{p}/share"), &[("scope", "the world")]).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    let _ = std::fs::remove_dir_all(&base);
    db.drop().await;
}
