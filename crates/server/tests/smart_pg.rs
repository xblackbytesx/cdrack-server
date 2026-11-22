//! Smart playlists end to end (phase 3 step 5): rules with a group, the
//! editor's redraw and live preview, results personal to the viewer (plays
//! and likes), literal text matching, refusals, and only the owner
//! changing the rules.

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

async fn signed_in(db: &common::Db, name: &str) -> (i64, Browser) {
    let (u, pass) = accounts::create(&db.pool, name, &name.to_uppercase(), false).await.unwrap();
    let mut b = Browser::new(db.app());
    b.sign_in(name, &pass).await;
    (u.id, b)
}

async fn play(db: &common::Db, user: i64, track: i64, count: i32) {
    sqlx::query("INSERT INTO plays (user_id, track_id, count, last_played) VALUES ($1, $2, $3, now())")
        .bind(user)
        .bind(track)
        .bind(count)
        .execute(&db.pool)
        .await
        .unwrap();
}

/// Titles in page order, of those named.
fn order<'a>(body: &str, titles: &[&'a str]) -> Vec<&'a str> {
    let mut found: Vec<(usize, &str)> = titles.iter().filter_map(|t| body.find(t).map(|i| (i, *t))).collect();
    found.sort();
    found.into_iter().map(|(_, t)| t).collect()
}

const ALL: [&str; 5] = ["Rock 94", "Pop 98", "Rock 05", "Jazz 95", "100% Pure"];

#[tokio::test]
async fn rules_editor_and_personal_results() {
    let Some(db) = common::Db::new().await else { return };
    let base = std::env::temp_dir().join(format!("cdrack-smart-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    std::fs::create_dir_all(base.join("cache")).unwrap();
    for (i, (title, genre, date)) in [
        ("Rock 94", "Rock", "1994"),
        ("Pop 98", "Pop", "1998"),
        ("Rock 05", "Rock", "2005"),
        ("Jazz 95", "Jazz", "1995"),
        ("100% Pure", "Jazz", "2010"),
    ]
    .into_iter()
    .enumerate()
    {
        std::fs::create_dir_all(music.join(format!("A{i}"))).unwrap();
        let tags = [("TITLE", title), ("ARTIST", "A"), ("ALBUM", title), ("GENRE", genre), ("DATE", date)];
        std::fs::write(music.join(format!("A{i}/01.flac")), audio::flac(i as u32 + 1, 44_100, &tags, None)).unwrap();
    }
    let settings = Settings { cache_dir: base.join("cache"), workers: 2 };
    let library =
        libraries::create(&db.pool, &db.state().scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    let (kim_id, mut kim) = signed_in(&db, "kim").await;
    let (sam_id, mut sam) = signed_in(&db, "sam").await;
    libraries::grant(&db.pool, library, kim_id).await.unwrap();
    libraries::grant(&db.pool, library, sam_id).await.unwrap();
    assert!(matches!(scan::scan_library(&db.pool, library, &settings).await.unwrap(), Outcome::Done(_)));
    let id_of = |t: &'static str| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT id FROM tracks WHERE title = $1")
                .bind(t)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };

    // The editor: adding a group draws its two blank rules; the preview counts.
    let r = kim
        .post(
            "/smart/editor",
            &[
                ("name", "x"),
                ("match", "all"),
                ("item.0.kind", "cond"),
                ("item.0.field", "genre"),
                ("item.0.op", "is"),
                ("item.0.v", "rock"),
                ("action", "add-group"),
            ],
        )
        .await;
    assert!(r.body.contains("name=\"item.1.c.1.field\"") && r.body.contains("value=\"rock\""), "{}", r.body);
    let r = kim
        .post(
            "/smart/preview",
            &[
                ("match", "all"),
                ("item.0.kind", "cond"),
                ("item.0.field", "genre"),
                ("item.0.op", "is"),
                ("item.0.v", "ROCK"),
            ],
        )
        .await;
    assert!(r.body.contains("2 songs for you now"), "{}", r.body);
    // A field change resets an operator it does not have.
    let r = kim
        .post(
            "/smart/editor",
            &[("match", "all"), ("item.0.kind", "cond"), ("item.0.field", "liked"), ("item.0.op", "contains")],
        )
        .await;
    assert!(r.body.contains("value=\"is_true\" selected"), "{}", r.body);

    // Refused: an empty value, named.
    let r = kim
        .post(
            "/playlists/smart",
            &[
                ("name", "Empty"),
                ("match", "all"),
                ("item.0.kind", "cond"),
                ("item.0.field", "genre"),
                ("item.0.op", "is"),
                ("item.0.v", " "),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("type something to compare with"), "{}", r.body);

    // Rock or Pop, from the 1990s, by title.
    let form = [
        ("name", "Nineties"),
        ("match", "all"),
        ("item.0.kind", "group"),
        ("item.0.match", "any"),
        ("item.0.c.0.field", "genre"),
        ("item.0.c.0.op", "is"),
        ("item.0.c.0.v", "rock"),
        ("item.0.c.1.field", "genre"),
        ("item.0.c.1.op", "is"),
        ("item.0.c.1.v", "Pop"),
        ("item.1.kind", "cond"),
        ("item.1.field", "decade"),
        ("item.1.op", "is"),
        ("item.1.v", "1990"),
        ("sort", "title"),
        ("limit_unit", "none"),
    ];
    let r = kim.post("/playlists/smart", &form).await;
    let path = r.location().unwrap_or_else(|| panic!("{} {}", r.status, r.body));
    let id: i64 = path.trim_start_matches("/playlists/").parse().unwrap();
    let page = kim.get(&path).await.body;
    assert!(page.contains("Smart playlist") && page.contains("Edit the rules"), "{page}");
    assert_eq!(order(&page, &ALL), ["Pop 98", "Rock 94"]);
    assert!(kim.get("/playlists").await.body.contains("Smart playlist"));

    // Text matches literally: "%" is a character, not a wildcard.
    let pct = [
        ("match", "all"),
        ("item.0.kind", "cond"),
        ("item.0.field", "title"),
        ("item.0.op", "contains"),
        ("item.0.v", "%"),
        ("sort", "title"),
    ];
    assert_eq!(
        kim.post(&format!("/playlists/{id}/rules"), &pct).await.location(),
        Some(format!("/playlists/{id}?done=saved"))
    );
    assert_eq!(order(&kim.get(&path).await.body, &ALL), ["100% Pure"]);

    // Most played: Kim's plays, not Sam's.
    play(&db, kim_id, id_of("Jazz 95").await, 3).await;
    play(&db, kim_id, id_of("Rock 05").await, 1).await;
    play(&db, sam_id, id_of("Pop 98").await, 1).await;
    let played = [
        ("match", "all"),
        ("item.0.kind", "cond"),
        ("item.0.field", "plays"),
        ("item.0.op", "above"),
        ("item.0.v", "0"),
        ("sort", "most_played"),
    ];
    kim.post(&format!("/playlists/{id}/rules"), &played).await;
    assert_eq!(order(&kim.get(&path).await.body, &ALL), ["Jazz 95", "Rock 05"]);

    // Shared with everyone: Sam gets Sam's own result, and cannot change
    // the rules or the songs, even with collaborative ticked.
    kim.post(&format!("/playlists/{id}/share"), &[("scope", "everyone"), ("collaborative", "on")]).await;
    let page = sam.get(&path).await.body;
    assert_eq!(order(&page, &ALL), ["Pop 98"]);
    assert!(!page.contains("Edit the rules") && !page.contains("data-editable"), "{page}");
    assert_eq!(sam.get(&format!("/playlists/{id}/rules")).await.status, StatusCode::NOT_FOUND);
    assert_eq!(sam.post(&format!("/playlists/{id}/rules"), &pct).await.status, StatusCode::NOT_FOUND);
    assert!(!sam.get("/api/playlists").await.body.contains("Nineties"));
    let rock94 = id_of("Rock 94").await;
    let (status, _) =
        post_json(&sam, &format!("/api/playlists/{id}/tracks"), &serde_json::json!({ "tracks": [rock94] })).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, v) =
        post_json(&kim, &format!("/api/playlists/{id}/tracks"), &serde_json::json!({ "tracks": [rock94] })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");

    // Liked (an album like counts for its songs), never played, limited.
    let album: i64 =
        sqlx::query_scalar("SELECT album_id FROM tracks WHERE id = $1").bind(rock94).fetch_one(&db.pool).await.unwrap();
    sqlx::query("INSERT INTO likes (user_id, album_id) VALUES ($1, $2)")
        .bind(kim_id)
        .bind(album)
        .execute(&db.pool)
        .await
        .unwrap();
    let liked = [
        ("match", "all"),
        ("item.0.kind", "cond"),
        ("item.0.field", "liked"),
        ("item.0.op", "is_true"),
        ("item.1.kind", "cond"),
        ("item.1.field", "last_played"),
        ("item.1.op", "never"),
        ("sort", "random"),
        ("limit_unit", "tracks"),
        ("limit_n", "5"),
    ];
    kim.post(&format!("/playlists/{id}/rules"), &liked).await;
    assert_eq!(order(&kim.get(&path).await.body, &ALL), ["Rock 94"]);
    let none = [
        ("match", "any"),
        ("item.0.kind", "cond"),
        ("item.0.field", "genre"),
        ("item.0.op", "is"),
        ("item.0.v", "x"),
        ("sort", "title"),
        ("limit_unit", "tracks"),
        ("limit_n", "1"),
    ];
    kim.post(&format!("/playlists/{id}/rules"), &none).await;
    assert!(kim.get(&path).await.body.contains("No songs match these rules for you yet"));
    let any = [
        ("match", "any"),
        ("item.0.kind", "cond"),
        ("item.0.field", "plays"),
        ("item.0.op", "above"),
        ("item.0.v", "0"),
        ("sort", "title"),
        ("limit_unit", "tracks"),
        ("limit_n", "1"),
    ];
    kim.post(&format!("/playlists/{id}/rules"), &any).await;
    assert_eq!(order(&kim.get(&path).await.body, &ALL), ["Jazz 95"], "limit 1");

    let _ = std::fs::remove_dir_all(&base);
    db.drop().await;
}
