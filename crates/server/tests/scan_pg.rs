//! The scanner end to end over real (synthetic) FLAC and MP3 files: first
//! scan, rescan, move, retag, missing and back, unreadable files, a
//! vanished mount, the per-library lock, covers, and the report.

mod common;

use std::path::{Path, PathBuf};

use cdrack_server::scan::{self, Outcome, Settings, Summary};
use common::audio;

const FRAMES: usize = 44_100;

struct Lib {
    base: PathBuf,
    music: PathBuf,
    settings: Settings,
}

impl Lib {
    fn new() -> Lib {
        let base = std::env::temp_dir().join(format!("cdrack-scan-{}", uuid::Uuid::new_v4().simple()));
        let music = base.join("music");
        let cache = base.join("cache");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        Lib { base, music, settings: Settings { cache_dir: cache, workers: 3 } }
    }

    fn put(&self, rel: &str, bytes: &[u8]) {
        let p = self.music.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.music.join(rel)
    }
}

impl Drop for Lib {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn big_album_track(seed: u32, disc: &str, n: &str, title: &str) -> Vec<u8> {
    audio::flac(
        seed,
        FRAMES,
        &[
            ("TITLE", title),
            ("ARTIST", "Artist A"),
            ("ALBUMARTIST", "Artist A"),
            ("ALBUM", "Big Album"),
            ("TRACKNUMBER", n),
            ("DISCNUMBER", disc),
            ("DISCTOTAL", "2"),
            ("DATE", "1999"),
        ],
        None,
    )
}

fn single(title: &str) -> Vec<u8> {
    let mut f = audio::id3v24(
        &[("TIT2", title), ("TPE1", "Artist B"), ("TALB", "Single"), ("TRCK", "1/1")],
        Some(&audio::jpeg([20, 40, 220])),
    );
    f.extend(audio::mp3_audio(9, FRAMES));
    f
}

/// ID3v2.4 lists several values with NUL between them, and some taggers pad
/// with NUL: Postgres refuses NUL in jsonb (the owner's first scan failed).
fn nul_single() -> Vec<u8> {
    let mut f =
        audio::id3v24(&[("TIT2", "Padded\0"), ("TPE1", "Artist C\0Artist D"), ("TALB", "Duo"), ("TRCK", "1")], None);
    f.extend(audio::mp3_audio(11, FRAMES));
    f
}

#[tokio::test]
async fn nul_separated_id3_values_scan_into_postgres() {
    let Some(db) = common::Db::new().await else { return };
    let lib = Lib::new();
    lib.put("Duo/Duo/01.mp3", &nul_single());
    let id = add(&db, &lib).await;
    let s = scan(&db, id, &lib).await;
    assert_eq!((s.new_tracks, s.unreadable), (1, 0));
    let (title, artist): (String, String) =
        sqlx::query_as("SELECT title, artist FROM tracks").fetch_one(&db.pool).await.unwrap();
    assert_eq!((title.as_str(), artist.as_str()), ("Padded", "Artist C, Artist D"));
    let names: Vec<String> =
        sqlx::query_scalar("SELECT name FROM artists ORDER BY name").fetch_all(&db.pool).await.unwrap();
    assert_eq!(names, ["Artist C", "Artist D"]);
}

fn fill(lib: &Lib) {
    lib.put("Artist A/Big Album/CD1/01.flac", &big_album_track(1, "1", "1", "One"));
    lib.put("Artist A/Big Album/CD1/02.flac", &big_album_track(2, "1", "2", "Two"));
    lib.put("Artist A/Big Album/CD2/01.flac", &big_album_track(3, "2", "1", "Three"));
    lib.put("Artist A/Big Album/cover.jpg", &audio::jpeg([210, 30, 40]));
    lib.put("Artist B/Single/01.mp3", &single("Lonely"));
    let mut broken = b"fLaC".to_vec();
    broken.extend([0xAB; 64]);
    lib.put("Junk/broken.flac", &broken);
}

async fn scan(db: &common::Db, id: i64, lib: &Lib) -> Summary {
    match scan::scan_library(&db.pool, id, &lib.settings).await.unwrap() {
        Outcome::Done(s) => s,
        Outcome::Busy => panic!("busy"),
    }
}

async fn add(db: &common::Db, lib: &Lib) -> i64 {
    let out =
        cdrack_server::cli::run(&db.pool, &lib.settings, &["library", "add", "Music", lib.music.to_str().unwrap()])
            .await
            .unwrap();
    assert!(out.starts_with("library "), "{out}");
    sqlx::query_scalar("SELECT id FROM libraries WHERE name = 'Music'").fetch_one(&db.pool).await.unwrap()
}

async fn track_id(db: &common::Db, title: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM tracks WHERE title = $1").bind(title).fetch_one(&db.pool).await.unwrap()
}

#[tokio::test]
async fn first_scan_builds_the_catalog() {
    let Some(db) = common::Db::new().await else { return };
    let lib = Lib::new();
    fill(&lib);
    let id = add(&db, &lib).await;
    let s = scan(&db, id, &lib).await;
    assert_eq!(
        s,
        Summary { files_seen: 5, identified: 4, new_tracks: 4, unreadable: 1, albums: 2, ..Summary::default() }
    );

    // The double album: two discs in order, a folder cover with an accent.
    let (album_id, disc_total, artist_kind, cover): (i64, i32, String, Option<i64>) =
        sqlx::query_as("SELECT id, disc_total, artist_kind, cover_id FROM albums WHERE title = 'Big Album'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!((disc_total, artist_kind.as_str()), (2, "tagged"));
    let order: Vec<(String, i32, i32)> = sqlx::query_as(
        "SELECT title, album_disc, album_position FROM tracks WHERE album_id = $1 ORDER BY album_disc, album_position",
    )
    .bind(album_id)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(order, [("One".into(), 1, 1), ("Two".into(), 1, 2), ("Three".into(), 2, 1)]);
    let (hash, accent): (String, String) = sqlx::query_as("SELECT hash, accent FROM covers WHERE id = $1")
        .bind(cover.expect("folder cover"))
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert!(accent.starts_with('#'));
    for size in cdrack_server::art::SIZES {
        assert!(cdrack_server::art::thumb_path(&lib.settings.cache_dir, &hash, size).exists());
    }

    // The single: embedded cover, exact MP3 length from the LAME header.
    let (cover, kind): (Option<i64>, String) =
        sqlx::query_as("SELECT cover_id, artist_kind FROM albums WHERE title = 'Single'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(cover.is_some(), "embedded cover used");
    assert_eq!(kind, "track");
    let (codec, samples, delay, ms): (String, Option<i64>, Option<i32>, Option<i64>) =
        sqlx::query_as("SELECT codec, total_samples, encoder_delay, duration_ms FROM tracks WHERE title = 'Lonely'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(codec, "mp3");
    assert!(delay.is_some(), "LAME header read");
    assert_eq!(samples, Some(FRAMES as i64), "playable samples = what was encoded");
    assert_eq!(ms, Some(1000));
    let flac: (Option<i64>, Option<i16>) =
        sqlx::query_as("SELECT total_samples, bits_per_sample FROM tracks WHERE title = 'One'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(flac, (Some(FRAMES as i64), Some(16)));

    // Artists, linked by folded name.
    let names: Vec<String> =
        sqlx::query_scalar("SELECT name FROM artists ORDER BY name").fetch_all(&db.pool).await.unwrap();
    assert_eq!(names, ["Artist A", "Artist B"]);

    // A rescan reads nothing.
    let s = scan(&db, id, &lib).await;
    assert_eq!((s.identified, s.new_tracks, s.went_missing, s.unreadable), (0, 0, 0, 1));
    db.drop().await;
}

#[tokio::test]
async fn moves_retags_missing_and_back_keep_track_ids() {
    let Some(db) = common::Db::new().await else { return };
    let lib = Lib::new();
    fill(&lib);
    let id = add(&db, &lib).await;
    scan(&db, id, &lib).await;
    let three = track_id(&db, "Three").await;
    let lonely = track_id(&db, "Lonely").await;

    // Move one file, retag another.
    std::fs::rename(lib.path("Artist A/Big Album/CD2/01.flac"), lib.path("Artist A/Big Album/CD2/01 - Three.flac"))
        .unwrap();
    lib.put("Artist B/Single/01.mp3", &single("Lonely (Remastered)"));
    let s = scan(&db, id, &lib).await;
    assert_eq!((s.moved, s.retagged, s.new_tracks, s.went_missing), (1, 1, 0, 0), "{s:?}");
    assert_eq!(track_id(&db, "Three").await, three);
    assert_eq!(track_id(&db, "Lonely (Remastered)").await, lonely);

    // Gone, then back somewhere else.
    let moved = lib.path("Artist A/Big Album/CD2/01 - Three.flac");
    let bytes = std::fs::read(&moved).unwrap();
    std::fs::remove_file(&moved).unwrap();
    let s = scan(&db, id, &lib).await;
    assert_eq!(s.went_missing, 1);
    let missing: bool = sqlx::query_scalar("SELECT missing_since IS NOT NULL FROM tracks WHERE id = $1")
        .bind(three)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert!(missing);
    lib.put("Artist A/Big Album/Disc 2/01.flac", &bytes);
    let s = scan(&db, id, &lib).await;
    assert_eq!((s.returned, s.new_tracks), (1, 0), "{s:?}");
    assert_eq!(track_id(&db, "Three").await, three);
    db.drop().await;
}

#[tokio::test]
async fn a_vanished_mount_marks_nothing_missing() {
    let Some(db) = common::Db::new().await else { return };
    let lib = Lib::new();
    fill(&lib);
    let id = add(&db, &lib).await;
    scan(&db, id, &lib).await;

    let aside = lib.base.join("aside");
    std::fs::rename(&lib.music, &aside).unwrap();
    std::fs::create_dir(&lib.music).unwrap();
    let err = scan::scan_library(&db.pool, id, &lib.settings).await.unwrap_err();
    assert!(format!("{err:#}").contains("is the folder mounted"), "{err:#}");
    let missing: i64 = sqlx::query_scalar("SELECT count(*) FROM tracks WHERE missing_since IS NOT NULL")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(missing, 0);
    let state: String =
        sqlx::query_scalar("SELECT state FROM scans ORDER BY id DESC LIMIT 1").fetch_one(&db.pool).await.unwrap();
    assert_eq!(state, "failed");

    std::fs::remove_dir(&lib.music).unwrap();
    assert!(scan::scan_library(&db.pool, id, &lib.settings).await.is_err(), "a missing root fails too");
    std::fs::rename(&aside, &lib.music).unwrap();
    let s = scan(&db, id, &lib).await;
    assert_eq!((s.went_missing, s.new_tracks), (0, 0));
    db.drop().await;
}

#[tokio::test]
async fn one_scan_per_library_at_a_time() {
    let Some(db) = common::Db::new().await else { return };
    let lib = Lib::new();
    fill(&lib);
    let id = add(&db, &lib).await;
    let mut other = db.pool.acquire().await.unwrap();
    let _: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(0x6364_7261_636b_0000_i64 + id)
        .fetch_one(&mut *other)
        .await
        .unwrap();
    assert_eq!(scan::scan_library(&db.pool, id, &lib.settings).await.unwrap(), Outcome::Busy);
    other.close().await.unwrap();
    assert!(matches!(scan::scan_library(&db.pool, id, &lib.settings).await.unwrap(), Outcome::Done(_)));
    db.drop().await;
}

#[tokio::test]
async fn library_folders_are_validated() {
    let Some(db) = common::Db::new().await else { return };
    let lib = Lib::new();
    let id = add(&db, &lib).await;
    assert!(id > 0);
    let run = |args: Vec<String>| {
        let pool = db.pool.clone();
        let settings = lib.settings.clone();
        async move {
            let a: Vec<&str> = args.iter().map(String::as_str).collect();
            cdrack_server::cli::run(&pool, &settings, &a).await
        }
    };
    let music = lib.music.to_str().unwrap().to_string();
    let err = run(vec!["library".into(), "add".into(), "Again".into(), music.clone()]).await.unwrap_err();
    assert!(err.to_string().contains("overlaps"), "{err}");
    let err =
        run(vec!["library".into(), "add".into(), "Music".into(), lib.base.join("cache").to_str().unwrap().into()])
            .await
            .unwrap_err();
    assert!(err.to_string().contains("cache"), "{err}");
    let list = run(vec!["library".into(), "list".into()]).await.unwrap();
    assert!(list.contains("Music: 0 tracks") && list.contains("never"), "{list}");
    db.drop().await;
}

#[test]
fn the_report_shows_structure_only() {
    let lib = Lib::new();
    fill(&lib);
    let text = cdrack_server::report::report(Path::new(&lib.music), 2).unwrap();
    for secret in ["Artist A", "Artist B", "Big Album", "Single", "Lonely", "One", "Three", "Junk", "broken"] {
        assert!(!text.contains(secret), "the report leaks {secret:?}:\n{text}");
    }
    for expected in [
        "albums                   2",
        "unreadable               1 (unreadable tags or stream 1)",
        "MP3 with LAME gapless info   1 of 1",
        "vorbis ALBUMARTIST",
    ] {
        assert!(text.contains(expected), "missing {expected:?}:\n{text}");
    }
}

/// 128 bytes at the end of an MP3: title, artist, album, year, comment with
/// a track number (ID3v1.1), and the genre byte.
fn id3v1(title: &str, track: u8, genre: u8) -> Vec<u8> {
    let field = |s: &str, n: usize| {
        let mut b = s.as_bytes().to_vec();
        b.resize(n, 0);
        b
    };
    let mut t = b"TAG".to_vec();
    t.extend(field(title, 30));
    t.extend(field("Artist", 30));
    t.extend(field("Album", 30));
    t.extend(b"1999");
    t.extend(field("", 28));
    t.extend([0, track, genre]);
    t
}

#[test]
fn id3v1_genre_bytes_read_as_names_and_agree_with_id3v2() {
    use cdrack_core::leftovers::{self, Agreement};
    use cdrack_core::overlay::Field;
    use cdrack_core::tags::TagFormat;
    let dir = std::env::temp_dir().join(format!("cdrack-id3v1-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let audio = audio::mp3_audio(9, FRAMES);
    for (name, byte, expect) in [("rock.mp3", 17u8, Some("Rock")), ("none.mp3", 255, None)] {
        let mut bytes = audio::id3v24(&[("TIT2", "Song"), ("TCON", "Rock")], None);
        bytes.extend(&audio);
        bytes.extend(id3v1("Song", 1, byte));
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        let p = cdrack_server::probe::probe(&path).unwrap();
        let v1 = p.bags.iter().find(|b| b.format == TagFormat::Id3v1).expect("an ID3v1 bag");
        let genre = v1.entries.iter().find(|e| e.key == "GENRE").map(|e| e.value.as_str());
        assert_eq!(genre, expect, "{name}");
        let own = p.bags.iter().find(|b| b.format.is_id3v2());
        let genres = leftovers::compare(own, v1).into_iter().find(|(f, _)| *f == Field::Genres);
        assert_eq!(genres.map(|g| g.1), expect.map(|_| Agreement::Agrees), "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
