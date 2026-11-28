//! ReplayGain measuring (phase 2 step 6): the measurement against the EBU
//! conformance tone, gains and peaks from FLAC and MP3, the job queue after
//! a scan, what the player gets (the file's values win unless the library
//! prefers computed ones), requeueing, and the owner's controls.

mod common;

use std::path::PathBuf;

use axum::http::StatusCode;
use cdrack_server::scan::{self, Outcome, Settings};
use cdrack_server::{AppState, accounts, jobs, libraries, loudness, router};
use common::audio;
use common::web::Browser;

/// A stereo 1 kHz sine with this peak level (dBFS), 16-bit.
fn sine(dbfs: f64, seconds: f64) -> Vec<i32> {
    let amp = 10f64.powf(dbfs / 20.0) * 32767.0;
    let frames = (seconds * f64::from(audio::RATE)) as usize;
    let mut out = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let s = (amp * (i as f64 * 1000.0 * std::f64::consts::TAU / f64::from(audio::RATE)).sin()).round() as i32;
        out.push(s);
        out.push(s);
    }
    out
}

fn temp(name: &str, bytes: &[u8]) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("cdrack-rg-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    (dir, p)
}

#[test]
fn the_ebu_conformance_tone_measures_minus_23() {
    // EBU Tech 3341 case 1: a stereo 1 kHz sine at -23 dBFS reads -23.0 LUFS.
    let (dir, p) = temp("tone.flac", &audio::flac_from(&sine(-23.0, 20.0), &[], None));
    let m = loudness::measure(&p).unwrap();
    assert!((m.loudness + 23.0).abs() < 0.1, "{}", m.loudness);
    assert!((loudness::gain(m.loudness).unwrap() - 5.0).abs() < 0.1);
    let peak_db = 20.0 * m.peak.log10();
    assert!((peak_db + 23.0).abs() < 0.2, "true peak {peak_db} dBFS");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn mp3_measures_and_an_album_lies_between_its_tracks() {
    let (dir, loud) = temp("loud.mp3", &audio::mp3_from(&sine(-14.0, 10.0)));
    let quiet = dir.join("quiet.flac");
    std::fs::write(&quiet, audio::flac_from(&sine(-20.0, 10.0), &[], None)).unwrap();
    let (a, b) = (loudness::measure(&loud).unwrap(), loudness::measure(&quiet).unwrap());
    let (ga, gb) = (loudness::gain(a.loudness).unwrap(), loudness::gain(b.loudness).unwrap());
    assert!((gb - ga - 6.0).abs() < 0.3, "6 dB apart: {ga} {gb}");
    let (album, peak) = loudness::album(&[&a, &b]).unwrap();
    let g = loudness::gain(album).unwrap();
    assert!(g > ga && g < gb, "{ga} < {g} < {gb}");
    assert_eq!(peak, a.peak.max(b.peak));
    // A track far quieter than the rest falls under the relative gate (EBU
    // R128): the album reads as the loud one, as it should.
    let whisper = dir.join("whisper.flac");
    std::fs::write(&whisper, audio::flac_from(&sine(-40.0, 10.0), &[], None)).unwrap();
    let w = loudness::measure(&whisper).unwrap();
    assert!((loudness::album(&[&a, &w]).unwrap().0 - a.loudness).abs() < 0.05);
    assert!(loudness::measure(&dir.join("missing.flac")).is_err());
    std::fs::write(dir.join("junk.flac"), b"not audio").unwrap();
    assert!(loudness::measure(&dir.join("junk.flac")).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ffmpeg_measures_what_symphonia_cannot() {
    let Ok(ffmpeg) = std::env::var("CDRACK_FFMPEG") else {
        eprintln!("SKIP: CDRACK_FFMPEG unset");
        return;
    };
    let (dir, p) = temp("tone.flac", &audio::flac_from(&sine(-23.0, 20.0), &[], None));
    let m = loudness::measure_ffmpeg(&ffmpeg, &p, audio::RATE, 2).unwrap();
    assert!((m.loudness + 23.0).abs() < 0.1, "{}", m.loudness);
    std::fs::write(dir.join("junk.flac"), b"not audio").unwrap();
    assert!(loudness::measure_ffmpeg(&ffmpeg, &dir.join("junk.flac"), 44_100, 2).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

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

async fn setup(db: &common::Db) -> Fixture {
    let base = std::env::temp_dir().join(format!("cdrack-rgjob-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    let cache = base.join("cache");
    std::fs::create_dir_all(music.join("A/Rec")).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    let tags =
        |t: &'static str, n: &'static str| vec![("TITLE", t), ("ARTIST", "A"), ("ALBUM", "Rec"), ("TRACKNUMBER", n)];
    std::fs::write(music.join("A/Rec/01.flac"), audio::flac_from(&sine(-12.0, 4.0), &tags("Loud", "1"), None)).unwrap();
    // The quiet one carries its own ReplayGain tag.
    let mut quiet = tags("Quiet", "2");
    quiet.push(("REPLAYGAIN_TRACK_GAIN", "-3.00 dB"));
    quiet.push(("REPLAYGAIN_TRACK_PEAK", "0.5"));
    std::fs::write(music.join("A/Rec/02.flac"), audio::flac_from(&sine(-28.0, 4.0), &quiet, None)).unwrap();
    let settings = Settings { cache_dir: cache, workers: 2 };
    let library =
        libraries::create(&db.pool, &db.state().scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    let (o, owner_pass) = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap();
    let (r, reader_pass) = accounts::create(&db.pool, "sam", "Sam", true).await.unwrap();
    libraries::set_owner(&db.pool, library, Some(o.id)).await.unwrap();
    libraries::grant(&db.pool, library, r.id).await.unwrap();
    Fixture { base, music, settings, library, owner_pass, reader_pass }
}

async fn queue_gains(b: &mut Browser, album: i64) -> Vec<(Option<f64>, Option<f64>)> {
    let r = b.get(&format!("/api/queue/album/{album}")).await;
    let items: Vec<serde_json::Value> = serde_json::from_str(&r.body).unwrap();
    items.iter().map(|i| (i["rg_track_gain"].as_f64(), i["rg_album_gain"].as_f64())).collect()
}

#[tokio::test]
async fn scans_queue_albums_and_the_player_gets_the_gains() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    assert!(matches!(scan::scan_library(&db.pool, f.library, &f.settings).await.unwrap(), Outcome::Done(_)));
    let queued: i64 =
        sqlx::query_scalar("SELECT count(*) FROM jobs WHERE state = 'queued'").fetch_one(&db.pool).await.unwrap();
    assert_eq!(queued, 1, "the scan queued the album");
    assert_eq!(jobs::drain(&db.pool, None).await.unwrap(), 1);
    let p = jobs::progress(&db.pool, f.library).await.unwrap();
    assert_eq!((p.tracks, p.measured, p.queued), (2, 2, 0));
    // Measured: nothing more to queue; a rescan of unchanged files neither.
    assert_eq!(jobs::enqueue_replay_gain(&db.pool, f.library).await.unwrap(), 0);
    scan::scan_library(&db.pool, f.library, &f.settings).await.unwrap();
    assert_eq!(jobs::drain(&db.pool, None).await.unwrap(), 0);

    let album: i64 = sqlx::query_scalar("SELECT id FROM albums").fetch_one(&db.pool).await.unwrap();
    let mut b = Browser::new(router(AppState { jobs_on: true, ..db.state() }));
    b.sign_in("kim", &f.owner_pass).await;
    let gains = queue_gains(&mut b, album).await;
    // Loud: computed (-18 - (-12) = -6). Quiet: its own tag wins (-3).
    assert!((gains[0].0.unwrap() + 6.0).abs() < 0.2, "{gains:?}");
    assert!((gains[1].0.unwrap() + 3.0).abs() < 0.01, "{gains:?}");
    // The album is computed (no file has an album gain); the quiet track is
    // 16 dB down, under EBU R128's relative gate, so the album reads as the
    // loud one. Both tracks get it.
    assert!((gains[0].1.unwrap() + 6.0).abs() < 0.2 && gains[1].1 == gains[0].1, "{gains:?}");

    // The owner prefers computed values: the quiet one gets its measurement.
    let page = b.get(&format!("/libraries/{}/replaygain", f.library)).await.body;
    assert!(page.contains("2 of 2 tracks measured"), "{page}");
    let r = b.post(&format!("/libraries/{}/replaygain/source", f.library), &[("source", "computed")]).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), Some(format!("/libraries/{}/replaygain?done=rg-source", f.library)));
    let gains = queue_gains(&mut b, album).await;
    assert!((gains[1].0.unwrap() - 10.0).abs() < 0.2, "-18 - (-28): {gains:?}");

    // Everything again, on demand.
    let r = b.post(&format!("/libraries/{}/replaygain/measure", f.library), &[("all", "yes")]).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(jobs::progress(&db.pool, f.library).await.unwrap().measured, 0);
    assert_eq!(jobs::drain(&db.pool, None).await.unwrap(), 1);

    // New audio on the album: queued again.
    std::fs::write(
        f.music.join("A/Rec/03.flac"),
        audio::flac_from(
            &sine(-20.0, 2.0),
            &[("TITLE", "Three"), ("ARTIST", "A"), ("ALBUM", "Rec"), ("TRACKNUMBER", "3")],
            None,
        ),
    )
    .unwrap();
    scan::scan_library(&db.pool, f.library, &f.settings).await.unwrap();
    assert_eq!(jobs::drain(&db.pool, None).await.unwrap(), 1);
    assert_eq!(jobs::progress(&db.pool, f.library).await.unwrap().measured, 3);

    // A reader changes nothing.
    let mut sam = Browser::new(db.app());
    sam.sign_in("sam", &f.reader_pass).await;
    let r = sam.post(&format!("/libraries/{}/replaygain/source", f.library), &[("source", "files")]).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = sam.post(&format!("/libraries/{}/replaygain/measure", f.library), &[]).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    db.drop().await;
}

#[tokio::test]
async fn a_track_that_cannot_be_measured_is_not_retried_and_jobs_resume() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    scan::scan_library(&db.pool, f.library, &f.settings).await.unwrap();
    // The file vanishes between the scan and the measuring.
    std::fs::remove_file(f.music.join("A/Rec/02.flac")).unwrap();
    assert_eq!(jobs::drain(&db.pool, None).await.unwrap(), 1);
    let p = jobs::progress(&db.pool, f.library).await.unwrap();
    assert_eq!((p.measured, p.failed), (1, 1));
    assert_eq!(jobs::enqueue_replay_gain(&db.pool, f.library).await.unwrap(), 0, "not queued again");

    // A job a shutdown cut short goes back in the queue.
    jobs::remeasure(&db.pool, f.library).await.unwrap();
    sqlx::query("UPDATE jobs SET state = 'running' WHERE state = 'queued'").execute(&db.pool).await.unwrap();
    assert_eq!(jobs::requeue_interrupted(&db.pool).await.unwrap(), 1);
    assert_eq!(jobs::drain(&db.pool, None).await.unwrap(), 1);
    db.drop().await;
}
