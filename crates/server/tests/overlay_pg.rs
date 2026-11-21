//! The owner's overlay end to end: edits change the catalog's effective
//! tags, albums keep their id when their title changes, removing an edit
//! brings the file's values back, and edits follow a track through a retag
//! and a move (phase 2 step 1).

mod common;

use std::path::PathBuf;

use cdrack_server::scan::{self, Outcome, Settings};
use common::audio;

const FRAMES: usize = 44_100;

struct Lib {
    base: PathBuf,
    music: PathBuf,
    settings: Settings,
}

impl Lib {
    fn new() -> Lib {
        let base = std::env::temp_dir().join(format!("cdrack-overlay-{}", uuid::Uuid::new_v4().simple()));
        let music = base.join("music");
        let cache = base.join("cache");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        Lib { base, music, settings: Settings { cache_dir: cache, workers: 2 } }
    }

    fn put(&self, rel: &str, bytes: &[u8]) {
        let p = self.music.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    }
}

impl Drop for Lib {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn track(seed: u32, n: &str, title: &str) -> Vec<u8> {
    audio::flac(
        seed,
        FRAMES,
        &[("TITLE", title), ("ARTIST", "Artist A"), ("ALBUMARTIST", "Artist A"), ("ALBUM", "Rec"), ("TRACKNUMBER", n)],
        None,
    )
}

async fn setup(db: &common::Db, lib: &Lib) -> i64 {
    lib.put("A/Rec/01.flac", &track(1, "1", "One"));
    lib.put("A/Rec/02.flac", &track(2, "2", "Two"));
    cdrack_server::cli::run(&db.pool, &lib.settings, &["library", "add", "Music", lib.music.to_str().unwrap()])
        .await
        .unwrap();
    let id: i64 =
        sqlx::query_scalar("SELECT id FROM libraries WHERE name = 'Music'").fetch_one(&db.pool).await.unwrap();
    assert!(matches!(scan::scan_library(&db.pool, id, &lib.settings).await.unwrap(), Outcome::Done(_)));
    id
}

async fn track_id(db: &common::Db, path: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM tracks WHERE path = $1").bind(path).fetch_one(&db.pool).await.unwrap()
}

async fn set(db: &common::Db, track: i64, field: &str, value: serde_json::Value) {
    let value = (!value.is_null()).then_some(value);
    sqlx::query(
        "INSERT INTO overlays (track_id, field, value) VALUES ($1, $2, $3) \
         ON CONFLICT (track_id, field) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(track)
    .bind(field)
    .bind(value)
    .execute(&db.pool)
    .await
    .unwrap();
}

async fn regroup(db: &common::Db, lib: &Lib, library: i64, refresh: &[i64]) {
    assert!(matches!(
        scan::regroup_library(&db.pool, library, &lib.settings, refresh).await.unwrap(),
        Outcome::Done(_)
    ));
}

async fn album_of(db: &common::Db, track: i64) -> (i64, String) {
    sqlx::query_as("SELECT a.id, a.title FROM tracks t JOIN albums a ON a.id = t.album_id WHERE t.id = $1")
        .bind(track)
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn edits_change_the_catalog_and_the_album_keeps_its_id() {
    let Some(db) = common::Db::new().await else { return };
    let lib = Lib::new();
    let library = setup(&db, &lib).await;
    let (one, two) = (track_id(&db, "A/Rec/01.flac").await, track_id(&db, "A/Rec/02.flac").await);
    let (album, title) = album_of(&db, one).await;
    assert_eq!(title, "Rec");

    // Retitle the album on both tracks, retitle one track, add an artist.
    for t in [one, two] {
        set(&db, t, "album", serde_json::json!("Rec (Remastered)")).await;
    }
    set(&db, one, "title", serde_json::json!("Uno")).await;
    set(&db, two, "artists", serde_json::json!(["Artist A", "Guest"])).await;
    regroup(&db, &lib, library, &[]).await;

    let (title, artist, search): (String, String, String) =
        sqlx::query_as("SELECT title, artist, search_text FROM tracks WHERE id = $1")
            .bind(one)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!((title.as_str(), artist.as_str()), ("Uno", "Artist A"));
    assert!(search.contains("uno") && search.contains("remastered"), "{search}");
    assert_eq!(album_of(&db, one).await, (album, "Rec (Remastered)".into()), "same album id, new title");
    assert_eq!(album_of(&db, two).await.0, album);
    let guests: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM track_artists ta JOIN artists ar ON ar.id = ta.artist_id \
         WHERE ta.track_id = $1 AND ar.name = 'Guest'",
    )
    .bind(two)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(guests, 1);

    // A cleared field hides the file's value; the title falls back to the file name.
    set(&db, two, "title", serde_json::Value::Null).await;
    regroup(&db, &lib, library, &[]).await;
    let t: String =
        sqlx::query_scalar("SELECT title FROM tracks WHERE id = $1").bind(two).fetch_one(&db.pool).await.unwrap();
    assert_eq!(t, "02");

    // Removing the edits brings the file's values back, album id kept.
    sqlx::query("DELETE FROM overlays").execute(&db.pool).await.unwrap();
    regroup(&db, &lib, library, &[one, two]).await;
    let titles: Vec<String> =
        sqlx::query_scalar("SELECT title FROM tracks ORDER BY path").fetch_all(&db.pool).await.unwrap();
    assert_eq!(titles, ["One", "Two"]);
    assert_eq!(album_of(&db, one).await, (album, "Rec".into()));
    let albums: i64 = sqlx::query_scalar("SELECT count(*) FROM albums").fetch_one(&db.pool).await.unwrap();
    assert_eq!(albums, 1);
}

#[tokio::test]
async fn an_edit_follows_its_track_through_a_retag_and_a_move() {
    let Some(db) = common::Db::new().await else { return };
    let lib = Lib::new();
    let library = setup(&db, &lib).await;
    let one = track_id(&db, "A/Rec/01.flac").await;
    set(&db, one, "title", serde_json::json!("Edited")).await;
    regroup(&db, &lib, library, &[]).await;

    // The file is retagged elsewhere (same audio, new title tag): the edit wins.
    lib.put("A/Rec/01.flac", &track(1, "1", "Retagged"));
    assert!(matches!(scan::scan_library(&db.pool, library, &lib.settings).await.unwrap(), Outcome::Done(_)));
    let (id, title): (i64, String) =
        sqlx::query_as("SELECT id, title FROM tracks WHERE path = 'A/Rec/01.flac'").fetch_one(&db.pool).await.unwrap();
    assert_eq!((id, title.as_str()), (one, "Edited"));

    // Moved and renamed: the same track, the edit still on it.
    std::fs::create_dir_all(lib.music.join("Elsewhere")).unwrap();
    std::fs::rename(lib.music.join("A/Rec/01.flac"), lib.music.join("Elsewhere/first.flac")).unwrap();
    assert!(matches!(scan::scan_library(&db.pool, library, &lib.settings).await.unwrap(), Outcome::Done(_)));
    let (id, title): (i64, String) = sqlx::query_as("SELECT id, title FROM tracks WHERE path = 'Elsewhere/first.flac'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!((id, title.as_str()), (one, "Edited"));
}

#[tokio::test]
async fn a_bad_overlay_row_is_skipped_not_fatal() {
    let Some(db) = common::Db::new().await else { return };
    let lib = Lib::new();
    let library = setup(&db, &lib).await;
    let one = track_id(&db, "A/Rec/01.flac").await;
    set(&db, one, "no_such_field", serde_json::json!("x")).await;
    set(&db, one, "track_number", serde_json::json!("not a number")).await;
    set(&db, one, "title", serde_json::json!("Still applied")).await;
    regroup(&db, &lib, library, &[]).await;
    let (title, n): (String, i32) = sqlx::query_as("SELECT title, track_number FROM tracks WHERE id = $1")
        .bind(one)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!((title.as_str(), n), ("Still applied", 1));
}
