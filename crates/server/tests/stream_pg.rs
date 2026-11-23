//! Streaming over real FLAC and LAME MP3 files, through the router:
//! originals with ranges and access checks, the player stream sample-exact
//! (decoded with ffmpeg, which `CDRACK_FFMPEG` names; those checks SKIP
//! without it), transcodes, the shared job and cache, eviction, and library
//! files that are never written.

mod common;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::http::StatusCode;
use cdrack_server::transcode::Transcoder;
use cdrack_server::{accounts, libraries, scan};
use common::audio;
use common::web::Browser;

const FRAMES: usize = 44_100 * 2;

fn ffmpeg() -> String {
    std::env::var("CDRACK_FFMPEG").unwrap_or_else(|_| "ffmpeg".into())
}

fn have_ffmpeg() -> bool {
    std::process::Command::new(ffmpeg()).arg("-version").output().is_ok_and(|o| o.status.success())
}

/// Decode audio bytes with ffmpeg to interleaved stereo s16.
fn decode(bytes: &[u8]) -> Vec<i16> {
    let dir = std::env::temp_dir().join(format!("cdrack-decode-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("in");
    std::fs::write(&input, bytes).unwrap();
    let out = std::process::Command::new(ffmpeg())
        .args(["-nostdin", "-loglevel", "error", "-i"])
        .arg(&input)
        .args(["-f", "s16le", "-ac", "2", "-ar", "44100", "pipe:1"])
        .output()
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    out.stdout.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()
}

/// The shift (in frames) that best lines `got` up with `want` (left
/// channel); positive means `got` is late.
fn lag(want: &[i32], got: &[i16]) -> i64 {
    let w: Vec<f64> = want.iter().step_by(2).map(|&x| f64::from(x)).collect();
    let g: Vec<f64> = got.iter().step_by(2).map(|&x| f64::from(x)).collect();
    let (start, len) = (20_000usize, 4_000usize);
    let mut best = (f64::MIN, 0i64);
    for l in -2000i64..=2000 {
        let a = start as i64 + l;
        if a < 0 || a as usize + len > g.len() {
            continue;
        }
        let c: f64 = (0..len).map(|i| w[start + i] * g[a as usize + i]).sum();
        if c > best.0 {
            best = (c, l);
        }
    }
    best.1
}

struct Setup {
    db: common::Db,
    b: Browser,
    base: PathBuf,
    music: PathBuf,
    flac: i64,
    mp3: i64,
    flac_pcm: Vec<i32>,
    mp3_pcm: Vec<i32>,
}

async fn setup() -> Option<Setup> {
    let db = common::Db::new().await?;
    let base = std::env::temp_dir().join(format!("cdrack-stream-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    std::fs::create_dir_all(music.join("A")).unwrap();
    let flac_pcm = audio::sweep(FRAMES);
    let mp3_pcm: Vec<i32> = audio::sweep(FRAMES).iter().map(|s| s * 3 / 4).collect();
    std::fs::write(
        music.join("A/01.flac"),
        audio::flac_from(&flac_pcm, &[("TITLE", "Sweep"), ("ALBUM", "Tests")], None),
    )
    .unwrap();
    let mut mp3 = audio::id3v24(&[("TIT2", "Sweep MP3"), ("TALB", "Tests MP3")], None);
    mp3.extend(audio::mp3_from(&mp3_pcm));
    std::fs::write(music.join("A/02.mp3"), mp3).unwrap();
    // Read-only, like the production mount: any write would fail.
    for f in ["A/01.flac", "A/02.mp3"] {
        std::fs::set_permissions(music.join(f), std::fs::Permissions::from_mode(0o444)).unwrap();
    }
    std::fs::set_permissions(music.join("A"), std::fs::Permissions::from_mode(0o555)).unwrap();

    let settings = db.state().scan;
    let lib = libraries::create(&db.pool, &settings.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    scan::scan_library(&db.pool, lib, &settings).await.unwrap();
    let (u, pass) = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap();
    libraries::grant(&db.pool, lib, u.id).await.unwrap();
    let mut b = Browser::new(db.app());
    b.sign_in("kim", &pass).await;
    let id = |t: &'static str| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT id FROM tracks WHERE title = $1")
                .bind(t)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let (flac, mp3) = (id("Sweep").await, id("Sweep MP3").await);
    Some(Setup { db, b, base, music, flac, mp3, flac_pcm, mp3_pcm })
}

fn cleanup(base: &Path) {
    let a = base.join("music/A");
    let _ = std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o755));
    let _ = std::fs::remove_dir_all(base);
}

fn header(h: &axum::http::HeaderMap, name: &str) -> String {
    h.get(name).and_then(|v| v.to_str().ok()).unwrap_or("").to_string()
}

#[tokio::test]
async fn originals_with_ranges_and_access() {
    let Some(mut s) = setup().await else { return };
    let file = std::fs::read(s.music.join("A/01.flac")).unwrap();
    let mtime = std::fs::metadata(s.music.join("A/01.flac")).unwrap().modified().unwrap();

    let (st, h, body) = s.b.get_raw(&format!("/stream/{}/original", s.flac), &[]).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(header(&h, "content-type"), "audio/flac");
    assert_eq!(body, file);
    assert!(header(&h, "content-encoding").is_empty(), "audio is never compressed");
    let (st, h, body) = s
        .b
        .get_raw(&format!("/stream/{}/original", s.flac), &[("range", "bytes=100-199"), ("accept-encoding", "gzip")])
        .await;
    assert_eq!(st, StatusCode::PARTIAL_CONTENT);
    assert_eq!(header(&h, "content-range"), format!("bytes 100-199/{}", file.len()));
    assert_eq!(body, &file[100..200]);
    assert!(header(&h, "content-encoding").is_empty());
    let (_, h, _) = s.b.get_raw(&format!("/stream/{}/original", s.mp3), &[]).await;
    assert_eq!(header(&h, "content-type"), "audio/mpeg");

    // Not for others, not for unknown kinds, not signed out.
    assert_eq!(s.b.get_raw(&format!("/stream/{}/wav", s.flac), &[]).await.0, StatusCode::NOT_FOUND);
    assert_eq!(s.b.get_raw("/stream/999999/original", &[]).await.0, StatusCode::NOT_FOUND);
    let (outsider, pass) = accounts::create(&s.db.pool, "otto", "Otto", false).await.unwrap();
    let mut o = Browser::new(s.db.app());
    o.sign_in(&outsider.name, &pass).await;
    assert_eq!(o.get_raw(&format!("/stream/{}/original", s.flac), &[]).await.0, StatusCode::NOT_FOUND);
    let mut anon = Browser::new(s.db.app());
    assert_eq!(anon.get_raw(&format!("/stream/{}/original", s.flac), &[]).await.0, StatusCode::SEE_OTHER);

    // A symlink planted in the library folder reaches nothing outside it.
    let secret = s.base.join("secret.txt");
    std::fs::write(&secret, b"not music").unwrap();
    std::fs::set_permissions(s.music.join("A"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(s.music.join("A/02.mp3"), s.base.join("moved.mp3")).unwrap();
    std::os::unix::fs::symlink(&secret, s.music.join("A/02.mp3")).unwrap();
    let (st, _, body) = s.b.get_raw(&format!("/stream/{}/original", s.mp3), &[]).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert!(!body.windows(9).any(|w| w == b"not music"));

    assert_eq!(std::fs::metadata(s.music.join("A/01.flac")).unwrap().modified().unwrap(), mtime);
    cleanup(&s.base);
    s.db.drop().await;
}

#[tokio::test]
async fn the_player_stream_is_sample_exact() {
    let Some(mut s) = setup().await else { return };
    if !have_ffmpeg() {
        eprintln!("SKIP: no ffmpeg (set CDRACK_FFMPEG)");
        cleanup(&s.base);
        s.db.drop().await;
        return;
    }
    // FLAC: copied into fragmented MP4, every sample identical.
    let (st, h, body) = s.b.get_raw(&format!("/stream/{}/player", s.flac), &[]).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(header(&h, "content-type"), "audio/mp4");
    assert_eq!(&body[4..8], b"ftyp");
    let got = decode(&body);
    let want: Vec<i16> = s.flac_pcm.iter().map(|&x| x as i16).collect();
    assert_eq!(got.len(), want.len(), "FLAC: every frame, nothing added");
    assert!(got == want, "FLAC: bit-identical after the stream copy");

    // MP3: decoded with the LAME gapless trim: exactly the encoded frames,
    // not shifted (decision 24's open item, measured here).
    let (st, _, body) = s.b.get_raw(&format!("/stream/{}/player", s.mp3), &[]).await;
    assert_eq!(st, StatusCode::OK);
    let got = decode(&body);
    assert_eq!(got.len() / 2, FRAMES, "MP3: exactly the encoded samples");
    assert_eq!(lag(&s.mp3_pcm, &got), 0, "MP3: aligned to the first sample");

    // The second time it comes from the cache, with ranges.
    let (st, h, part) = s.b.get_raw(&format!("/stream/{}/player", s.flac), &[("range", "bytes=0-99")]).await;
    assert_eq!(st, StatusCode::PARTIAL_CONTENT, "cached: ranges work");
    assert_eq!(part.len(), 100);
    assert!(header(&h, "content-range").starts_with("bytes 0-99/"));
    cleanup(&s.base);
    s.db.drop().await;
}

#[tokio::test]
async fn transcodes_share_one_job_and_the_cache_stays_capped() {
    let Some(mut s) = setup().await else { return };
    if !have_ffmpeg() {
        eprintln!("SKIP: no ffmpeg (set CDRACK_FFMPEG)");
        cleanup(&s.base);
        s.db.drop().await;
        return;
    }
    // Opus and MP3 from the FLAC.
    let (st, h, opus) = s.b.get_raw(&format!("/stream/{}/opus", s.flac), &[]).await;
    assert_eq!((st, header(&h, "content-type").as_str()), (StatusCode::OK, "audio/ogg; codecs=opus"));
    let frames = decode(&opus).len() / 2;
    assert!(frames.abs_diff(FRAMES) < 2_000, "opus decodes to about the right length: {frames}");
    let (_, h, mp3) = s.b.get_raw(&format!("/stream/{}/mp3", s.flac), &[]).await;
    assert_eq!(header(&h, "content-type"), "audio/mpeg");
    assert!(decode(&mp3).len() / 2 >= FRAMES);
    // Decision 64: the finished files (from the cache now) say exactly how
    // long they are. The MP3 carries its LAME header (ffmpeg went back to
    // fill it in); the Ogg its last granule and its end padding.
    let (_, _, mp3) = s.b.get_raw(&format!("/stream/{}/mp3", s.flac), &[]).await;
    let info = cdrack_core::stream::mpeg(&mut mp3.as_slice()).unwrap().unwrap();
    assert_eq!(info.total_samples, Some(FRAMES as u64), "{info:?}");
    assert!(info.encoder_delay.is_some_and(|d| d > 0) && info.encoder_padding.is_some(), "{info:?}");
    let (_, _, opus) = s.b.get_raw(&format!("/stream/{}/opus", s.flac), &[]).await;
    let (exact, padding) = cdrack_server::transcode::ogg_opus_facts(&opus).unwrap();
    assert!(exact.abs_diff((FRAMES * 48_000 / 44_100) as u64) <= 1, "{exact}");
    assert!(padding < 960, "less than one 20 ms frame: {padding}");
    // An MP3 of 320 kbps asked for as MP3 is the original, untouched.
    let original = std::fs::read(s.music.join("A/02.mp3")).unwrap();
    let (_, _, same) = s.b.get_raw(&format!("/stream/{}/mp3", s.mp3), &[]).await;
    let kbps: Option<i32> = sqlx::query_scalar("SELECT bitrate_kbps FROM tracks WHERE id = $1")
        .bind(s.mp3)
        .fetch_one(&s.db.pool)
        .await
        .unwrap();
    assert!(same == original, "the original, untouched (stored bitrate {kbps:?})");

    // Three listeners at once: one ffmpeg, identical bytes, one cache file.
    let path = format!("/stream/{}/player", s.mp3);
    let (mut b1, mut b2, mut b3) =
        (Browser::new(s.b.app.clone()), Browser::new(s.b.app.clone()), Browser::new(s.b.app.clone()));
    for b in [&mut b1, &mut b2, &mut b3] {
        b.cookie = s.b.cookie.clone();
    }
    let (r1, r2, r3) = tokio::join!(b1.get_raw(&path, &[]), b2.get_raw(&path, &[]), b3.get_raw(&path, &[]));
    assert!(r1.2 == r2.2 && r2.2 == r3.2 && !r1.2.is_empty(), "every listener gets the same stream");
    let cache = s.db.state().scan.cache_dir.join("stream/player");
    let files: Vec<_> = walk(&cache).into_iter().filter(|p| !p.to_string_lossy().contains(".part-")).collect();
    assert_eq!(files.len(), 1, "one cache file: {files:?}");

    // Eviction: with a tiny cap only the newest file stays.
    let t = Arc::new(Transcoder::new(ffmpeg(), s.db.state().scan.cache_dir, 1, 1));
    let state = cdrack_server::AppState { transcoder: t, ..s.db.state() };
    let mut small = Browser::new(cdrack_server::router(state));
    small.cookie = s.b.cookie.clone();
    small.get_raw(&format!("/stream/{}/opus", s.mp3), &[]).await;
    // Eviction runs just after the job reports done: give it a moment.
    let mut opus_files = Vec::new();
    for _ in 0..40 {
        opus_files = walk(&s.db.state().scan.cache_dir.join("stream"));
        if opus_files.len() == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let names: Vec<String> = opus_files.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    assert_eq!(names.len(), 1, "only the newest file is kept under a 1-byte cap: {names:?}");
    assert!(names[0].contains("/opus/"));

    // Without ffmpeg, transcodes say so instead of starting a broken stream.
    let off = Arc::new(Transcoder::new("/nonexistent/ffmpeg".into(), s.db.state().scan.cache_dir, 0, 1));
    off.enabled.store(false, std::sync::atomic::Ordering::Relaxed);
    let mut no_ff = Browser::new(cdrack_server::router(cdrack_server::AppState { transcoder: off, ..s.db.state() }));
    no_ff.cookie = s.b.cookie.clone();
    assert_eq!(no_ff.get_raw(&format!("/stream/{}/opus", s.flac), &[]).await.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(no_ff.get_raw(&format!("/stream/{}/original", s.flac), &[]).await.0, StatusCode::OK);

    // Library files: unchanged.
    assert!(std::fs::read(s.music.join("A/02.mp3")).unwrap() == original, "library file unchanged");
    cleanup(&s.base);
    s.db.drop().await;
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            if e.path().is_dir() {
                stack.push(e.path());
            } else {
                out.push(e.path());
            }
        }
    }
    out
}
