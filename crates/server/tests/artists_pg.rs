//! Artist matching with MusicBrainz (phase 6 step 1, decisions 92 to 95)
//! against a stand-in: certain, to review, not found and from the files;
//! the owner's pick; the ids staged, applied, written into a FLAC and an
//! MP3 and undone to the exact bytes; who gets in; the cache.

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use cdrack_core::model::Track;
use cdrack_server::musicbrainz::{self, MusicBrainz};
use cdrack_server::scan::{self, Outcome, Settings};
use cdrack_server::{AppState, accounts, changesets, libraries, router};
use common::audio;
use common::web::Browser;

const FRAMES: usize = 44_100;
const A: &str = "11111111-1111-4111-8111-111111111111";
const A_TRIBUTE: &str = "22222222-2222-4222-8222-222222222222";
const T1: &str = "33333333-3333-4333-8333-333333333333";
const T2: &str = "44444444-4444-4444-8444-444444444444";
const K: &str = "55555555-5555-4555-8555-555555555555";

struct Fixture {
    base: PathBuf,
    music: PathBuf,
    settings: Settings,
    library: i64,
    owner: i64,
    owner_pass: String,
    reader_pass: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn flac(seed: u32, tags: &[(&str, &str)]) -> Vec<u8> {
    audio::flac(seed, FRAMES, tags, None)
}

async fn setup(db: &common::Db) -> Fixture {
    let base = std::env::temp_dir().join(format!("cdrack-artists-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    for d in ["A/Rec", "B/Twins", "C/Solo", "D/X", "E/Duo"] {
        std::fs::create_dir_all(music.join(d)).unwrap();
    }
    std::fs::create_dir_all(base.join("cache")).unwrap();
    std::fs::write(music.join("A/Rec/01.flac"), flac(1, &[("TITLE", "One"), ("ARTIST", "Artist A"), ("ALBUM", "Rec")]))
        .unwrap();
    let mut mp3 = audio::id3v24(&[("TIT2", "Two"), ("TPE1", "Artist A"), ("TALB", "Rec")], None);
    mp3.extend(audio::mp3_audio(2, FRAMES));
    std::fs::write(music.join("A/Rec/02.mp3"), mp3).unwrap();
    std::fs::write(music.join("B/Twins/01.flac"), flac(3, &[("TITLE", "Tw"), ("ARTIST", "Twin"), ("ALBUM", "Twins")]))
        .unwrap();
    std::fs::write(
        music.join("C/Solo/01.flac"),
        flac(4, &[("TITLE", "So"), ("ARTIST", "Known"), ("ALBUM", "Solo"), ("MUSICBRAINZ_ARTISTID", K)]),
    )
    .unwrap();
    std::fs::write(music.join("D/X/01.flac"), flac(5, &[("TITLE", "X"), ("ARTIST", "Nobody"), ("ALBUM", "X")]))
        .unwrap();
    std::fs::write(
        music.join("E/Duo/01.flac"),
        flac(6, &[("TITLE", "Du"), ("ARTIST", "Artist A"), ("ARTIST", "Twin"), ("ALBUM", "Duo")]),
    )
    .unwrap();
    let settings = Settings { cache_dir: base.join("cache"), workers: 2 };
    let library =
        libraries::create(&db.pool, &db.state().scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    let (o, owner_pass) = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap();
    let (r, reader_pass) = accounts::create(&db.pool, "sam", "Sam", false).await.unwrap();
    libraries::set_owner(&db.pool, library, Some(o.id)).await.unwrap();
    libraries::grant(&db.pool, library, r.id).await.unwrap();
    assert!(matches!(scan::scan_library(&db.pool, library, &settings).await.unwrap(), Outcome::Done(_)));
    Fixture { base, music, settings, library, owner: o.id, owner_pass, reader_pass }
}

/// Requests the stand-in answered.
type Asked = Arc<Mutex<Vec<String>>>;

fn artist(id: &str, name: &str, dis: &str) -> serde_json::Value {
    serde_json::json!({ "id": id, "name": name, "disambiguation": dis, "country": "GB", "type": "Group",
        "life-span": { "begin": "1990-01-01", "end": null } })
}

/// A stand-in for musicbrainz.org's `/ws/2`.
async fn stand_in() -> (String, Asked) {
    use axum::extract::{Query, State};
    use axum::response::IntoResponse;
    let asked: Asked = Arc::default();
    type Q = Query<std::collections::HashMap<String, String>>;
    let app = axum::Router::new()
        .route(
            "/ws/2/artist",
            axum::routing::get(|State(asked): State<Asked>, Query(q): Q| async move {
                let query = q.get("query").cloned().unwrap_or_default();
                asked.lock().unwrap().push(format!("artist {query}"));
                let name = query.split('"').nth(1).unwrap_or("").to_string();
                let found = match name.as_str() {
                    "Artist A" => vec![artist(A, "Artist A", ""), artist(A_TRIBUTE, "Artist A Tribute", "")],
                    "Twin" => vec![artist(T2, "Twin", "US duo"), artist(T1, "Twin", "UK band")],
                    _ => vec![],
                };
                axum::Json(serde_json::json!({ "artists": found })).into_response()
            }),
        )
        .route(
            "/ws/2/artist/{id}",
            axum::routing::get(|axum::extract::Path(id): axum::extract::Path<String>| async move {
                let (name, sort) = match id.as_str() {
                    A => ("Artist A", "A, Artist"),
                    K => ("Knöwn", "Knöwn"),
                    T1 => ("Twin", "Twin"),
                    _ => ("", ""),
                };
                axum::Json(serde_json::json!({ "id": id, "name": name, "sort-name": sort })).into_response()
            }),
        )
        .route(
            "/ws/2/release-group",
            axum::routing::get(|State(asked): State<Asked>, Query(q): Q| async move {
                let id = q.get("artist").cloned().unwrap_or_default();
                asked.lock().unwrap().push(format!("groups {id}"));
                let titles: &[&str] = match id.as_str() {
                    A => &["Rec (Deluxe Edition)", "Other"],
                    T1 => &["Twins"],
                    _ => &[],
                };
                let groups: Vec<_> = titles.iter().map(|t| serde_json::json!({ "title": t })).collect();
                axum::Json(serde_json::json!({ "release-groups": groups })).into_response()
            }),
        )
        .with_state(asked.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), asked)
}

async fn state_of(db: &common::Db, name: &str) -> (String, Option<String>) {
    sqlx::query_as(
        "SELECT m.state, m.mbid FROM artist_matches m JOIN artists a ON a.id = m.artist_id WHERE a.name = $1",
    )
    .bind(name)
    .fetch_one(&db.pool)
    .await
    .unwrap()
}

async fn artist_id(db: &common::Db, name: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM artists WHERE name = $1").bind(name).fetch_one(&db.pool).await.unwrap()
}

fn file_ids(path: &std::path::Path) -> Vec<String> {
    let bags = cdrack_server::probe::probe_bytes(&std::fs::read(path).unwrap()).unwrap().bags;
    Track::from_tags(&bags).mbid.artists
}

#[tokio::test]
async fn artists_are_matched_reviewed_staged_and_written() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let (url, asked) = stand_in().await;
    let mb = MusicBrainz::new(&url, std::time::Duration::ZERO).unwrap();
    let state = AppState { musicbrainz: Some(mb.clone()), allow_file_writes: true, ..db.state() };
    let mut kim = Browser::new(router(state.clone()));
    kim.sign_in("kim", &f.owner_pass).await;

    // The tab queues the library's artists; the files' id counts at once.
    let page = kim.get(&format!("/libraries/{}/artists", f.library)).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.body.contains("<dt>Artists</dt><dd>4</dd>"), "{}", page.body);
    assert_eq!(state_of(&db, "Known").await, ("files".into(), Some(K.into())));
    assert!(!page.body.contains("Add the ids to my draft"), "ids the files carry are nothing to add");
    let mut n = 0;
    while musicbrainz::match_next(&db.pool, &mb).await.unwrap() {
        n += 1;
        assert!(n < 10, "runs away");
    }
    assert_eq!(n, 3);
    // Certain: the exact name, with "Rec" among its release groups (the
    // tribute act is not exact). Twin: two of that name, so the owner
    // decides, the one with our album first. Nobody: no such artist.
    assert_eq!(state_of(&db, "Artist A").await, ("certain".into(), Some(A.into())));
    assert_eq!(state_of(&db, "Twin").await, ("review".into(), None));
    assert_eq!(state_of(&db, "Nobody").await, ("not_found".into(), None));
    let page = kim.get(&format!("/libraries/{}/artists", f.library)).await.body;
    assert!(page.contains("To review (1)") && page.contains("UK band") && page.contains("1 of your albums: Twins"));
    assert!(page.find("UK band").unwrap() < page.find("US duo").unwrap(), "our album first");
    assert!(page.contains(&format!("{url}/artist/{T1}")), "links to MusicBrainz");

    // Staging now: only tracks whose artists all have an id.
    let r = kim.post(&format!("/libraries/{}/artists/stage", f.library), &[]).await;
    let draft: i64 = r.location().unwrap().rsplit('/').next().unwrap().parse().unwrap();
    let changes = changesets::changes(&db.pool, f.owner, draft).await.unwrap();
    let staged: Vec<i64> = changes.iter().map(|c| c.track_id).collect();
    assert_eq!(staged.len(), 2, "the FLAC and MP3 of Artist A; Known's file has its id: {changes:?}");

    // The owner picks Twin (UK band); typed rubbish is refused.
    let twin = artist_id(&db, "Twin").await;
    let pick = format!("/libraries/{}/artists/{twin}/pick", f.library);
    assert_eq!(kim.post(&pick, &[("mbid", "nope")]).await.status, StatusCode::UNPROCESSABLE_ENTITY);
    let r = kim.post(&pick, &[("mbid", &format!("https://musicbrainz.org/artist/{T1}"))]).await;
    assert!(r.location().unwrap().ends_with("done=picked"));
    assert_eq!(state_of(&db, "Twin").await, ("owner".into(), Some(T1.into())));
    kim.post(&format!("/libraries/{}/artists/stage", f.library), &[]).await;
    let changes = changesets::changes(&db.pool, f.owner, draft).await.unwrap();
    assert_eq!(changes.len(), 4, "Twin's own track and the duo now: {changes:?}");
    let review = kim.get(&format!("/changesets/{draft}")).await.body;
    assert!(
        review.contains("MusicBrainz artist ids") && review.contains(&format!("Artist A ({A}); Twin ({T1})")),
        "{review}"
    );

    // Apply, then write: the FLAC gets one entry per id, the MP3 its frame.
    let r = kim.post(&format!("/changesets/{draft}/apply"), &[]).await;
    assert!(r.location().unwrap().contains("done=applied"), "{:?}", r.location());
    let duo = f.music.join("E/Duo/01.flac");
    let rec = f.music.join("A/Rec/02.mp3");
    let before: Vec<Vec<u8>> = [&duo, &rec].iter().map(|p| std::fs::read(p).unwrap()).collect();
    let r = kim.post_run(&format!("/libraries/{}/write", f.library), &[("scope", "all")]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("Written: 4 files"), "{}", r.body);
    assert_eq!(file_ids(&duo), [A, T1]);
    assert_eq!(file_ids(&rec), [A]);
    let Outcome::Done(s) = scan::scan_library(&db.pool, f.library, &f.settings).await.unwrap() else { panic!() };
    assert_eq!((s.retagged, s.new_tracks), (0, 0), "{s:?}");
    let batch: i64 = sqlx::query_scalar("SELECT max(id) FROM write_batches").fetch_one(&db.pool).await.unwrap();
    let r = kim.post_run(&format!("/libraries/{}/write/batches/{batch}/undo", f.library), &[]).await;
    assert!(r.body.contains("Undone: 4 files"), "{}", r.body);
    for (p, b) in [&duo, &rec].iter().zip(&before) {
        assert_eq!(&std::fs::read(p).unwrap(), b, "{}", p.display());
    }

    // Asking again uses the cache: no new requests for Artist A.
    let a = artist_id(&db, "Artist A").await;
    let asked_before = asked.lock().unwrap().len();
    kim.post(&format!("/libraries/{}/artists/{a}/again", f.library), &[]).await;
    assert!(musicbrainz::match_next(&db.pool, &mb).await.unwrap());
    assert_eq!(asked.lock().unwrap().len(), asked_before, "cached");
    assert_eq!(state_of(&db, "Artist A").await, ("certain".into(), Some(A.into())));

    // Step 2: MusicBrainz's own names, then the differences (decision 96).
    // Known is "Knöwn" there; Artist A sorts as "A, Artist"; Twin agrees.
    while musicbrainz::details_next(&db.pool, &mb).await.unwrap() {}
    let diffs = format!("/libraries/{}/artists?show=diffs", f.library);
    let page = kim.get(&diffs).await.body;
    assert!(page.contains("Differences (2)") && page.contains("Knöwn") && page.contains("A, Artist"), "{page}");
    let known = artist_id(&db, "Known").await;
    let r = kim.post(&format!("/libraries/{}/artists/{known}/use", f.library), &[("part", "name")]).await;
    assert!(r.location().unwrap().ends_with("done=used&n=1"), "{:?}", r.location());
    let draft: i64 =
        sqlx::query_scalar("SELECT max(id) FROM changesets WHERE state = 'draft'").fetch_one(&db.pool).await.unwrap();
    let changes = changesets::changes(&db.pool, f.owner, draft).await.unwrap();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0].field, cdrack_core::overlay::Field::Artists);
    assert!(kim.get(&diffs).await.body.contains("In your draft"));
    let r = kim.post(&format!("/libraries/{}/artists/{a}/keep", f.library), &[("part", "sort")]).await;
    assert!(r.location().unwrap().ends_with("done=kept"));
    assert!(kim.get(&diffs).await.body.contains("Differences (1)"), "the kept one goes");
    // Applied, the name is Knöwn's: the suggestion is gone.
    kim.post(&format!("/changesets/{draft}/apply"), &[]).await;
    musicbrainz::sync(&db.pool, f.library).await.unwrap();
    let page = kim.get(&diffs).await.body;
    assert!(page.contains("Differences (0)"), "{page}");

    // Only the owner gets in; without the switch the tab says so.
    let mut sam = Browser::new(router(state));
    sam.sign_in("sam", &f.reader_pass).await;
    assert_eq!(sam.get(&format!("/libraries/{}/artists", f.library)).await.status, StatusCode::NOT_FOUND);
    assert_eq!(sam.post(&pick, &[("none", "yes")]).await.status, StatusCode::NOT_FOUND);
    let mut off = Browser::new(db.app());
    off.sign_in("kim", &f.owner_pass).await;
    assert!(
        off.get(&format!("/libraries/{}/artists", f.library)).await.body.contains("Lookups at MusicBrainz are off")
    );
    db.drop().await;
}

async fn unstaged(db: &common::Db, library: i64) -> i64 {
    musicbrainz::counts(&db.pool, library).await.unwrap().unstaged
}

/// What the Artists tab put in the draft is offered again once it is no
/// longer there: a change removed, the draft discarded, a revert applied.
#[tokio::test]
async fn staging_is_offered_again_when_the_draft_loses_it() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let (url, _) = stand_in().await;
    let mb = MusicBrainz::new(&url, std::time::Duration::ZERO).unwrap();
    let mut kim = Browser::new(router(AppState { musicbrainz: Some(mb.clone()), ..db.state() }));
    kim.sign_in("kim", &f.owner_pass).await;
    musicbrainz::sync(&db.pool, f.library).await.unwrap();
    assert_eq!(unstaged(&db, f.library).await, 0, "Known's id is in its file: nothing to add");
    while musicbrainz::match_next(&db.pool, &mb).await.unwrap() {}
    assert_eq!(unstaged(&db, f.library).await, 1, "Artist A, matched for certain");
    let stage = format!("/libraries/{}/artists/stage", f.library);

    // A change removed from the draft.
    let r = kim.post(&stage, &[]).await;
    let draft: i64 = r.location().unwrap().rsplit('/').next().unwrap().parse().unwrap();
    assert_eq!(unstaged(&db, f.library).await, 0);
    let one = changesets::changes(&db.pool, f.owner, draft).await.unwrap()[0].track_id;
    changesets::unstage(&db.pool, f.owner, draft, one, cdrack_core::overlay::Field::ArtistIds).await.unwrap();
    assert_eq!(unstaged(&db, f.library).await, 1);

    // The draft discarded, names included.
    kim.post(&stage, &[]).await;
    let a = artist_id(&db, "Artist A").await;
    sqlx::query("UPDATE artist_matches SET mb_name = 'Artist Å' WHERE artist_id = $1")
        .bind(a)
        .execute(&db.pool)
        .await
        .unwrap();
    kim.post(&format!("/libraries/{}/artists/{a}/use", f.library), &[("part", "name")]).await;
    let page = kim.get(&format!("/libraries/{}/artists?show=diffs", f.library)).await.body;
    assert!(page.contains("In your draft"), "{page}");
    let r = kim.post(&format!("/changesets/{draft}/discard"), &[]).await;
    assert!(r.location().unwrap().contains("discarded"), "{:?}", r.location());
    assert_eq!(unstaged(&db, f.library).await, 1);
    let page = kim.get(&format!("/libraries/{}/artists?show=diffs", f.library)).await.body;
    assert!(!page.contains("In your draft") && page.contains("Use MusicBrainz"), "{page}");
    let page = kim.get(&format!("/libraries/{}/artists", f.library)).await.body;
    assert!(page.contains("Add the ids to my draft"), "{page}");

    // Applied, then reverted: offered again once the revert applies.
    let r = kim.post(&stage, &[]).await;
    let draft: i64 = r.location().unwrap().rsplit('/').next().unwrap().parse().unwrap();
    kim.post(&format!("/changesets/{draft}/apply"), &[]).await;
    assert_eq!(unstaged(&db, f.library).await, 0);
    let r = kim.post(&format!("/changesets/{draft}/revert"), &[]).await;
    let back: i64 = r.location().unwrap().rsplit('/').next().unwrap().split('?').next().unwrap().parse().unwrap();
    assert_eq!(unstaged(&db, f.library).await, 0, "not before the revert applies");
    kim.post(&format!("/changesets/{back}/apply"), &[]).await;
    assert_eq!(unstaged(&db, f.library).await, 1);
    db.drop().await;
}
