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
    assert!(page.body.contains("Showing now: plain lyrics from the file&#39;s tags"), "{}", page.body);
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

/// What the stand-in's search knows: id, title, length in seconds,
/// synced lyrics, plain lyrics.
type Rec = (i64, &'static str, f64, Option<&'static str>, Option<&'static str>);

const RECORDS: &[Rec] = &[
    (10, "Tagged", 1.2, Some("[00:00.10]Search synced"), Some("Search plain")),
    (11, "Tagged", 1.0, Some("[00:00.10]Wrong song"), None),
    (12, "Tagged", 240.0, Some("[00:00.10]Too long"), None),
    (20, "Unknown", 1.0, None, Some("Plain hit")),
];

fn record(r: &Rec) -> serde_json::Value {
    serde_json::json!({
        "id": r.0, "trackName": r.1, "artistName": "Artist A", "albumName": if r.0 == 11 { "Other" } else { "Rec" },
        "duration": r.2, "instrumental": false, "syncedLyrics": r.3, "plainLyrics": r.4,
    })
}

/// A stand-in for lrclib.net: knows the track titled "Known" (exact
/// lookup) and a few others (search, by id), records what it was asked
/// and by whom.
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
        .route(
            "/api/search",
            axum::routing::get(
                |State(asked): State<Asked>, Query(q): Query<std::collections::HashMap<String, String>>| async move {
                    let title = q.get("track_name").cloned().unwrap_or_default();
                    asked.lock().unwrap().push(("search".into(), title.clone()));
                    let hits: Vec<serde_json::Value> = RECORDS.iter().filter(|r| r.1 == title).map(record).collect();
                    axum::Json(hits).into_response()
                },
            ),
        )
        .route(
            "/api/get/{id}",
            axum::routing::get(|axum::extract::Path(id): axum::extract::Path<i64>| async move {
                match RECORDS.iter().find(|r| r.0 == id) {
                    Some(r) => axum::Json(record(r)).into_response(),
                    None => StatusCode::NOT_FOUND.into_response(),
                }
            }),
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
    let lr = lyrics::Lrclib::new(&base, std::time::Duration::ZERO).unwrap();
    // The admin's Lyrics page (decision 86) before: two waiting, Known first.
    let o = lyrics::overview(&db.pool, "UTC").await.unwrap();
    assert_eq!((o.waiting, o.synced, o.plain, o.not_found), (2, 0, 0, 0));
    assert_eq!(o.next.first().and_then(|(t, _)| t.as_deref()), Some("Known"));
    let mut n = 0;
    while lyrics::lookup_next(&db.pool, &lr).await.unwrap() {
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
    let r = owner.post_run(&format!("/libraries/{}/write/lyrics", f.library), &[]).await;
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
    let r = owner.post_run(&format!("/libraries/{}/write/batches/{batch}/undo", f.library), &[]).await;
    assert!(r.body.contains("Lyrics files put back: 2."), "{}", r.body);
    assert!(!rec.join("03.lrc").exists() && !rec.join("02.lrc").exists());
    db.drop().await;
}

/// The phone's side: a paired device for `user`, made directly.
async fn device_token(db: &common::Db, user: i64) -> String {
    use sha2::Digest as _;
    let t = format!("{:0>43}", uuid::Uuid::new_v4().simple().to_string());
    sqlx::query("INSERT INTO devices (user_id, name, token_sha256) VALUES ($1, 'Phone', $2)")
        .bind(user)
        .bind(sha2::Sha256::digest(t.as_bytes()).to_vec())
        .execute(&db.pool)
        .await
        .unwrap();
    t
}

async fn v1(app: &axum::Router, method: &str, path: &str, token: &str) -> (StatusCode, serde_json::Value) {
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _;
    let req = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header("host", "music.test")
        .header("authorization", format!("Bearer {token}"))
        .body(axum::body::Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null))
}

async fn lrclib_row(db: &common::Db, track: i64) -> (Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT text, CASE WHEN retry_after = 'infinity' THEN 'never' WHEN retry_after <= now() THEN 'due' \
           WHEN retry_after IS NOT NULL THEN 'later' END FROM lyrics WHERE track_id = $1 AND source = 'lrclib'",
    )
    .bind(track)
    .fetch_optional(&db.pool)
    .await
    .unwrap()
    .unwrap_or((None, None))
}

/// Decision 89: looking a song up by hand (the web panel, the song's page,
/// the Lyrics tab, the phone), picking another match, forgetting a wrong
/// one, asking again in bulk; who may.
#[tokio::test]
async fn lookups_by_hand() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let (base, asked) = stand_in().await;
    let lr = lyrics::Lrclib::new(&base, std::time::Duration::ZERO).unwrap();
    let state = cdrack_server::AppState { lrclib: Some(lr.clone()), ..db.state() };
    let app = cdrack_server::router(state.clone());
    let (tagged, known, unknown) =
        (id_of(&db, "A/Rec/02.flac").await, id_of(&db, "A/Rec/03.flac").await, id_of(&db, "A/Rec/04.flac").await);
    let mut kim = Browser::new(app.clone());
    kim.sign_in("kim", &f.owner_pass).await;

    // "Tagged" has plain lyrics in its tags. The exact lookup has nothing,
    // the search has three: the synced one of the right length wins over
    // the file's plain lyrics; one 240 s long is never taken.
    let v = get_lyrics(&mut kim, tagged).await;
    assert_eq!((v["source"].as_str(), v["lookup"].as_bool()), (Some("embedded"), Some(true)), "{v}");
    let r = kim.post(&format!("/api/lyrics/{tagged}/lookup"), &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v: serde_json::Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(
        (v["source"].as_str(), v["synced"].as_bool(), texts(&v)),
        (Some("lrclib"), Some(true), vec!["Search synced".to_string()]),
        "{v}"
    );
    assert_eq!(v["message"], "Found synced lyrics.");
    assert!(asked.lock().unwrap().iter().any(|(k, q)| k == "search" && q == "Tagged"));

    // The song's page lists the other matches; picking one replaces it.
    let page = kim.post(&format!("/tracks/{tagged}/lyrics/lookup"), &[]).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.body.contains("Wrong song") && page.body.contains("Too long") && page.body.contains("In use"));
    assert!(page.body.contains("Your own text"), "the owner may type too");
    let r = kim.post(&format!("/tracks/{tagged}/lyrics/use"), &[("id", "11")]).await;
    assert_eq!(r.location(), Some(format!("/tracks/{tagged}/lyrics?done=used&result=synced")));
    assert_eq!(texts(&get_lyrics(&mut kim, tagged).await), ["Wrong song"]);
    // Wrong after all: forget it; the file's own lyrics show again and the
    // job never asks about it.
    kim.post(&format!("/tracks/{tagged}/lyrics/forget"), &[]).await;
    assert_eq!(get_lyrics(&mut kim, tagged).await["source"], "embedded");
    assert_eq!(lrclib_row(&db, tagged).await, (None, Some("never".into())));

    // "Unknown": only plain lyrics anywhere. Then, with synced lyrics kept
    // from before, a lookup that finds only plain ones keeps them.
    let page = kim.post(&format!("/tracks/{unknown}/lyrics/lookup"), &[]).await;
    assert!(page.body.contains("LRCLIB only has plain lyrics for this song."), "{}", page.body);
    assert_eq!(texts(&get_lyrics(&mut kim, unknown).await), ["Plain hit"]);
    sqlx::query("UPDATE lyrics SET text = '[00:00.30]Kept' WHERE track_id = $1 AND source = 'lrclib'")
        .bind(unknown)
        .execute(&db.pool)
        .await
        .unwrap();
    let page = kim.post(&format!("/tracks/{unknown}/lyrics/lookup"), &[]).await;
    assert!(page.body.contains("Nothing better at LRCLIB; the lyrics found before stay."), "{}", page.body);
    assert_eq!(texts(&get_lyrics(&mut kim, unknown).await), ["Kept"]);

    // The Lyrics tab: the owner's, with the counts, and a lookup there
    // comes back to it naming the song.
    let tab = kim.get(&format!("/libraries/{}/lyrics", f.library)).await;
    assert_eq!(tab.status, StatusCode::OK, "{}", tab.body);
    assert!(tab.body.contains("No lyrics (1)") && tab.body.contains("Synced (2)"), "{}", tab.body);
    assert!(tab.body.contains("Known") && tab.body.contains("Waiting for LRCLIB"), "{}", tab.body);
    let r =
        kim.post(&format!("/tracks/{known}/lyrics/lookup"), &[("from", "tab"), ("show", "none"), ("page", "1")]).await;
    let to = r.location().unwrap();
    assert!(to.starts_with(&format!("/libraries/{}/lyrics?show=none&page=1&looked={known}", f.library)), "{to}");
    assert!(kim.get(&to).await.body.contains("Known: Found synced lyrics."));

    // Plain lyrics on the tab ("Tagged", its own): ask for synced ones in
    // bulk; the job then asks about it although it has lyrics of its own.
    let tab = kim.get(&format!("/libraries/{}/lyrics?show=plain", f.library)).await;
    assert!(tab.body.contains("Look for synced lyrics for 1 song"), "{}", tab.body);
    let r = kim.post(&format!("/libraries/{}/lyrics/again", f.library), &[("what", "plain")]).await;
    assert_eq!(r.location(), Some(format!("/libraries/{}/lyrics?show=plain&done=queued&n=1", f.library)));
    assert_eq!(lrclib_row(&db, tagged).await, (None, Some("due".into())));
    assert!(lyrics::lookup_next(&db.pool, &lr).await.unwrap());
    // The exact lookup has nothing for it: it is not asked again by itself.
    assert_eq!(lrclib_row(&db, tagged).await, (None, Some("never".into())));
    assert!(!lyrics::lookup_next(&db.pool, &lr).await.unwrap(), "nothing else waits");

    // A reader sees no lookup and may not; an admin who does not own the
    // library may look up (the page has no editor for them) but not type.
    let mut sam = Browser::new(app.clone());
    sam.sign_in("sam", &f.reader_pass).await;
    assert_eq!(get_lyrics(&mut sam, tagged).await["lookup"], false);
    assert_eq!(sam.post(&format!("/api/lyrics/{tagged}/lookup"), &[]).await.status, StatusCode::NOT_FOUND);
    assert_eq!(sam.post(&format!("/tracks/{tagged}/lyrics/lookup"), &[]).await.status, StatusCode::NOT_FOUND);
    assert_eq!(sam.get(&format!("/libraries/{}/lyrics", f.library)).await.status, StatusCode::NOT_FOUND);
    let (ada, ada_pass) = accounts::create(&db.pool, "ada", "Ada", true).await.unwrap();
    let mut ada_b = Browser::new(app.clone());
    ada_b.sign_in("ada", &ada_pass).await;
    let page = ada_b.get(&format!("/tracks/{tagged}/lyrics")).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Find synced lyrics") && !page.body.contains("Your own text"), "{}", page.body);
    assert_eq!(ada_b.post(&format!("/tracks/{tagged}/lyrics/lookup"), &[]).await.status, StatusCode::OK);
    assert_eq!(
        ada_b.post(&format!("/tracks/{tagged}/lyrics"), &[("action", "remove")]).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(ada_b.get(&format!("/libraries/{}/lyrics", f.library)).await.status, StatusCode::NOT_FOUND);

    // The phone: the owner's device may, the reader's may not, and the
    // lyrics say so.
    let kim_id = accounts::by_name(&db.pool, "kim").await.unwrap().unwrap().id;
    let sam_id = accounts::by_name(&db.pool, "sam").await.unwrap().unwrap().id;
    let (kt, st) = (device_token(&db, kim_id).await, device_token(&db, sam_id).await);
    let (code, v) = v1(&app, "GET", &format!("/api/v1/lyrics/{unknown}"), &kt).await;
    assert_eq!((code, v["can_look_up"].as_bool()), (StatusCode::OK, Some(true)), "{v}");
    assert_eq!(v1(&app, "GET", &format!("/api/v1/lyrics/{unknown}"), &st).await.1["can_look_up"], false);
    let (code, v) = v1(&app, "POST", &format!("/api/v1/lyrics/{unknown}/lookup"), &kt).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let l: cdrack_core::api::LyricsLookup = serde_json::from_value(v).unwrap();
    assert_eq!(l.message, "Nothing better at LRCLIB; the lyrics found before stay.");
    assert!(l.lyrics.synced && l.lyrics.can_look_up);
    assert_eq!(v1(&app, "POST", &format!("/api/v1/lyrics/{unknown}/lookup"), &st).await.0, StatusCode::FORBIDDEN);
    // Lookups off: no flag, and a refusal.
    let off = db.app();
    assert_eq!(v1(&off, "GET", &format!("/api/v1/lyrics/{unknown}"), &kt).await.1["can_look_up"], false);
    assert_eq!(v1(&off, "POST", &format!("/api/v1/lyrics/{unknown}/lookup"), &kt).await.0, StatusCode::CONFLICT);
    let _ = ada;
    db.drop().await;
}

/// Decision 89: LRCLIB's synced lyrics shown over a song's own plain ones
/// are saved as its `.lrc` file too.
#[tokio::test]
async fn synced_from_lrclib_over_plain_becomes_the_lrc() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let (base, _) = stand_in().await;
    let lr = lyrics::Lrclib::new(&base, std::time::Duration::ZERO).unwrap();
    let tagged = id_of(&db, "A/Rec/02.flac").await;
    lyrics::lookup_track(&db.pool, &lr, tagged).await.unwrap();
    let state = cdrack_server::AppState { allow_file_writes: true, lrclib: Some(lr), ..db.state() };
    let mut kim = Browser::new(cdrack_server::router(state));
    kim.sign_in("kim", &f.owner_pass).await;
    let page = kim.get(&format!("/libraries/{}/write", f.library)).await;
    assert!(page.body.contains("Save 1 lyrics file"), "{}", page.body);
    let r = kim.post_run(&format!("/libraries/{}/write/lyrics", f.library), &[]).await;
    assert!(r.body.contains("Lyrics files saved: 1."), "{}", r.body);
    assert_eq!(std::fs::read_to_string(f.music.join("A/Rec/02.lrc")).unwrap(), "[00:00.10]Search synced\n");
    assert_eq!(get_lyrics(&mut kim, tagged).await["source"], "sidecar");
    db.drop().await;
}
