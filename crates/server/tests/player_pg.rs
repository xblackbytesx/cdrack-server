//! The player's server side: the queue API (order, exact lengths,
//! ReplayGain, access), playback settings, and the hooks on the pages.

mod common;

use axum::http::StatusCode;
use cdrack_server::{accounts, libraries, scan};
use common::audio;
use common::web::Browser;

struct Setup {
    db: common::Db,
    b: Browser,
    base: std::path::PathBuf,
    album: i64,
    hidden_track: i64,
}

async fn setup() -> Option<Setup> {
    let db = common::Db::new().await?;
    let base = std::env::temp_dir().join(format!("cdrack-player-{}", uuid::Uuid::new_v4().simple()));
    let open = base.join("open");
    let closed = base.join("closed");
    let tags = |disc: &str, n: &str, title: &str| {
        vec![
            ("TITLE", title.to_string()),
            ("ARTIST", "Band".to_string()),
            ("ALBUM", "Double".to_string()),
            ("TRACKNUMBER", n.to_string()),
            ("DISCNUMBER", disc.to_string()),
            ("REPLAYGAIN_TRACK_GAIN", "-6.50 dB".to_string()),
            ("REPLAYGAIN_TRACK_PEAK", "0.95".to_string()),
            ("REPLAYGAIN_ALBUM_GAIN", "-7.00 dB".to_string()),
        ]
    };
    for (rel, seed, t) in [
        ("Band/Double/CD2/01.flac", 3, tags("2", "1", "Third")),
        ("Band/Double/CD1/02.flac", 2, tags("1", "2", "Second")),
        ("Band/Double/CD1/01.flac", 1, tags("1", "1", "First")),
    ] {
        let p = open.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let t: Vec<(&str, &str)> = t.iter().map(|(k, v)| (*k, v.as_str())).collect();
        std::fs::write(p, audio::flac(seed, 22_050, &t, None)).unwrap();
    }
    std::fs::create_dir_all(&closed).unwrap();
    std::fs::write(closed.join("x.flac"), audio::flac(9, 4410, &[("TITLE", "Hidden")], None)).unwrap();
    let settings = db.state().scan;
    let lib = libraries::create(&db.pool, &settings.cache_dir, "Open", &[open.to_str().unwrap()]).await.unwrap();
    let other = libraries::create(&db.pool, &settings.cache_dir, "Closed", &[closed.to_str().unwrap()]).await.unwrap();
    for id in [lib, other] {
        scan::scan_library(&db.pool, id, &settings).await.unwrap();
    }
    let (u, pass) = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap();
    libraries::grant(&db.pool, lib, u.id).await.unwrap();
    let mut b = Browser::new(db.app());
    b.sign_in("kim", &pass).await;
    let album = sqlx::query_scalar("SELECT id FROM albums WHERE title = 'Double'").fetch_one(&db.pool).await.unwrap();
    let hidden_track =
        sqlx::query_scalar("SELECT id FROM tracks WHERE title = 'Hidden'").fetch_one(&db.pool).await.unwrap();
    Some(Setup { db, b, base, album, hidden_track })
}

fn json(body: &[u8]) -> serde_json::Value {
    serde_json::from_slice(body).unwrap()
}

#[tokio::test]
async fn the_queue_api() {
    let Some(mut s) = setup().await else { return };
    let (st, h, body) = s.b.get_raw(&format!("/api/queue/album/{}", s.album), &[]).await;
    assert_eq!(st, StatusCode::OK);
    assert!(h.get("content-type").unwrap().to_str().unwrap().starts_with("application/json"));
    let items = json(&body);
    let titles: Vec<&str> = items.as_array().unwrap().iter().map(|i| i["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["First", "Second", "Third"], "disc 1 before disc 2, by position");
    let first = &items[0];
    assert_eq!(first["samples"], 22_050, "the exact sample count for gapless playback");
    assert_eq!(first["sample_rate"], 44_100);
    assert_eq!(first["codec"], "flac");
    assert_eq!(first["rg_track_gain"], -6.5);
    assert_eq!(first["rg_album_gain"], -7.0);
    assert_eq!(first["album"], "Double");

    let ids: Vec<i64> = items.as_array().unwrap().iter().map(|i| i["id"].as_i64().unwrap()).collect();
    let wanted = format!("{},{},{},{},junk,{}", ids[2], ids[0], s.hidden_track, 999_999, ids[1]);
    let (_, _, body) = s.b.get_raw(&format!("/api/queue/tracks?ids={wanted}"), &[]).await;
    let got: Vec<i64> = json(&body).as_array().unwrap().iter().map(|i| i["id"].as_i64().unwrap()).collect();
    assert_eq!(got, [ids[2], ids[0], ids[1]], "the order asked for; unreadable, missing and junk ids left out");
    let (_, _, body) = s.b.get_raw("/api/queue/tracks?ids=", &[]).await;
    assert_eq!(json(&body), serde_json::json!([]));

    let hidden_album: i64 = sqlx::query_scalar("SELECT album_id FROM tracks WHERE id = $1")
        .bind(s.hidden_track)
        .fetch_one(&s.db.pool)
        .await
        .unwrap();
    assert_eq!(s.b.get_raw(&format!("/api/queue/album/{hidden_album}"), &[]).await.0, StatusCode::NOT_FOUND);
    let mut anon = Browser::new(s.db.app());
    assert_eq!(anon.get_raw(&format!("/api/queue/album/{}", s.album), &[]).await.0, StatusCode::SEE_OTHER);
    let _ = std::fs::remove_dir_all(&s.base);
    s.db.drop().await;
}

#[tokio::test]
async fn playback_settings_and_page_hooks() {
    let Some(mut s) = setup().await else { return };
    let home = s.b.get("/").await.body;
    assert!(home.contains("data-quality=\"original\"") && home.contains("data-replay-gain=\"off\""));
    assert!(home.contains("/static/player.js"));

    let r = s.b.post("/settings/playback", &[("quality", "opus"), ("replay_gain", "album")]).await;
    assert_eq!(r.location().as_deref(), Some("/settings?done=playback"));
    let page = s.b.get("/settings?done=playback").await.body;
    assert!(page.contains("data-quality=\"opus\"") && page.contains("data-replay-gain=\"album\""));
    assert!(page.contains("Playback saved"));
    assert_eq!(
        s.b.post("/settings/playback", &[("quality", "wav"), ("replay_gain", "album")]).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    // The album page: play the album, from any track (indexes run across
    // discs), shuffle, queue whole or one track.
    let page = s.b.get(&format!("/albums/{}", s.album)).await.body;
    let a = s.album;
    for needle in [
        format!("data-play-album=\"{a}\" aria-label=\"Play Double\""),
        format!("data-play-album=\"{a}\" data-shuffle=\"on\""),
        format!("data-queue-album=\"{a}\" data-mode=\"add\""),
        format!("data-play-album=\"{a}\" data-index=\"0\" aria-label=\"Play First\""),
        format!("data-play-album=\"{a}\" data-index=\"2\" aria-label=\"Play Third\""),
        "data-mode=\"next\"".to_string(),
    ] {
        assert!(page.contains(&needle), "missing {needle}");
    }
    let albums = s.b.get("/albums").await.body;
    assert!(albums.contains(&format!("data-play-album=\"{a}\"")), "cards play their album");
    let search = s.b.get("/search?q=second").await.body;
    assert!(search.contains("data-play-tracks=\""), "search hits play their track");
    let _ = std::fs::remove_dir_all(&s.base);
    s.db.drop().await;
}
