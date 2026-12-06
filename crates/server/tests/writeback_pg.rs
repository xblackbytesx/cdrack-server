//! Write to files end to end (phase 2 step 5): applied edits into FLAC and
//! MP3 files through the page, the catalog in step, a rescan with nothing
//! to do, undo back to the exact original bytes; writes off, a read-only
//! folder, a file changed since the scan, ID3v2.3 limits in the preview,
//! recovery after a crash, and nobody but the owner.

mod common;

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use axum::http::StatusCode;
use cdrack_core::overlay::{Field, FieldEdit, Value};
use cdrack_server::scan::{self, Outcome, Settings};
use cdrack_server::{AppState, accounts, changesets, libraries, router, writeback};
use common::audio;
use common::web::Browser;

const FRAMES: usize = 44_100;

struct Fixture {
    base: PathBuf,
    music: PathBuf,
    settings: Settings,
    library: i64,
    owner_id: i64,
    owner_pass: String,
    reader_pass: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.music, std::fs::Permissions::from_mode(0o755));
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn mp3(frames: &[(&str, &str)], seed: u32) -> Vec<u8> {
    let mut m = audio::id3v24(frames, None);
    m.extend(audio::mp3_audio(seed, FRAMES));
    m
}

fn id3v23(frames: &[(&str, &str)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (id, t) in frames {
        let mut p = vec![0u8];
        p.extend(t.as_bytes());
        body.extend(id.as_bytes());
        body.extend((p.len() as u32).to_be_bytes());
        body.extend([0, 0]);
        body.extend(p);
    }
    let n = body.len();
    let mut tag = b"ID3\x03\x00\x00".to_vec();
    tag.extend([(n >> 21) as u8 & 0x7f, (n >> 14) as u8 & 0x7f, (n >> 7) as u8 & 0x7f, n as u8 & 0x7f]);
    tag.extend(body);
    tag
}

async fn setup(db: &common::Db) -> Fixture {
    let base = std::env::temp_dir().join(format!("cdrack-writeback-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    let cache = base.join("cache");
    std::fs::create_dir_all(music.join("A/Rec")).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(
        music.join("A/Rec/01.flac"),
        audio::flac(1, FRAMES, &[("TITLE", "One"), ("ARTIST", "A"), ("ALBUM", "Rec"), ("TRACKNUMBER", "1")], None),
    )
    .unwrap();
    std::fs::write(
        music.join("A/Rec/02.mp3"),
        mp3(&[("TIT2", "Two"), ("TPE1", "A"), ("TALB", "Rec"), ("TRCK", "2")], 2),
    )
    .unwrap();
    let mut old = id3v23(&[("TIT2", "Three"), ("TPE1", "A"), ("TALB", "Rec"), ("TRCK", "3")]);
    old.extend(audio::mp3_audio(3, FRAMES));
    std::fs::write(music.join("A/Rec/03.mp3"), old).unwrap();
    let settings = Settings { cache_dir: cache, workers: 2 };
    let library =
        libraries::create(&db.pool, &db.state().scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    let (o, owner_pass) = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap();
    let (r, reader_pass) = accounts::create(&db.pool, "sam", "Sam", true).await.unwrap();
    libraries::set_owner(&db.pool, library, Some(o.id)).await.unwrap();
    libraries::grant(&db.pool, library, r.id).await.unwrap();
    assert!(matches!(scan::scan_library(&db.pool, library, &settings).await.unwrap(), Outcome::Done(_)));
    Fixture { base, music, settings, library, owner_id: o.id, owner_pass, reader_pass }
}

async fn browser(db: &common::Db, allow: bool, name: &str, pass: &str) -> Browser {
    let mut b = Browser::new(router(AppState { allow_file_writes: allow, ..db.state() }));
    b.sign_in(name, pass).await;
    b
}

async fn id_at(db: &common::Db, path: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM tracks WHERE path = $1").bind(path).fetch_one(&db.pool).await.unwrap()
}

async fn apply(db: &common::Db, f: &Fixture, changes: &[(i64, Field, FieldEdit)]) -> i64 {
    let cs = changesets::create(&db.pool, f.owner_id, f.library, None).await.unwrap();
    changesets::stage(&db.pool, f.owner_id, cs, changes).await.unwrap();
    assert!(matches!(
        changesets::apply(&db.pool, &f.settings, f.owner_id, cs).await.unwrap(),
        changesets::Applied::Applied { .. }
    ));
    cs
}

fn set(v: &str) -> FieldEdit {
    FieldEdit::Set(Value::Text(v.into()))
}

fn file_title(path: &std::path::Path) -> Option<String> {
    let p = cdrack_server::probe::probe(path).unwrap();
    cdrack_core::model::Track::from_tags(&p.bags).title
}

#[tokio::test]
async fn edits_go_into_the_files_and_come_back_out() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let (one, two) = (id_at(&db, "A/Rec/01.flac").await, id_at(&db, "A/Rec/02.mp3").await);
    let originals: Vec<Vec<u8>> =
        ["A/Rec/01.flac", "A/Rec/02.mp3"].iter().map(|p| std::fs::read(f.music.join(p)).unwrap()).collect();
    let cs = apply(
        &db,
        &f,
        &[
            (one, Field::Title, set("Uno")),
            (two, Field::Title, set("Dos")),
            (two, Field::Artists, FieldEdit::Set(Value::List(vec!["A".into(), "B".into()]))),
        ],
    )
    .await;
    let mut b = browser(&db, true, "kim", &f.owner_pass).await;
    let page = b.get(&format!("/libraries/{}/write?scope=changeset:{cs}", f.library)).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Write 2 files"), "{}", page.body);
    assert!(b.get(&format!("/changesets/{cs}")).await.body.contains("Write these to files"));

    let r = b.post_run(&format!("/libraries/{}/write", f.library), &[("scope", &format!("changeset:{cs}"))]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("Written: 2 files"), "{}", r.body);
    assert_eq!(file_title(&f.music.join("A/Rec/01.flac")).as_deref(), Some("Uno"));
    assert_eq!(file_title(&f.music.join("A/Rec/02.mp3")).as_deref(), Some("Dos"));
    let overlays: i64 = sqlx::query_scalar("SELECT count(*) FROM overlays").fetch_one(&db.pool).await.unwrap();
    assert_eq!(overlays, 0, "the files carry the edits now");
    let titles: Vec<String> =
        sqlx::query_scalar("SELECT title FROM tracks ORDER BY path").fetch_all(&db.pool).await.unwrap();
    assert_eq!(titles, ["Uno", "Dos", "Three"]);
    // No temporary file left; the next scan has nothing to do.
    let hidden = std::fs::read_dir(f.music.join("A/Rec"))
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with('.'));
    assert_eq!(hidden.count(), 0);
    let Outcome::Done(s) = scan::scan_library(&db.pool, f.library, &f.settings).await.unwrap() else { panic!() };
    assert_eq!((s.identified, s.retagged, s.new_tracks), (0, 0, 0), "{s:?}");
    assert_eq!(id_at(&db, "A/Rec/01.flac").await, one);

    // Undo: the exact original bytes, and the edits back in the overlay.
    let batch: i64 = sqlx::query_scalar("SELECT max(id) FROM write_batches").fetch_one(&db.pool).await.unwrap();
    let r = b.post_run(&format!("/libraries/{}/write/batches/{batch}/undo", f.library), &[]).await;
    assert!(r.body.contains("Undone: 2 files"), "{}", r.body);
    for (p, orig) in ["A/Rec/01.flac", "A/Rec/02.mp3"].iter().zip(&originals) {
        assert_eq!(&std::fs::read(f.music.join(p)).unwrap(), orig, "{p}");
    }
    let titles: Vec<String> =
        sqlx::query_scalar("SELECT title FROM tracks ORDER BY path").fetch_all(&db.pool).await.unwrap();
    assert_eq!(titles, ["Uno", "Dos", "Three"], "the edits live in the overlay again");
    let Outcome::Done(s) = scan::scan_library(&db.pool, f.library, &f.settings).await.unwrap() else { panic!() };
    assert_eq!((s.identified, s.retagged), (0, 0), "{s:?}");

    // A reader sees nothing of it.
    let mut sam = browser(&db, true, "sam", &f.reader_pass).await;
    assert_eq!(sam.get(&format!("/libraries/{}/write", f.library)).await.status, StatusCode::NOT_FOUND);
    let r = sam.post_run(&format!("/libraries/{}/write", f.library), &[("scope", "all")]).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    db.drop().await;
}

#[tokio::test]
async fn nothing_is_written_unless_everything_allows_it() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let (one, two, three) =
        (id_at(&db, "A/Rec/01.flac").await, id_at(&db, "A/Rec/02.mp3").await, id_at(&db, "A/Rec/03.mp3").await);
    apply(
        &db,
        &f,
        &[
            (one, Field::Title, set("Uno")),
            (two, Field::Title, set("Dos")),
            (three, Field::Artists, FieldEdit::Set(Value::List(vec!["A".into(), "B".into()]))),
        ],
    )
    .await;
    let before: Vec<Vec<u8>> =
        ["01.flac", "02.mp3", "03.mp3"].iter().map(|p| std::fs::read(f.music.join("A/Rec").join(p)).unwrap()).collect();
    let unchanged = || {
        ["01.flac", "02.mp3", "03.mp3"]
            .iter()
            .zip(&before)
            .all(|(p, b)| &std::fs::read(f.music.join("A/Rec").join(p)).unwrap() == b)
    };

    // Writes off.
    let mut off = browser(&db, false, "kim", &f.owner_pass).await;
    assert!(off.get(&format!("/libraries/{}/write", f.library)).await.body.contains("Writing to files is off"));
    let r = off.post_run(&format!("/libraries/{}/write", f.library), &[("scope", "all")]).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert!(unchanged());

    // A read-only folder. Root writes through 0555 (CI runs as root), so
    // the check runs only where the mode really keeps this user out.
    let mut b = browser(&db, true, "kim", &f.owner_pass).await;
    std::fs::set_permissions(&f.music, std::fs::Permissions::from_mode(0o555)).unwrap();
    std::fs::set_permissions(f.music.join("A/Rec"), std::fs::Permissions::from_mode(0o555)).unwrap();
    let probe = f.music.join(".cdrack-mode-probe");
    if std::fs::File::create(&probe).is_ok() {
        let _ = std::fs::remove_file(&probe);
        eprintln!("SKIP: running as a user that writes through 0555 (root); the read-only check needs another user");
    } else {
        let r = b.post_run(&format!("/libraries/{}/write", f.library), &[("scope", "all")]).await;
        assert_eq!(r.status, StatusCode::CONFLICT);
        assert!(r.body.contains("does not take a write"), "{}", r.body);
    }
    std::fs::set_permissions(f.music.join("A/Rec"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&f.music, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(unchanged());

    // The ID3v2.3 file cannot hold two artists: the preview says so.
    let page = b.get(&format!("/libraries/{}/write", f.library)).await.body;
    assert!(page.contains("Not written: Artists: several names need ID3v2.4"), "{page}");

    // A file changed on disk since the scan is skipped, the others written.
    let flac = f.music.join("A/Rec/01.flac");
    let mut bytes = std::fs::read(&flac).unwrap();
    bytes.push(0);
    std::fs::write(&flac, &bytes).unwrap();
    let r = b.post_run(&format!("/libraries/{}/write", f.library), &[("scope", "all")]).await;
    assert!(r.body.contains("Written: 1 file"), "{}", r.body);
    assert!(r.body.contains("changed on disk since the last scan"), "{}", r.body);
    assert_eq!(std::fs::read(&flac).unwrap(), bytes, "the changed file is left alone");
    assert_eq!(file_title(&f.music.join("A/Rec/02.mp3")).as_deref(), Some("Dos"));
    db.drop().await;
}

#[tokio::test]
async fn a_write_cut_short_is_cleaned_up_at_start() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let one = id_at(&db, "A/Rec/01.flac").await;
    let root: i64 = sqlx::query_scalar("SELECT id FROM library_roots").fetch_one(&db.pool).await.unwrap();
    let batch: i64 =
        sqlx::query_scalar("INSERT INTO write_batches (library_id, scope) VALUES ($1, 'all') RETURNING id")
            .bind(f.library)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    let temp = f.music.join("A/Rec/.cdrack-write-crashed");
    std::fs::write(&temp, b"half a file").unwrap();
    sqlx::query(
        "INSERT INTO write_journal (batch_id, track_id, root_id, path, container, temp_path, head_before, \
           size_before, mtime_before, tags_before, fields, head_after_sha256) \
         VALUES ($1, $2, $3, 'A/Rec/01.flac', 'flac', $4, '\\x00', 0, 0, '[]', '{title}', 'nope')",
    )
    .bind(batch)
    .bind(one)
    .bind(root)
    .bind(temp.to_str().unwrap())
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(writeback::recover(&db.pool).await.unwrap(), 1);
    assert!(!temp.exists());
    let state: String = sqlx::query_scalar("SELECT state FROM write_journal").fetch_one(&db.pool).await.unwrap();
    assert_eq!(state, "failed", "the original stayed");
    db.drop().await;
}

fn id3v1_tail() -> Vec<u8> {
    let mut t = b"TAG".to_vec();
    for v in ["Two", "A", "Rec"] {
        let mut f = v.as_bytes().to_vec();
        f.resize(30, 0);
        t.extend(f);
    }
    t.extend(b"1999");
    t.extend([0u8; 28]);
    t.extend([0, 2, 17]);
    t
}

#[tokio::test]
async fn leftover_tags_are_cleaned_up_and_put_back() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    // A FLAC with an ID3v2 tag in front (an album artist only it has, an
    // album that disagrees), an MP3 with an ID3v1 tail.
    let mut lead = audio::id3v24(&[("TIT2", "One"), ("TALB", "Other"), ("TPE2", "Album Artist")], None);
    lead.extend(std::fs::read(f.music.join("A/Rec/01.flac")).unwrap());
    std::fs::write(f.music.join("A/Rec/01.flac"), &lead).unwrap();
    let mut tail = std::fs::read(f.music.join("A/Rec/02.mp3")).unwrap();
    tail.extend(id3v1_tail());
    std::fs::write(f.music.join("A/Rec/02.mp3"), &tail).unwrap();
    assert!(matches!(scan::scan_library(&db.pool, f.library, &f.settings).await.unwrap(), Outcome::Done(_)));
    let before: Vec<(String, Option<String>, Option<String>)> =
        sqlx::query_as("SELECT title, album, album_artist FROM tracks ORDER BY path")
            .fetch_all(&db.pool)
            .await
            .unwrap();

    let mut b = browser(&db, true, "kim", &f.owner_pass).await;
    assert!(
        b.get(&format!("/libraries/{}/write", f.library))
            .await
            .body
            .contains(&format!("/libraries/{}/cleanup", f.library))
    );
    let page = b.get(&format!("/libraries/{}/cleanup", f.library)).await.body;
    assert!(page.contains("2 files with leftovers"), "{page}");
    assert!(page.contains("Album: take the leftover") && page.contains("Clean up 2 files"), "{page}");
    assert!(page.contains("Album artists: Album Artist"), "the copy is shown: {page}");

    let r = b.post_run(&format!("/libraries/{}/cleanup", f.library), &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("Cleaned: 2 files"), "{}", r.body);
    let flac = std::fs::read(f.music.join("A/Rec/01.flac")).unwrap();
    assert_eq!(&flac[..4], b"fLaC");
    let mp3 = std::fs::read(f.music.join("A/Rec/02.mp3")).unwrap();
    let bags = cdrack_server::probe::probe_bytes(&mp3).unwrap().bags;
    assert!(bags.iter().all(|b| b.format.is_id3v2()), "only the own tag is left: {bags:?}");
    // What CDRack shows is unchanged (the album artist copied in), and a
    // rescan has nothing to do.
    let after: Vec<(String, Option<String>, Option<String>)> =
        sqlx::query_as("SELECT title, album, album_artist FROM tracks ORDER BY path")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(after, before);
    let Outcome::Done(s) = scan::scan_library(&db.pool, f.library, &f.settings).await.unwrap() else { panic!() };
    assert_eq!((s.identified, s.retagged), (0, 0), "{s:?}");
    assert!(b.get(&format!("/libraries/{}/cleanup", f.library)).await.body.contains("No file has a leftover tag"));

    // Undo from the write history: the exact files again.
    let page = b.get(&format!("/libraries/{}/write", f.library)).await.body;
    assert!(page.contains("Leftover tag cleanup"), "{page}");
    let batch: i64 = sqlx::query_scalar("SELECT max(id) FROM write_batches").fetch_one(&db.pool).await.unwrap();
    let r = b.post_run(&format!("/libraries/{}/write/batches/{batch}/undo", f.library), &[]).await;
    assert!(r.body.contains("Undone: 2 files"), "{}", r.body);
    assert_eq!(std::fs::read(f.music.join("A/Rec/01.flac")).unwrap(), lead);
    assert_eq!(std::fs::read(f.music.join("A/Rec/02.mp3")).unwrap(), tail);

    // A reader cannot clean up.
    let mut sam = browser(&db, true, "sam", &f.reader_pass).await;
    assert_eq!(sam.get(&format!("/libraries/{}/cleanup", f.library)).await.status, StatusCode::NOT_FOUND);
    assert_eq!(sam.post_run(&format!("/libraries/{}/cleanup", f.library), &[]).await.status, StatusCode::NOT_FOUND);
    db.drop().await;
}

/// Decision 85: an uploaded cover written to the songs is also saved as
/// the folder's cover file (one remains: the other type goes), and undo
/// puts the folder back; a cover file changed since is left alone.
#[tokio::test]
async fn an_uploaded_cover_is_also_saved_beside_the_songs() {
    use std::os::unix::fs::PermissionsExt as _;
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let folder = f.music.join("A/Rec");
    std::fs::write(folder.join("cover.png"), b"an older png").unwrap();
    std::fs::set_permissions(folder.join("01.flac"), std::fs::Permissions::from_mode(0o640)).unwrap();
    let jpeg = audio::jpeg([200, 40, 40]);
    let hash = cdrack_server::editor::upload_cover(&db.pool, &db.state().scan.cache_dir, f.owner_id, jpeg.clone())
        .await
        .unwrap();
    let mut changes = Vec::new();
    for p in ["A/Rec/01.flac", "A/Rec/02.mp3", "A/Rec/03.mp3"] {
        changes.push((id_at(&db, p).await, Field::Cover, FieldEdit::Set(Value::Text(hash.clone()))));
    }
    let cs = apply(&db, &f, &changes).await;
    let mut b = browser(&db, true, "kim", &f.owner_pass).await;
    let r = b.post_run(&format!("/libraries/{}/write", f.library), &[("scope", &format!("changeset:{cs}"))]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("Written: 3 files") && r.body.contains("Cover file saved in 1 folder"), "{}", r.body);
    assert_eq!(std::fs::read(folder.join("cover.jpg")).unwrap(), jpeg, "the uploaded bytes, as they are");
    assert!(!folder.join("cover.png").exists(), "one cover file remains");
    // The cover file takes a song's permission bits (01.flac was first).
    let mode = std::fs::metadata(folder.join("cover.jpg")).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);
    // No temporary file left; the scan has nothing new to do.
    let hidden = std::fs::read_dir(&folder)
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with('.'));
    assert_eq!(hidden.count(), 0);

    // Undo: the folder as it was.
    let batch: i64 = sqlx::query_scalar("SELECT max(id) FROM write_batches").fetch_one(&db.pool).await.unwrap();
    let r = b.post_run(&format!("/libraries/{}/write/batches/{batch}/undo", f.library), &[]).await;
    assert!(r.body.contains("Undone: 3 files") && r.body.contains("Cover file put back in 1 folder"), "{}", r.body);
    assert!(!folder.join("cover.jpg").exists());
    assert_eq!(std::fs::read(folder.join("cover.png")).unwrap(), b"an older png");

    // Written again, then changed by hand: undo leaves it and says why.
    let r = b.post_run(&format!("/libraries/{}/write", f.library), &[("scope", "all")]).await;
    assert!(r.body.contains("Cover file saved in 1 folder"), "{}", r.body);
    std::fs::write(folder.join("cover.jpg"), b"edited by hand").unwrap();
    let batch: i64 = sqlx::query_scalar("SELECT max(id) FROM write_batches").fetch_one(&db.pool).await.unwrap();
    let r = b.post_run(&format!("/libraries/{}/write/batches/{batch}/undo", f.library), &[]).await;
    assert!(r.body.contains("the cover file changed since this write"), "{}", r.body);
    assert_eq!(std::fs::read(folder.join("cover.jpg")).unwrap(), b"edited by hand");
    db.drop().await;
}

/// Decision 99: a write cut off with its request (before write runs) left
/// its files written but the catalog and the overlay rolled back. The next
/// run knows those files from the journal and writes them again instead of
/// skipping them as changed on disk.
#[tokio::test]
async fn a_write_the_catalog_missed_is_taken_up_again() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let (one, two) = (id_at(&db, "A/Rec/01.flac").await, id_at(&db, "A/Rec/02.mp3").await);
    apply(&db, &f, &[(one, Field::Title, set("Uno")), (two, Field::Title, set("Dos"))]).await;
    let tracks: Vec<(i64, i64, i64)> =
        sqlx::query_as("SELECT id, size, mtime_ns FROM tracks").fetch_all(&db.pool).await.unwrap();
    let overlays: Vec<(i64, String, Option<serde_json::Value>)> =
        sqlx::query_as("SELECT track_id, field, value FROM overlays").fetch_all(&db.pool).await.unwrap();
    let mut b = browser(&db, true, "kim", &f.owner_pass).await;
    let r = b.post_run(&format!("/libraries/{}/write", f.library), &[("scope", "all")]).await;
    assert!(r.body.contains("Written: 2 files"), "{}", r.body);

    // The rollback a cut-off request did: the catalog as before the write.
    for (id, size, mtime) in &tracks {
        sqlx::query("UPDATE tracks SET size = $2, mtime_ns = $3 WHERE id = $1")
            .bind(id)
            .bind(size)
            .bind(mtime)
            .execute(&db.pool)
            .await
            .unwrap();
    }
    for (id, field, value) in &overlays {
        sqlx::query("INSERT INTO overlays (track_id, field, value) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(field)
            .bind(value)
            .execute(&db.pool)
            .await
            .unwrap();
    }
    assert!(b.get(&format!("/libraries/{}/write", f.library)).await.body.contains("Write 2 files"));

    let r = b.post_run(&format!("/libraries/{}/write", f.library), &[("scope", "all")]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("Written: 2 files") && !r.body.contains("changed on disk"), "{}", r.body);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM overlays").fetch_one(&db.pool).await.unwrap();
    assert_eq!(left, 0);
    assert_eq!(file_title(&f.music.join("A/Rec/01.flac")).as_deref(), Some("Uno"));
    let Outcome::Done(s) = scan::scan_library(&db.pool, f.library, &f.settings).await.unwrap() else { panic!() };
    assert_eq!((s.identified, s.retagged), (0, 0), "the catalog knows the files again: {s:?}");
    db.drop().await;
}
