//! Lyrics end to end (phase 2 step 7): .lrc files beside the audio, which
//! lyrics a track shows, the owner's replacement, and LRCLIB lookups
//! against a stand-in server (what is asked, the user agent, "not found"
//! not asked again).

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use cdrack_server::scan::{self, Outcome, Settings};
use cdrack_server::{accounts, libraries, lyrics};
use common::audio;
use common::web::Browser;

const FRAMES: usize = 44_100;

/// What the stand-in was asked: user agent and query.
type Asked = Arc<Mutex<Vec<(String, String)>>>;

struct Fixture {
    base: PathBuf,
    music: PathBuf,
    settings: Settings,
    library: i64,
    owner_pass: String,
    reader_pass: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn flac(seed: u32, title: &str, extra: &[(&str, &str)]) -> Vec<u8> {
    let mut tags = vec![("TITLE", title), ("ARTIST", "Artist A"), ("ALBUM", "Rec")];
    tags.extend_from_slice(extra);
    audio::flac(seed, FRAMES, &tags, None)
}

async fn setup(db: &common::Db) -> Fixture {
    let base = std::env::temp_dir().join(format!("cdrack-lyrics-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    let cache = base.join("cache");
    std::fs::create_dir_all(music.join("A/Rec")).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    // Plain lyrics in the tags, and a synced .lrc beside it: synced wins.
    std::fs::write(music.join("A/Rec/01.flac"), flac(1, "Embedded", &[("LYRICS", "Plain one\nPlain two")])).unwrap();
    std::fs::write(music.join("A/Rec/01.lrc"), "[ti:Embedded]\n[00:01.00]Synced one\n[00:02.50]Synced two\n").unwrap();
    // Only plain lyrics in the tags.
    std::fs::write(music.join("A/Rec/02.flac"), flac(2, "Tagged", &[("LYRICS", "Only tags")])).unwrap();
    // Nothing: LRCLIB's to find.
    std::fs::write(music.join("A/Rec/03.flac"), flac(3, "Known", &[])).unwrap();
    std::fs::write(music.join("A/Rec/04.flac"), flac(4, "Unknown", &[])).unwrap();
    let settings = Settings { cache_dir: cache, workers: 2 };
    let library =
        libraries::create(&db.pool, &db.state().scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    let (o, owner_pass) = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap();
    let (r, reader_pass) = accounts::create(&db.pool, "sam", "Sam", false).await.unwrap();
    accounts::create(&db.pool, "eve", "Eve", false).await.unwrap();
    libraries::set_owner(&db.pool, library, Some(o.id)).await.unwrap();
    libraries::grant(&db.pool, library, r.id).await.unwrap();
    assert!(matches!(scan::scan_library(&db.pool, library, &settings).await.unwrap(), Outcome::Done(_)));
    Fixture { base, music, settings, library, owner_pass, reader_pass }
}

async fn id_of(db: &common::Db, path: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM tracks WHERE path = $1").bind(path).fetch_one(&db.pool).await.unwrap()
}

async fn get_lyrics(b: &mut Browser, id: i64) -> serde_json::Value {
    let r = b.get(&format!("/api/lyrics/{id}")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    serde_json::from_str(&r.body).unwrap()
}

fn texts(v: &serde_json::Value) -> Vec<String> {
    v["lines"].as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap().to_string()).collect()
}

#[tokio::test]
async fn local_lyrics_sidecars_and_the_owners_text() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let (one, two) = (id_of(&db, "A/Rec/01.flac").await, id_of(&db, "A/Rec/02.flac").await);
    let mut kim = Browser::new(db.app());
    kim.sign_in("kim", &f.owner_pass).await;

    let v = get_lyrics(&mut kim, one).await;
    assert_eq!(v["source"], "sidecar", "synced beats plain: {v}");
    assert_eq!(v["synced"], true);
    assert_eq!(v["lines"][1]["ms"], 2500);
    assert_eq!(v["editable"], true);
    let v = get_lyrics(&mut kim, two).await;
    assert_eq!((v["source"].as_str(), v["synced"].as_bool()), (Some("embedded"), Some(false)));
    assert_eq!(texts(&v), ["Only tags"]);

    // The .lrc changes, then goes: the next scans follow.
    std::fs::write(f.music.join("A/Rec/01.lrc"), "[00:03.00]Changed\n").unwrap();
    scan::scan_library(&db.pool, f.library, &f.settings).await.unwrap();
    assert_eq!(texts(&get_lyrics(&mut kim, one).await), ["Changed"]);
    std::fs::remove_file(f.music.join("A/Rec/01.lrc")).unwrap();
    scan::scan_library(&db.pool, f.library, &f.settings).await.unwrap();
    let v = get_lyrics(&mut kim, one).await;
    assert_eq!(
        (v["source"].as_str(), texts(&v)),
        (Some("embedded"), vec!["Plain one".to_string(), "Plain two".into()])
    );

    // The owner replaces, removes, and goes back.
    let page = kim.get(&format!("/tracks/{one}/lyrics")).await;
    assert!(page.body.contains("Showing now: the file&#39;s tags"), "{}", page.body);
    let path = format!("/tracks/{one}/lyrics");
    let r = kim.post(&path, &[("action", "save"), ("text", "[00:00.50]Mine")]).await;
    assert_eq!(r.location(), Some(format!("/tracks/{one}/lyrics?done=saved")));
    let v = get_lyrics(&mut kim, one).await;
    assert_eq!(
        (v["source"].as_str(), v["synced"].as_bool(), texts(&v)),
        (Some("owner"), Some(true), vec!["Mine".to_string()])
    );
    assert_eq!(kim.post(&path, &[("action", "save"), ("text", "  ")]).await.status, StatusCode::UNPROCESSABLE_ENTITY);
    kim.post(&path, &[("action", "remove")]).await;
    let v = get_lyrics(&mut kim, one).await;
    assert!(v["source"].is_null() && texts(&v).is_empty(), "{v}");
    kim.post(&path, &[("action", "reset")]).await;
    assert_eq!(get_lyrics(&mut kim, one).await["source"], "embedded");

    // A reader reads but does not edit; someone without a grant gets nothing.
    let mut sam = Browser::new(db.app());
    sam.sign_in("sam", &f.reader_pass).await;
    assert_eq!(get_lyrics(&mut sam, one).await["editable"], false);
    assert_eq!(sam.get(&path).await.status, StatusCode::NOT_FOUND);
    assert_eq!(sam.post(&path, &[("action", "remove")]).await.status, StatusCode::NOT_FOUND);
    let eve_pass = accounts::reset_passphrase(&db.pool, accounts::by_name(&db.pool, "eve").await.unwrap().unwrap().id)
        .await
        .unwrap();
    let mut eve = Browser::new(db.app());
    eve.sign_in("eve", &eve_pass).await;
    assert_eq!(eve.get(&format!("/api/lyrics/{one}")).await.status, StatusCode::NOT_FOUND);
    db.drop().await;
}

/// A stand-in for lrclib.net: knows the track titled "Known", records what
/// it was asked and by whom.
async fn stand_in() -> (String, Asked) {
    use axum::extract::{Query, State};
    use axum::http::HeaderMap;
    use axum::response::IntoResponse;
    let asked: Asked = Arc::default();
    let app = axum::Router::new()
        .route(
            "/api/get",
            axum::routing::get(
                |State(asked): State<Asked>,
                 headers: HeaderMap,
                 Query(q): Query<std::collections::HashMap<String, String>>| async move {
                    let ua = headers.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                    let title = q.get("track_name").cloned().unwrap_or_default();
                    asked.lock().unwrap().push((
                        ua,
                        format!("{}|{}|{}|{}", q["artist_name"], title, q.get("album_name").cloned().unwrap_or_default(), q["duration"]),
                    ));
                    if title == "Known" {
                        axum::Json(serde_json::json!({
                            "plainLyrics": "Found plain", "syncedLyrics": "[00:00.20]Found synced", "instrumental": false
                        }))
                        .into_response()
                    } else {
                        (StatusCode::NOT_FOUND, axum::Json(serde_json::json!({ "message": "not found" }))).into_response()
                    }
                },
            ),
        )
        .with_state(asked.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), asked)
}

#[tokio::test]
async fn lrclib_is_asked_only_about_tracks_without_lyrics() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let (base, asked) = stand_in().await;
    let client = lyrics::client().unwrap();
    // The admin's Lyrics page (decision 86) before: two waiting, Known first.
    let o = lyrics::overview(&db.pool, "UTC").await.unwrap();
    assert_eq!((o.waiting, o.synced, o.plain, o.not_found), (2, 0, 0, 0));
    assert_eq!(o.next.first().and_then(|(t, _)| t.as_deref()), Some("Known"));
    let mut n = 0;
    while lyrics::lookup_next(&db.pool, &client, &base).await.unwrap() {
        n += 1;
        assert!(n < 10, "runs away");
    }
    assert_eq!(n, 2, "only the two tracks without lyrics");
    let asked = asked.lock().unwrap().clone();
    assert!(asked.iter().all(|(ua, _)| ua.starts_with("CDRack/")), "{asked:?}");
    let queries: Vec<&str> = asked.iter().map(|(_, q)| q.as_str()).collect();
    assert_eq!(queries, ["Artist A|Known|Rec|1", "Artist A|Unknown|Rec|1"]);

    let known = id_of(&db, "A/Rec/03.flac").await;
    let mut kim = Browser::new(db.app());
    kim.sign_in("kim", &f.owner_pass).await;
    let v = get_lyrics(&mut kim, known).await;
    assert_eq!((v["source"].as_str(), texts(&v)), (Some("lrclib"), vec!["Found synced".to_string()]));
    // "Not found" waits 30 days.
    let retry: bool = sqlx::query_scalar(
        "SELECT retry_after > now() + interval '29 days' FROM lyrics WHERE source = 'lrclib' AND text IS NULL",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(retry);

    // After: one synced, one not found yet, nothing waiting; both answers listed.
    let o = lyrics::overview(&db.pool, "UTC").await.unwrap();
    assert_eq!((o.waiting, o.synced, o.plain, o.not_found), (0, 1, 0, 1));
    let results: Vec<(&str, &str)> =
        o.recent.iter().map(|r| (r.title.as_deref().unwrap_or(""), r.result.as_str())).collect();
    assert_eq!(results.len(), 2);
    assert!(results.contains(&("Known", "synced")) && results.contains(&("Unknown", "not found")), "{results:?}");
    assert!(o.recent.iter().find(|r| r.result == "not found").unwrap().retry.is_some());
    // Admins only; here the job was never started, so the page says it is off.
    let (_, ada_pass) = accounts::create(&db.pool, "ada", "Ada", true).await.unwrap();
    let mut ada = Browser::new(db.app());
    ada.sign_in("ada", &ada_pass).await;
    let page = ada.get("/admin/lyrics").await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Lookups at LRCLIB are off"), "{}", page.body);
    assert!(
        page.body.contains("<dt>Synced</dt><dd>1</dd>") && page.body.contains("<dt>Not found yet</dt><dd>1</dd>"),
        "{}",
        page.body
    );
    assert!(page.body.contains("Unknown") && page.body.contains("not found"), "{}", page.body);
    assert_ne!(kim.get("/admin/lyrics").await.status, StatusCode::OK, "not for a library owner");

    // Decision 87: lyrics living only in CDRack saved as .lrc files. The
    // owner's own text for "Tagged" (which has plain lyrics in its tags)
    // counts too; "Embedded" (its own .lrc) and "Unknown" (none) do not.
    let tagged = id_of(&db, "A/Rec/02.flac").await;
    lyrics::set_owner_text(&db.pool, tagged, Some("[00:03.00]Mine")).await.unwrap();
    let mut owner =
        Browser::new(cdrack_server::router(cdrack_server::AppState { allow_file_writes: true, ..db.state() }));
    owner.sign_in("kim", &f.owner_pass).await;
    let page = owner.get(&format!("/libraries/{}/write", f.library)).await;
    assert!(page.body.contains("Save 2 lyrics files"), "{}", page.body);
    let r = owner.post(&format!("/libraries/{}/write/lyrics", f.library), &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("Lyrics files saved: 2."), "{}", r.body);
    let rec = f.music.join("A/Rec");
    assert_eq!(std::fs::read_to_string(rec.join("03.lrc")).unwrap(), "[00:00.20]Found synced\n");
    assert_eq!(std::fs::read_to_string(rec.join("02.lrc")).unwrap(), "[00:03.00]Mine\n");
    // The catalog follows at once: Known's lyrics now come from its file.
    let v = get_lyrics(&mut kim, known).await;
    assert_eq!(v["source"].as_str(), Some("sidecar"));
    let page = owner.get(&format!("/libraries/{}/write", f.library)).await;
    assert!(
        page.body.contains("No lyrics to save") && page.body.contains("Lyrics as .lrc files</td>"),
        "{}",
        page.body
    );
    // A scan finds the files as written: nothing to reread.
    assert!(matches!(scan::scan_library(&db.pool, f.library, &f.settings).await.unwrap(), Outcome::Done(_)));
    assert_eq!(get_lyrics(&mut kim, known).await["source"].as_str(), Some("sidecar"));
    // Undo: the files go.
    let batch: i64 = sqlx::query_scalar("SELECT max(id) FROM write_batches").fetch_one(&db.pool).await.unwrap();
    let r = owner.post(&format!("/libraries/{}/write/batches/{batch}/undo", f.library), &[]).await;
    assert!(r.body.contains("Lyrics files put back: 2."), "{}", r.body);
    assert!(!rec.join("03.lrc").exists() && !rec.join("02.lrc").exists());
    db.drop().await;
}
