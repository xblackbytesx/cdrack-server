//! Recommendations (phase 6 step 4, decision 97) against a ListenBrainz
//! stand-in: similar artists fetched by id, "Because you play X" from our
//! own albums, "Not in your library" only when asked for, the phone's
//! answer, and a failed refresh keeping the last good list.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::http::StatusCode;
use cdrack_server::recommend::{self, ListenBrainz};
use cdrack_server::scan::{self, Outcome, Settings};
use cdrack_server::{accounts, libraries, musicbrainz};
use common::audio;
use common::web::Browser;

const S: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const L: &str = "aaaaaaaa-0000-4000-8000-000000000002";
const O: &str = "aaaaaaaa-0000-4000-8000-000000000003";
const T: &str = "aaaaaaaa-0000-4000-8000-000000000004";
const F: &str = "aaaaaaaa-0000-4000-8000-000000000005";
const X: &str = "aaaaaaaa-0000-4000-8000-000000000006";

/// A stand-in for labs.api.listenbrainz.org; answers 500 while `broken`.
async fn stand_in(broken: Arc<AtomicBool>) -> String {
    use axum::extract::{Query, State};
    use axum::response::IntoResponse;
    let app = axum::Router::new()
        .route(
            "/similar-artists/json",
            axum::routing::get(
                |State(broken): State<Arc<AtomicBool>>,
                 Query(q): Query<std::collections::HashMap<String, String>>| async move {
                    if broken.load(Ordering::SeqCst) {
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                    assert!(q.get("algorithm").is_some_and(|a| a.starts_with("session_based")));
                    let id = q.get("artist_mbids").cloned().unwrap_or_default();
                    let row = |m: &str, name: &str, score: i64| {
                        serde_json::json!({ "artist_mbid": m, "name": name, "comment": "", "score": score, "reference_mbid": id })
                    };
                    let found = if id == S {
                        vec![
                            row(S, "Seed", 999),
                            row(L, "Alike", 100),
                            row(O, "Also", 90),
                            row(T, "Third", 80),
                            row(X, "Outsider", 70),
                        ]
                    } else {
                        vec![]
                    };
                    axum::Json(found).into_response()
                },
            ),
        )
        .with_state(broken);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn recommendations_from_our_own_albums_and_beyond() {
    let Some(db) = common::Db::new().await else { return };
    let base = std::env::temp_dir().join(format!("cdrack-rec-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    let albums: &[(&str, &str, &str)] = &[
        ("Seed", S, "Seeds"),
        ("Alike", L, "Alike One"),
        ("Alike", L, "Alike Two"),
        ("Also", O, "Also"),
        ("Third", T, "Third"),
        ("Far", F, "Far"),
    ];
    for (i, (artist, id, album)) in albums.iter().enumerate() {
        let dir = music.join(artist).join(album);
        std::fs::create_dir_all(&dir).unwrap();
        let tags = [
            ("TITLE", "Song"),
            ("ARTIST", *artist),
            ("ALBUMARTIST", *artist),
            ("ALBUM", *album),
            ("MUSICBRAINZ_ARTISTID", *id),
            ("MUSICBRAINZ_ALBUMARTISTID", *id),
        ];
        std::fs::write(dir.join("01.flac"), audio::flac(i as u32 + 1, 44_100, &tags, None)).unwrap();
    }
    std::fs::create_dir_all(base.join("cache")).unwrap();
    let settings = Settings { cache_dir: base.join("cache"), workers: 2 };
    let library =
        libraries::create(&db.pool, &db.state().scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    let (kim, pass) = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap();
    libraries::set_owner(&db.pool, library, Some(kim.id)).await.unwrap();
    assert!(matches!(scan::scan_library(&db.pool, library, &settings).await.unwrap(), Outcome::Done(_)));
    // Kim plays Seed.
    sqlx::query(
        "INSERT INTO listens (user_id, track_id, album_id, client_id, started_at, played_ms, source, \
           title, artist, album, album_artist) \
         SELECT $1, t.id, t.album_id, gen_random_uuid(), now() - interval '1 day', 60000, 'web', \
           t.title, t.artist, t.album, t.album_artist \
         FROM tracks t, generate_series(1, 3) WHERE t.artist = 'Seed'",
    )
    .bind(kim.id)
    .execute(&db.pool)
    .await
    .unwrap();

    // The ids the files carry are matches already; their similar artists are fetched.
    musicbrainz::sync(&db.pool, library).await.unwrap();
    let broken = Arc::new(AtomicBool::new(false));
    let lb = ListenBrainz::new(&stand_in(broken.clone()).await, std::time::Duration::ZERO).unwrap();
    let mut n = 0;
    while recommend::fetch_next(&db.pool, &lb).await.unwrap() {
        n += 1;
        assert!(n < 10);
    }
    assert_eq!(n, 5, "one request per matched id in the library");

    // One shelf, our albums by Alike (one of two), Also and Third; the
    // seed itself and Far are not on it; nothing outside unless asked.
    let libs = vec![library];
    let r = recommend::for_person(&db.pool, kim.id, &libs, false).await.unwrap();
    assert_eq!(r.shelves.len(), 1);
    assert_eq!(r.shelves[0].because, "Seed");
    let artists: Vec<&str> = r.shelves[0].albums.iter().map(|a| a.artist()).collect();
    assert_eq!(artists, ["Alike", "Also", "Third"], "by similarity");
    assert!(r.outside.is_empty());
    let r = recommend::for_person(&db.pool, kim.id, &libs, true).await.unwrap();
    assert_eq!(r.outside.len(), 1);
    assert_eq!((r.outside[0].name.as_str(), r.outside[0].because.as_slice()), ("Outsider", &["Seed".to_string()][..]));

    // The web: the shelf on home; the opt-in in Settings brings the row.
    let mut b = Browser::new(cdrack_server::router(cdrack_server::AppState { recommendations: true, ..db.state() }));
    b.sign_in("kim", &pass).await;
    let home = b.get("/").await.body;
    assert!(home.contains("Because you play Seed") && home.contains("Alike") && !home.contains("Not in your library"));
    let r = b.post("/settings/recommendations", &[("outside", "on")]).await;
    assert_eq!(r.location().as_deref(), Some("/settings?done=recommendations"));
    let home = b.get("/").await.body;
    assert!(home.contains("Not in your library") && home.contains("Outsider"), "{home}");
    assert!(home.contains(&format!("/artist/{X}")), "links out");

    // The phone gets the same, as ids.
    use sha2::Digest as _;
    let token = format!("{:0>43}", uuid::Uuid::new_v4().simple().to_string());
    sqlx::query("INSERT INTO devices (user_id, name, token_sha256) VALUES ($1, 'Phone', $2)")
        .bind(kim.id)
        .bind(sha2::Sha256::digest(token.as_bytes()).to_vec())
        .execute(&db.pool)
        .await
        .unwrap();
    let (status, body) = common::get_bearer(&db.app(), "/api/v1/recommendations", &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let v: cdrack_core::api::Recommendations = serde_json::from_str(&body).unwrap();
    assert_eq!(v.shelves[0].because, "Seed");
    assert_eq!(v.shelves[0].albums.len(), 3);
    assert_eq!(v.outside[0].name, "Outsider");
    assert!(v.outside[0].link.ends_with(X));

    // A failed refresh keeps what was there.
    sqlx::query("UPDATE similar_fetched SET fetched_at = now() - interval '31 days'").execute(&db.pool).await.unwrap();
    broken.store(true, Ordering::SeqCst);
    assert!(recommend::fetch_next(&db.pool, &lb).await.is_err());
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM similar_artists").fetch_one(&db.pool).await.unwrap();
    assert_eq!(kept, 4, "Alike, Also, Third and Outsider stay");
    let _ = std::fs::remove_dir_all(&base);
    db.drop().await;
}
