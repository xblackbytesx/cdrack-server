//! Likes end to end (phase 3 step 2): like and unlike tracks and albums,
//! the hearts on pages and the player's state, the Liked page, access, and
//! likes being personal.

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

#[tokio::test]
async fn hearts_on_tracks_and_albums() {
    let Some(db) = common::Db::new().await else { return };
    let base = std::env::temp_dir().join(format!("cdrack-likes-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    std::fs::create_dir_all(music.join("A/Rec")).unwrap();
    std::fs::create_dir_all(base.join("cache")).unwrap();
    for (n, t) in [("1", "One"), ("2", "Two")] {
        let bytes = audio::flac(
            n.parse().unwrap(),
            44_100,
            &[("TITLE", t), ("ARTIST", "A"), ("ALBUM", "Rec"), ("TRACKNUMBER", n)],
            None,
        );
        std::fs::write(music.join(format!("A/Rec/0{n}.flac")), bytes).unwrap();
    }
    let settings = Settings { cache_dir: base.join("cache"), workers: 2 };
    let library =
        libraries::create(&db.pool, &db.state().scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    let (kim, kim_pass) = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap();
    let (sam, sam_pass) = accounts::create(&db.pool, "sam", "Sam", false).await.unwrap();
    let (_, eve_pass) = accounts::create(&db.pool, "eve", "Eve", false).await.unwrap();
    libraries::set_owner(&db.pool, library, Some(kim.id)).await.unwrap();
    libraries::grant(&db.pool, library, sam.id).await.unwrap();
    assert!(matches!(scan::scan_library(&db.pool, library, &settings).await.unwrap(), Outcome::Done(_)));
    let album: i64 = sqlx::query_scalar("SELECT id FROM albums").fetch_one(&db.pool).await.unwrap();
    let one: i64 =
        sqlx::query_scalar("SELECT id FROM tracks WHERE path = 'A/Rec/01.flac'").fetch_one(&db.pool).await.unwrap();

    let mut b = Browser::new(db.app());
    b.sign_in("kim", &kim_pass).await;
    assert!(b.get("/liked").await.body.contains("Tap the heart"));
    for _ in 0..2 {
        let (s, v) = post_json(&b, "/api/likes", &serde_json::json!({ "track": one, "liked": true })).await;
        assert_eq!((s, v["liked"].as_bool()), (StatusCode::OK, Some(true)), "liking twice is liking once");
    }
    post_json(&b, "/api/likes", &serde_json::json!({ "album": album, "liked": true })).await;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM likes").fetch_one(&db.pool).await.unwrap();
    assert_eq!(n, 2);
    assert_eq!(b.get(&format!("/api/likes/track/{one}")).await.body, r#"{"liked":true}"#);

    let page = b.get(&format!("/albums/{album}")).await.body;
    assert!(page.contains(&format!(r#"data-like-album="{album}" aria-pressed="true""#)), "the album's heart is full");
    assert!(page.contains(&format!(r#"data-like-track="{one}" aria-pressed="true""#)), "the track's heart is full");
    assert!(b.get("/search?q=one").await.body.contains(&format!(r#"data-like-track="{one}" aria-pressed="true""#)));
    let liked = b.get("/liked").await.body;
    assert!(liked.contains("Songs (1)") && liked.contains(">One<") && liked.contains("Rec"), "{liked}");

    // Likes are personal: a reader of the same library sees empty hearts.
    let mut s = Browser::new(db.app());
    s.sign_in("sam", &sam_pass).await;
    assert_eq!(s.get(&format!("/api/likes/track/{one}")).await.body, r#"{"liked":false}"#);
    assert!(
        s.get(&format!("/albums/{album}"))
            .await
            .body
            .contains(&format!(r#"data-like-album="{album}" aria-pressed="false""#))
    );

    // Someone who cannot read the library likes nothing in it.
    let mut e = Browser::new(db.app());
    e.sign_in("eve", &eve_pass).await;
    let (status, _) = post_json(&e, "/api/likes", &serde_json::json!({ "track": one, "liked": true })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) =
        post_json(&e, "/api/likes", &serde_json::json!({ "track": one, "album": album, "liked": true })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Unlike.
    post_json(&b, "/api/likes", &serde_json::json!({ "track": one, "liked": false })).await;
    assert_eq!(b.get(&format!("/api/likes/track/{one}")).await.body, r#"{"liked":false}"#);
    let liked = b.get("/liked").await.body;
    assert!(!liked.contains("Songs (") && liked.contains("Albums"));
    let _ = std::fs::remove_dir_all(&base);
    db.drop().await;
}
