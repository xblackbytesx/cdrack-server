//! The editor's pages end to end (phase 2 step 3): select tracks, the batch
//! form, helpers, the review with what happens to albums, Apply, the stale
//! path, history and revert; and that nobody but the owner gets in.

mod common;

use std::path::PathBuf;

use axum::http::StatusCode;
use cdrack_core::overlay::{Field, FieldEdit, Value};
use cdrack_server::scan::{self, Outcome, Settings};
use cdrack_server::{accounts, changesets, libraries};
use common::audio;
use common::web::Browser;

const FRAMES: usize = 44_100;

struct Lib {
    base: PathBuf,
    music: PathBuf,
    settings: Settings,
}

impl Drop for Lib {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

struct Fixture {
    lib: Lib,
    library: i64,
    owner: Browser,
    owner_id: i64,
    reader: Browser,
    album: i64,
    tracks: Vec<i64>,
}

fn flac(seed: u32, tags: &[(&str, &str)]) -> Vec<u8> {
    audio::flac(seed, FRAMES, tags, None)
}

async fn setup(db: &common::Db) -> Fixture {
    let base = std::env::temp_dir().join(format!("cdrack-editor-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    let cache = base.join("cache");
    std::fs::create_dir_all(music.join("A/Rec")).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    let common = [("ARTIST", "Artist A"), ("ALBUM", "Rec")];
    let tag = |title: Option<&'static str>, n: &'static str| {
        let mut t: Vec<(&str, &str)> = common.to_vec();
        t.push(("TRACKNUMBER", n));
        if let Some(title) = title {
            t.push(("TITLE", title));
        }
        t
    };
    std::fs::write(music.join("A/Rec/01 - One.flac"), flac(1, &tag(Some("One"), "1"))).unwrap();
    std::fs::write(music.join("A/Rec/02 - Two.flac"), flac(2, &tag(Some("Two"), "5"))).unwrap();
    // No title tag: the helper fills it from the file name.
    std::fs::write(music.join("A/Rec/03 - Three.flac"), flac(3, &tag(None, "9"))).unwrap();
    let lib = Lib { base, music, settings: Settings { cache_dir: cache, workers: 2 } };

    let library =
        libraries::create(&db.pool, &db.state().scan.cache_dir, "Music", &[lib.music.to_str().unwrap()]).await.unwrap();
    let (owner_user, owner_pass) = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap();
    let (reader_user, reader_pass) = accounts::create(&db.pool, "sam", "Sam", true).await.unwrap();
    libraries::set_owner(&db.pool, library, Some(owner_user.id)).await.unwrap();
    libraries::grant(&db.pool, library, reader_user.id).await.unwrap();
    assert!(matches!(scan::scan_library(&db.pool, library, &lib.settings).await.unwrap(), Outcome::Done(_)));
    let album: i64 = sqlx::query_scalar("SELECT id FROM albums").fetch_one(&db.pool).await.unwrap();
    let tracks: Vec<i64> = sqlx::query_scalar("SELECT id FROM tracks ORDER BY path").fetch_all(&db.pool).await.unwrap();
    let mut owner = Browser::new(db.app());
    owner.sign_in("kim", &owner_pass).await;
    let mut reader = Browser::new(db.app());
    reader.sign_in("sam", &reader_pass).await;
    Fixture { lib, library, owner, owner_id: owner_user.id, reader, album, tracks }
}

fn select_all<'a>(tracks: &'a [String], op: &'a str, go: Option<&'a str>) -> Vec<(&'a str, &'a str)> {
    let mut f = vec![("op", op)];
    if let Some(go) = go {
        f.push(("go", go));
    }
    f.extend(tracks.iter().map(|t| ("track", t.as_str())));
    f
}

fn changeset_id(location: &str) -> i64 {
    location.trim_start_matches("/changesets/").split('?').next().unwrap().parse().unwrap()
}

async fn album_title(db: &common::Db, album: i64) -> String {
    sqlx::query_scalar("SELECT title FROM albums WHERE id = $1").bind(album).fetch_one(&db.pool).await.unwrap()
}

#[tokio::test]
async fn the_owner_edits_an_album_reviews_applies_and_reverts() {
    let Some(db) = common::Db::new().await else { return };
    let mut f = setup(&db).await;
    let ids: Vec<String> = f.tracks.iter().map(i64::to_string).collect();

    let page = f.owner.get(&format!("/albums/{}", f.album)).await.body;
    assert!(page.contains("aria-label=\"Edit album\"") && page.contains("data-editable"), "owner controls");
    assert!(page.contains("href=\"/manage\""), "the Manage link for an owner");
    // The old address leads there; one library opens its overview.
    assert_eq!(f.owner.get("/edits").await.location().as_deref(), Some("/manage"));
    assert_eq!(f.owner.get("/manage").await.location(), Some(format!("/libraries/{}", f.library)));

    let r = f.owner.post("/selection", &select_all(&ids, "replace", Some("edit"))).await;
    assert_eq!(r.location().as_deref(), Some("/edit"));
    let edit = f.owner.get("/edit").await.body;
    assert!(edit.contains("Edit 3 tracks"), "{edit}");
    assert!(edit.contains("placeholder=\"Several values\""), "titles differ");
    assert!(edit.contains("name=\"v_album\" value=\"Rec\""), "the shared album");

    let r = f
        .owner
        .post("/edit", &[("v_album", "Rec (Remastered)"), ("s_album", "Rec"), ("v_title", ""), ("s_title", "")])
        .await;
    let location = r.location().expect("to the review");
    let draft = changeset_id(&location);
    let review = f.owner.get(&location).await.body;
    assert!(review.contains("Apply 3 changes"), "{review}");
    // The library's overview points at the draft first.
    let overview = f.owner.get(&format!("/libraries/{}", f.library)).await.body;
    assert!(
        overview.contains("A draft with 3 changes on 3 tracks")
            && overview.contains(&format!("href=\"/changesets/{draft}\"")),
        "{overview}"
    );
    assert!(review.contains("becomes") && review.contains("Rec (Remastered)"), "the album effect: {review}");
    assert_eq!(album_title(&db, f.album).await, "Rec", "nothing applied yet");

    let r = f.owner.post(&format!("/changesets/{draft}/apply"), &[]).await;
    assert_eq!(r.location(), Some(format!("/changesets/{draft}?done=applied")));
    assert_eq!(album_title(&db, f.album).await, "Rec (Remastered)");
    assert!(f.owner.get(&format!("/albums/{}", f.album)).await.body.contains("Rec (Remastered)"));
    let history = f.owner.get(&format!("/libraries/{}/edits", f.library)).await.body;
    assert!(history.contains("applied") && history.contains(&format!("/changesets/{draft}")));

    // Revert: a new draft, reviewed, then applied.
    let r = f.owner.post(&format!("/changesets/{draft}/revert"), &[]).await;
    let location = r.location().unwrap();
    let revert = changeset_id(&location);
    assert_ne!(revert, draft);
    assert!(f.owner.get(&location).await.body.contains(&format!("reverts <a href=\"/changesets/{draft}\"")));
    f.owner.post(&format!("/changesets/{revert}/apply"), &[]).await;
    assert_eq!(album_title(&db, f.album).await, "Rec");
    assert!(f.owner.get(&format!("/changesets/{draft}")).await.body.contains("Reverted changes"));
    db.drop().await;
}

#[tokio::test]
async fn helpers_errors_and_the_checkbox() {
    let Some(db) = common::Db::new().await else { return };
    let mut f = setup(&db).await;
    let ids: Vec<String> = f.tracks.iter().map(i64::to_string).collect();

    // A row's checkbox through htmx returns the bar.
    let r = f.owner.post_htmx("/selection", &[("one", &ids[2]), ("on", "1"), ("back", "/albums/1")]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("1 selected") && !r.body.contains("<main"), "{}", r.body);
    let r = f.owner.post_htmx("/selection", &[("one", &ids[2]), ("back", "/albums/1")]).await;
    assert!(r.body.contains("0 selected") && r.body.contains("hidden"), "unticked");
    let r = f.owner.post("/selection", &[("one", &ids[2]), ("on", "1"), ("back", "https://evil.example/")]).await;
    assert_eq!(r.location().as_deref(), Some("/edit"), "never back to another site");

    // Titles from file names: only the track without a title tag.
    let r = f.owner.post("/edit/helpers/titles", &[]).await;
    let draft = changeset_id(&r.location().unwrap());
    let changes = changesets::changes(&db.pool, f.owner_id, draft).await.unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].edit, FieldEdit::Set(Value::Text("Three".into())));

    // Number in order: 1, 5, 9 become 1, 2, 3; the same draft collects it.
    f.owner.post("/selection", &select_all(&ids, "replace", None)).await;
    let r = f.owner.post("/edit/helpers/number", &[]).await;
    assert_eq!(changeset_id(&r.location().unwrap()), draft, "one open draft per library");
    let numbers: Vec<_> = changesets::changes(&db.pool, f.owner_id, draft)
        .await
        .unwrap()
        .into_iter()
        .filter(|c| c.field == Field::TrackNumber)
        .map(|c| c.edit)
        .collect();
    assert_eq!(numbers, [FieldEdit::Set(Value::Number(2)), FieldEdit::Set(Value::Number(3))], "track 1 already is 1");

    // A bad value re-renders the form with the reason and what was typed.
    let r = f.owner.post("/edit", &[("v_track_total", "twelve"), ("s_track_total", "")]).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("track_total takes a number") && r.body.contains("value=\"twelve\""), "{}", r.body);
    // Nothing typed: nothing staged.
    let r = f.owner.post("/edit", &[("v_album", "Rec"), ("s_album", "Rec")]).await;
    assert!(r.body.contains("Nothing changed"));
    // Clearing is explicit.
    let r = f.owner.post("/edit", &[("a_disc_subtitle", "clear")]).await;
    assert!(r.location().is_some());

    // Remove a change from the draft, then discard the draft.
    let key = format!("{}:title", f.tracks[2]);
    f.owner.post(&format!("/changesets/{draft}/remove"), &[("change", &key)]).await;
    let left = changesets::changes(&db.pool, f.owner_id, draft).await.unwrap();
    assert!(left.iter().all(|c| c.field != Field::Title));
    let r = f.owner.post(&format!("/changesets/{draft}/discard"), &[]).await;
    assert_eq!(r.location(), Some(format!("/libraries/{}/edits?done=discarded", f.library)));
    db.drop().await;
}

#[tokio::test]
async fn a_stale_draft_shows_why_and_restages() {
    let Some(db) = common::Db::new().await else { return };
    let mut f = setup(&db).await;
    let ids: Vec<String> = f.tracks.iter().map(i64::to_string).collect();
    f.owner.post("/selection", &[("op", "replace"), ("track", &ids[0])]).await;
    let r = f.owner.post("/edit", &[("v_title", "Mine"), ("s_title", "One")]).await;
    let draft = changeset_id(&r.location().unwrap());

    // Meanwhile another changeset retitles the same track.
    let other = changesets::create(&db.pool, f.owner_id, f.library, None).await.unwrap();
    changesets::stage(
        &db.pool,
        f.owner_id,
        other,
        &[(f.tracks[0], Field::Title, FieldEdit::Set(Value::Text("Theirs".into())))],
    )
    .await
    .unwrap();
    changesets::apply(&db.pool, &f.lib.settings, f.owner_id, other).await.unwrap();

    let r = f.owner.post(&format!("/changesets/{draft}/apply"), &[]).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert!(r.body.contains("Changed since you staged") && r.body.contains("Theirs"), "{}", r.body);
    let key = format!("{}:title", f.tracks[0]);
    let r = f.owner.post(&format!("/changesets/{draft}/stale"), &[("change", &key)]).await;
    assert_eq!(r.location(), Some(format!("/changesets/{draft}?done=restaged")));
    f.owner.post(&format!("/changesets/{draft}/apply"), &[]).await;
    let title: String = sqlx::query_scalar("SELECT title FROM tracks WHERE id = $1")
        .bind(f.tracks[0])
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(title, "Mine");
    db.drop().await;
}

#[tokio::test]
async fn nobody_but_the_owner_edits() {
    let Some(db) = common::Db::new().await else { return };
    let mut f = setup(&db).await;
    let ids: Vec<String> = f.tracks.iter().map(i64::to_string).collect();
    f.owner.post("/selection", &select_all(&ids, "replace", None)).await;
    let r = f.owner.post("/edit", &[("v_album", "Mine"), ("s_album", "Rec")]).await;
    let draft = changeset_id(&r.location().unwrap());

    // An admin with a read grant sees no editing controls.
    let page = f.reader.get(&format!("/albums/{}", f.album)).await.body;
    assert!(!page.contains("data-editable") && !page.contains("Edit album") && !page.contains("href=\"/manage\""));
    // Selecting someone else's tracks selects nothing.
    f.reader.post("/selection", &select_all(&ids, "replace", None)).await;
    assert!(f.reader.get("/edit").await.body.contains("Nothing is selected"));
    for path in [format!("/changesets/{draft}")] {
        assert_eq!(f.reader.get(&path).await.status, StatusCode::NOT_FOUND);
    }
    for action in ["apply", "discard", "revert", "remove", "stale"] {
        let r = f.reader.post(&format!("/changesets/{draft}/{action}"), &[]).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{action}");
    }
    assert!(!f.reader.get("/manage").await.body.contains(&format!("/changesets/{draft}")));
    assert_eq!(f.reader.get(&format!("/libraries/{}/edits", f.library)).await.status, StatusCode::NOT_FOUND);
    assert_eq!(f.reader.get(&format!("/libraries/{}", f.library)).await.status, StatusCode::NOT_FOUND);
    assert_eq!(album_title(&db, f.album).await, "Rec");
    db.drop().await;
}

/// A noisy JPEG well over the 64 KB form limit, so the upload route's own
/// limit is what lets it through.
fn big_jpeg() -> Vec<u8> {
    let mut seed = 7u32;
    let img = image::RgbImage::from_fn(700, 700, |_, _| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        image::Rgb([(seed >> 16) as u8, (seed >> 8) as u8, seed as u8])
    });
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92).encode_image(&img).unwrap();
    assert!(out.len() > 64 * 1024);
    out
}

async fn album_cover(db: &common::Db, album: i64) -> Option<String> {
    sqlx::query_scalar("SELECT c.hash FROM albums a LEFT JOIN covers c ON c.id = a.cover_id WHERE a.id = $1")
        .bind(album)
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn an_uploaded_cover_is_staged_applied_and_taken_back() {
    let Some(db) = common::Db::new().await else { return };
    let mut f = setup(&db).await;
    let ids: Vec<String> = f.tracks.iter().map(i64::to_string).collect();
    assert_eq!(album_cover(&db, f.album).await, None, "the fixture has no cover");

    // Not an image: refused with the reason, nothing stored.
    f.owner.post("/selection", &select_all(&ids, "replace", None)).await;
    let r = f.owner.post_file("/edit/cover", "cover", "x.jpg", b"not an image at all").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("not an image CDRack can use"), "{}", r.body);
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM uploaded_covers").fetch_one(&db.pool).await.unwrap();
    assert_eq!(stored, 0);

    let jpeg = big_jpeg();
    let hash = cdrack_server::art::hash(&jpeg);
    let r = f.owner.post_file("/edit/cover", "cover", "front.jpg", &jpeg).await;
    let location = r.location().unwrap_or_else(|| panic!("{} {}", r.status, r.body));
    let draft = changeset_id(&location);
    let review = f.owner.get(&location).await.body;
    assert!(review.contains(&format!("/art/{hash}/256")) && review.contains("the files' cover"), "{review}");

    // The owner previews it; a reader cannot until an album uses it.
    let art = format!("/art/{hash}/256");
    assert_eq!(f.owner.get(&art).await.status, StatusCode::OK);
    assert_eq!(f.reader.get(&art).await.status, StatusCode::NOT_FOUND);
    assert_eq!(album_cover(&db, f.album).await, None, "nothing applied yet");

    f.owner.post(&format!("/changesets/{draft}/apply"), &[]).await;
    assert_eq!(album_cover(&db, f.album).await, Some(hash.clone()));
    assert_eq!(f.reader.get(&art).await.status, StatusCode::OK);
    assert!(f.reader.get(&format!("/albums/{}", f.album)).await.body.contains(&hash));
    // A rescan keeps it: the overlay wins over the files.
    assert!(matches!(scan::scan_library(&db.pool, f.library, &f.lib.settings).await.unwrap(), Outcome::Done(_)));
    assert_eq!(album_cover(&db, f.album).await, Some(hash.clone()));

    // Back to the files' cover (none here).
    assert!(f.owner.get("/edit").await.body.contains("Back to the files' cover"));
    let r = f.owner.post("/edit/helpers/cover-from-files", &[]).await;
    let back = changeset_id(&r.location().unwrap());
    f.owner.post(&format!("/changesets/{back}/apply"), &[]).await;
    assert_eq!(album_cover(&db, f.album).await, None);

    // Someone who owns nothing uploads nothing.
    let r = f.reader.post_file("/edit/cover", "cover", "front.jpg", &jpeg).await;
    assert!(r.body.contains("Nothing is selected"));
    db.drop().await;
}
