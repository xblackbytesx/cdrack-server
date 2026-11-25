//! `cdrack-client` against the real server on a real socket (phase 4 step
//! 3): pairing, sync into SQLite, browsing and search from the store, the
//! listen queue (offline, out of order), downloads (resumed, corrupted,
//! capped, a grant removed midway), a revoked token.

#[path = "../../server/tests/common/mod.rs"]
mod common;

use std::net::SocketAddr;
use std::path::PathBuf;

use cdrack_client::browse::AlbumSort;
use cdrack_client::downloads::{Step, Target};
use cdrack_client::{Client, ClientError, Config, pairing};
use cdrack_core::api::PairingState;
use cdrack_server::scan::{self, Outcome, Settings};
use cdrack_server::{accounts, devices, libraries, playlists};
use sha2::{Digest, Sha256};

struct Fx {
    db: common::Db,
    server: String,
    base: PathBuf,
    library: i64,
    kim: i64,
    sam: i64,
}

/// Seconds of audio per track: long enough to count as a listen (30 s).
const SECONDS: usize = 40;

async fn setup() -> Option<Fx> {
    let db = common::Db::new().await?;
    let base = std::env::temp_dir().join(format!("cdrack-client-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    for (dir, album, tracks) in [("A", "Ocean", &["Wave", "Tide"][..]), ("B", "Café Bleu", &["Ölmorgon"][..])] {
        std::fs::create_dir_all(music.join(dir)).unwrap();
        for (i, t) in tracks.iter().enumerate() {
            let n = (i + 1).to_string();
            let bytes = common::audio::flac(
                (dir.len() * 10 + i) as u32,
                44_100 * SECONDS,
                &[("TITLE", t), ("ARTIST", "Mira"), ("ALBUM", album), ("TRACKNUMBER", &n)],
                None,
            );
            std::fs::write(music.join(dir).join(format!("0{n}.flac")), bytes).unwrap();
        }
    }
    std::fs::create_dir_all(base.join("cache")).unwrap();
    let st = db.state();
    let library = libraries::create(&db.pool, &st.scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    let kim = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap().0.id;
    let sam = accounts::create(&db.pool, "sam", "Sam", false).await.unwrap().0.id;
    libraries::set_owner(&db.pool, library, Some(kim)).await.unwrap();
    libraries::grant(&db.pool, library, sam).await.unwrap();
    let settings = Settings { cache_dir: base.join("cache"), workers: 2 };
    assert!(matches!(scan::scan_library(&db.pool, library, &settings).await.unwrap(), Outcome::Done(_)));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = db.app();
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
    });
    Some(Fx { db, server: format!("http://{addr}"), base, library, kim, sam })
}

/// Pair the way the phone does: ask, the person approves, poll.
async fn pair(f: &Fx, user: i64, name: &str) -> String {
    let started = pairing::start(&f.server, name).await.unwrap();
    assert_eq!(pairing::poll(&f.server, &started.poll).await.unwrap().state, PairingState::Waiting);
    devices::answer(&f.db.pool, user, &started.code, true, name).await.unwrap();
    let a = pairing::poll(&f.server, &started.poll).await.unwrap();
    assert_eq!(a.state, PairingState::Approved);
    a.token.unwrap()
}

fn client(f: &Fx, token: &str, name: &str) -> Client {
    Client::open(Config {
        server: f.server.clone(),
        token: token.to_string(),
        database: f.base.join(name).join("store.db"),
        files: f.base.join(name).join("files"),
    })
    .unwrap()
}

async fn track(f: &Fx, title: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM tracks WHERE title = $1").bind(title).fetch_one(&f.db.pool).await.unwrap()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

#[tokio::test]
async fn sync_browse_search_listens() {
    let Some(f) = setup().await else { return };
    let token = pair(&f, f.sam, "Pixel").await;
    let c = client(&f, &token, "sam");
    let me = c.me().await.unwrap();
    assert_eq!((me.account.name.as_str(), me.replay_gain.as_str()), ("sam", "off"));

    // First sync: everything Sam reads, browsable from the store.
    let r = c.sync().await.unwrap();
    assert_eq!((r.albums, r.tracks), (2, 3), "{r:?}");
    assert_eq!(c.counts().unwrap(), cdrack_client::browse::Counts { albums: 2, tracks: 3 });
    let albums = c.albums(AlbumSort::Title, 0, 50).unwrap();
    let titles: Vec<_> = albums.iter().map(|a| a.title.clone().unwrap()).collect();
    assert_eq!(titles, ["Café Bleu", "Ocean"]);
    let ocean = albums.iter().find(|a| a.title.as_deref() == Some("Ocean")).unwrap().id;
    // Now playing's links (app A28): the song's album and its artists, from the store.
    let wave = track(&f, "Wave").await;
    let credits = c.credits(wave).unwrap().expect("in the store");
    assert_eq!(credits.album_id, Some(ocean));
    assert_eq!(credits.artists.iter().map(|a| a.1.as_str()).collect::<Vec<_>>(), ["Mira"]);
    assert_eq!(c.credits(999_999).unwrap(), None);
    let tracks = c.album_tracks(ocean).unwrap();
    assert_eq!(tracks.iter().map(|t| t.title.clone().unwrap()).collect::<Vec<_>>(), ["Wave", "Tide"]);
    assert_eq!(c.artists(0, 10).unwrap()[0].name, "Mira");
    let detail = c.track(tracks[0].id).unwrap().unwrap();
    assert_eq!(detail.samples, Some((44_100 * SECONDS) as i64));

    // A second sync with nothing new changes nothing.
    let r = c.sync().await.unwrap();
    assert_eq!((r.albums, r.tracks, r.removed), (0, 0, 0));

    // Offline search: accents and case ignored, every word must match.
    let hits = c.search_local("cafe", 10).unwrap();
    assert_eq!(hits.albums.len(), 1);
    assert_eq!(c.search_local("olmorgon", 10).unwrap().tracks, vec![track(&f, "Ölmorgon").await]);
    assert!(c.search_local("mira wave", 10).unwrap().tracks.contains(&tracks[0].id));
    assert!(c.search_local("mira zzz", 10).unwrap().tracks.is_empty());
    assert!(c.search_local("100%", 10).unwrap().tracks.is_empty(), "% is literal");
    assert_eq!(c.search_online("wave").await.unwrap().tracks, vec![tracks[0].id]);

    // Likes and a playlist shared by Kim arrive with the next sync.
    c.set_liked(Some(tracks[1].id), None, true).await.unwrap();
    assert!(c.liked_tracks().unwrap().iter().any(|t| t.id == tracks[1].id), "at once in the store");
    let pl = playlists::create(&f.db.pool, f.kim, "Road").await.unwrap();
    let libs = vec![f.library];
    playlists::add(&f.db.pool, f.kim, &libs, pl, &[tracks[1].id, tracks[0].id]).await.unwrap();
    playlists::share(&f.db.pool, f.kim, pl, "everyone", false).await.unwrap();
    let r = c.sync().await.unwrap();
    assert_eq!(r.playlists_fetched, 1);
    assert_eq!(c.playlists().unwrap()[0].name, "Road");
    let order: Vec<i64> = c.playlist_tracks(pl).unwrap().iter().map(|t| t.id).collect();
    assert_eq!(order, [tracks[1].id, tracks[0].id]);
    playlists::share(&f.db.pool, f.kim, pl, "private", false).await.unwrap();
    c.sync().await.unwrap();
    assert!(c.playlists().unwrap().is_empty(), "unshared: gone from the phone");

    // Sam's own playlist, edited from the phone; the store follows each change.
    let mine = c.create_playlist("Walks").await.unwrap();
    let p = c.playlist(mine).unwrap().unwrap();
    assert!(p.mine && p.editable && p.entries == 0, "{p:?}");
    let (wave, tide) = (tracks[0].id, tracks[1].id);
    assert_eq!(c.add_to_playlist(mine, &[wave, tide, wave]).await.unwrap(), 3);
    let rows = c.playlist_rows(mine).unwrap();
    assert_eq!(rows.iter().map(|r| r.track.id).collect::<Vec<_>>(), [wave, tide, wave]);
    c.move_entry(mine, rows[2].entry, rows[0].entry).await.unwrap();
    c.remove_entry(mine, rows[1].entry).await.unwrap();
    let rows = c.playlist_rows(mine).unwrap();
    assert_eq!(rows.iter().map(|r| r.track.id).collect::<Vec<_>>(), [wave, wave], "the moved copy first");
    assert_ne!(rows[0].entry, rows[1].entry);
    c.rename_playlist(mine, "Long walks", Some("Sundays")).await.unwrap();
    let p = c.playlist(mine).unwrap().unwrap();
    assert_eq!((p.name.as_str(), p.description.as_deref(), p.entries), ("Long walks", Some("Sundays"), 2));
    assert!(matches!(c.rename_playlist(mine, "", None).await, Err(ClientError::Server { status: 422, .. })));
    c.delete_playlist(mine).await.unwrap();
    assert!(c.playlist(mine).unwrap().is_none() && c.playlist_rows(mine).unwrap().is_empty());

    // Lookups by id keep the order asked for and leave out the unknown.
    let cafe = albums[0].id;
    let by_id: Vec<i64> = c.albums_by_id(&[ocean, -1, cafe]).unwrap().iter().map(|a| a.id).collect();
    assert_eq!(by_id, [ocean, cafe]);
    let mira = c.artists(0, 1).unwrap()[0].clone();
    assert_eq!(c.artists_by_id(&[mira.id, -1]).unwrap(), std::slice::from_ref(&mira));
    assert!(c.artist_appearances(mira.id).unwrap().is_empty(), "all on her own albums");

    // Listens: too short to count is not queued; counted ones queue.
    assert!(!c.record_listen(tracks[0].id, now_ms() - 60_000, 5_000).unwrap());
    // Recorded while the server cannot be reached (another client on the
    // same store, pointed nowhere), out of order.
    let offline = Client::open(Config {
        server: "http://127.0.0.1:1".into(),
        token: token.clone(),
        database: f.base.join("sam").join("store.db"),
        files: f.base.join("sam").join("files"),
    })
    .unwrap();
    let t0 = now_ms() - 3_600_000;
    for started in [t0 + 600_000, t0, t0 + 300_000] {
        assert!(offline.record_listen(tracks[0].id, started, 30_000).unwrap());
    }
    assert!(matches!(offline.send_listens().await, Err(ClientError::Offline(_))));
    assert_eq!(c.queued_listens().unwrap(), 3, "kept while offline");
    let sent = c.send_listens().await.unwrap();
    assert_eq!((sent.accepted, sent.refused, sent.left), (3, 0, 0), "{sent:?}");
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM listens WHERE source = 'android'")
        .fetch_one(&f.db.pool)
        .await
        .unwrap();
    assert_eq!(stored, 3);
    // Jump back in: the album just heard, kept for offline.
    assert!(c.recent_albums().unwrap().is_empty());
    c.refresh_recent().await.unwrap();
    assert_eq!(c.recent_albums().unwrap().iter().map(|a| a.id).collect::<Vec<_>>(), [ocean]);
    assert!(offline.refresh_recent().await.is_err());
    assert_eq!(offline.recent_albums().unwrap().len(), 1, "the last list stays");
    c.now_playing(tracks[0].id).await.unwrap();
    let lyrics = c.lyrics(tracks[0].id).await.unwrap();
    assert!(lyrics.lines.is_empty() && lyrics.source.is_none());
    let info = c.file_info(tracks[0].id, "original").await.unwrap();
    assert!(info.bytes > 0 && info.opus_padding.is_none());

    // A revoked pairing: every call says so.
    let device: i64 = sqlx::query_scalar("SELECT id FROM devices WHERE user_id = $1")
        .bind(f.sam)
        .fetch_one(&f.db.pool)
        .await
        .unwrap();
    devices::revoke(&f.db.pool, f.sam, device).await.unwrap();
    assert!(matches!(c.sync().await, Err(ClientError::Unauthorized)));
    assert!(matches!(c.download_next().await, Ok(Step::Idle)), "nothing kept: no call made");
    assert!(c.record_listen(tracks[0].id, now_ms(), 30_000).unwrap(), "queued for later");
    assert!(matches!(c.send_listens().await, Err(ClientError::Unauthorized)));
    assert_eq!(c.queued_listens().unwrap(), 1, "not lost");

    std::fs::remove_dir_all(&f.base).ok();
    f.db.drop().await;
}

fn sha(p: &str) -> String {
    Sha256::digest(std::fs::read(p).unwrap()).iter().map(|b| format!("{b:02x}")).collect()
}

#[tokio::test]
async fn downloads() {
    let Some(f) = setup().await else { return };
    let token = pair(&f, f.sam, "Pixel").await;
    let c = client(&f, &token, "sam");
    c.sync().await.unwrap();
    let ocean = c
        .albums(AlbumSort::Title, 0, 10)
        .unwrap()
        .into_iter()
        .find(|a| a.title.as_deref() == Some("Ocean"))
        .unwrap()
        .id;
    let (wave, tide) = (track(&f, "Wave").await, track(&f, "Tide").await);
    let original = std::fs::read(f.base.join("music/A/01.flac")).unwrap();

    // Keep an album: the plan, then one file per call.
    c.keep(Target::Album(ocean), "original").unwrap();
    assert_eq!(c.kept(Target::Album(ocean)).unwrap().as_deref(), Some("original"));
    let plan = c.plan().unwrap();
    assert_eq!((plan.wanted, plan.done), (2, 0));
    assert!(plan.missing_bytes > original.len() as u64);

    // Offline mode before anything is on the phone: nothing shows.
    c.set_downloaded_only(true);
    assert!(c.albums(AlbumSort::Title, 0, 10).unwrap().is_empty());
    assert!(c.artists(0, 10).unwrap().is_empty());
    assert!(c.album_tracks(ocean).unwrap().is_empty());
    c.set_downloaded_only(false);

    assert_eq!(c.download_next().await.unwrap(), Step::Done { track: wave, bytes: original.len() as u64 });
    // Per target: one of two on the phone.
    let t = c.targets().unwrap();
    assert_eq!(t.len(), 1);
    assert_eq!(
        (t[0].target, t[0].name.as_deref(), t[0].wanted, t[0].done, t[0].done_bytes),
        (Target::Album(ocean), Some("Ocean"), 2, 1, original.len() as u64)
    );
    // Offline mode now: the album and its one downloaded song, its artist;
    // the other album is gone from the lists.
    c.set_downloaded_only(true);
    let shown: Vec<i64> = c.albums(AlbumSort::Title, 0, 10).unwrap().iter().map(|a| a.id).collect();
    assert_eq!(shown, [ocean]);
    assert_eq!(c.album_tracks(ocean).unwrap().iter().map(|t| t.id).collect::<Vec<_>>(), [wave]);
    assert_eq!(c.tracks(&[tide, wave]).unwrap().iter().map(|t| t.id).collect::<Vec<_>>(), [wave]);
    assert_eq!(c.artists(0, 10).unwrap().len(), 1);
    assert_eq!(c.counts().unwrap().albums, 2, "counts stay the library's");
    c.set_downloaded_only(false);
    let local = c.local_file(wave).unwrap().unwrap();
    assert_eq!(std::fs::read(&local.path).unwrap(), original);
    assert!(local.path.ends_with(".flac") && local.content_type == "audio/flac");
    assert!(matches!(c.download_next().await.unwrap(), Step::Done { track, .. } if track == tide));
    assert_eq!(c.download_next().await.unwrap(), Step::Idle);
    assert_eq!(c.storage().unwrap().files, 2);
    assert_eq!(c.album_tracks(ocean).unwrap().iter().filter(|t| t.downloaded).count(), 2);

    // Interrupted: half a file left behind is resumed with a range, and
    // the whole checks out.
    let tide_path = c.local_file(tide).unwrap().unwrap().path;
    let tide_bytes = std::fs::read(&tide_path).unwrap();
    let part = f.base.join(format!("sam/files/{tide}-original.part"));
    std::fs::write(&part, &tide_bytes[..tide_bytes.len() / 2]).unwrap();
    std::fs::remove_file(&tide_path).unwrap();
    let digest = sha_bytes(&tide_bytes);
    set_partial(&f, tide, &part, &digest);
    assert!(matches!(c.download_next().await.unwrap(), Step::Done { track, .. } if track == tide));
    assert_eq!(sha(&c.local_file(tide).unwrap().unwrap().path), digest);
    assert!(!part.exists());

    // A part with wrong bytes: the check fails once, the part goes, the
    // next call fetches it whole.
    std::fs::write(&part, vec![0u8; tide_bytes.len() / 2]).unwrap();
    std::fs::remove_file(c.local_file(tide).unwrap().unwrap().path).unwrap();
    set_partial(&f, tide, &part, &digest);
    assert!(matches!(c.download_next().await.unwrap(), Step::Failed { track, .. } if track == tide));
    assert!(!part.exists(), "a part that failed the check is not kept");
    assert!(matches!(c.download_next().await.unwrap(), Step::Done { track, .. } if track == tide));
    assert_eq!(sha(&c.local_file(tide).unwrap().unwrap().path), digest);

    // Forgetting the album deletes its files.
    assert_eq!(c.forget(Target::Album(ocean)).unwrap(), 2);
    assert_eq!(c.storage().unwrap().files, 0);
    assert!(c.targets().unwrap().is_empty());

    // A cap stops new downloads (it never deletes).
    c.keep(Target::Liked, "original").unwrap();
    c.set_liked(Some(wave), None, true).await.unwrap();
    c.set_cap(1000).unwrap();
    assert_eq!(c.download_next().await.unwrap(), Step::CapReached { track: wave });
    c.set_cap(0).unwrap();
    assert!(matches!(c.download_next().await.unwrap(), Step::Done { .. }));

    // Opus: the padding the player needs comes with the file.
    if std::env::var("CDRACK_FFMPEG").is_ok() {
        c.keep(Target::Album(ocean), "opus").unwrap();
        loop {
            match c.download_next().await.unwrap() {
                Step::Idle => break,
                Step::Done { .. } => {}
                s => panic!("{s:?}"),
            }
        }
        let tide_file = c.local_file(tide).unwrap().unwrap();
        assert_eq!(tide_file.quality, "opus");
        assert_eq!(tide_file.opus_samples, Some((48_000 * SECONDS) as u64));
        assert!(tide_file.opus_padding.is_some_and(|p| p < 960));
        // Wave is liked (original) and in the album (opus): the best wins.
        assert_eq!(c.local_file(wave).unwrap().unwrap().quality, "original");
    }

    // A file that keeps failing gives up and is listed; retry lets it try again.
    assert!(c.failures().unwrap().is_empty());
    {
        let db = rusqlite_open(&f);
        db.execute(
            "INSERT INTO downloads (track, quality, state, path, attempts, error) VALUES (?1, 'mp3', 'failed', '', 3, 'boom')",
            [tide],
        )
        .unwrap();
    }
    c.keep(Target::Album(ocean), "mp3").unwrap();
    let failed = c.failures().unwrap();
    assert_eq!((failed.len(), failed[0].track, failed[0].error.as_str()), (1, tide, "boom"));
    let album = c.targets().unwrap().into_iter().find(|t| t.target == Target::Album(ocean)).unwrap();
    assert_eq!(album.failed, 1, "{album:?}");
    c.retry_failed().unwrap();
    assert!(c.failures().unwrap().is_empty());

    // Remove all: every target and file.
    let before = c.storage().unwrap().files;
    assert!(before > 0);
    assert_eq!(c.forget_all().unwrap(), before);
    assert!(c.targets().unwrap().is_empty() && c.storage().unwrap().files == 0);
    c.keep(Target::Liked, "original").unwrap();
    assert!(matches!(c.download_next().await.unwrap(), Step::Done { track, .. } if track == wave));

    // The grant goes while a download waits: the fetch fails, and the next
    // sync drops the library, its tracks and every file.
    c.keep(Target::Album(ocean), "mp3").unwrap();
    libraries::revoke(&f.db.pool, f.library, f.sam).await.unwrap();
    assert!(matches!(c.download_next().await.unwrap(), Step::Failed { .. }));
    let r = c.sync().await.unwrap();
    assert_eq!(r.libraries_dropped, 1, "{r:?}");
    assert!(r.files_deleted >= 1, "{r:?}");
    assert!(c.albums(AlbumSort::Added, 0, 10).unwrap().is_empty());
    assert_eq!(c.storage().unwrap().files, 0);
    assert_eq!(std::fs::read_dir(f.base.join("sam/files")).unwrap().count(), 0, "no file left behind");

    std::fs::remove_dir_all(&f.base).ok();
    f.db.drop().await;
}

fn sha_bytes(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|b| format!("{b:02x}")).collect()
}

/// The store says a part of this file is on its way (as an interrupted
/// fetch leaves it).
fn set_partial(f: &Fx, track: i64, part: &std::path::Path, sha256: &str) {
    let db = rusqlite_open(f);
    db.execute(
        "UPDATE downloads SET state = 'partial', path = ?3, sha256 = ?4 WHERE track = ?1 AND quality = ?2",
        rusqlite::params![track, "original", part.to_string_lossy(), sha256],
    )
    .unwrap();
}

fn rusqlite_open(f: &Fx) -> rusqlite::Connection {
    rusqlite::Connection::open(f.base.join("sam/store.db")).unwrap()
}

/// Wrapped on the phone (phase 5 step 4): the open years, a year's cards,
/// the notes for a thin or unopened year, the image, and "Save as
/// playlist" arriving in the store.
#[tokio::test]
async fn wrapped() {
    use cdrack_client::wrapped::WrappedAnswer;
    let Some(f) = setup().await else { return };
    let token = pair(&f, f.sam, "Pixel").await;
    let c = client(&f, &token, "sam");
    c.sync().await.unwrap();
    // 2025: 60 listens of 4 minutes over the three songs (4 hours).
    sqlx::query(
        "INSERT INTO listens (user_id, track_id, album_id, client_id, started_at, played_ms, source, title, artist, album, \
           album_artist, duration_ms) \
         SELECT $1, t.id, t.album_id, gen_random_uuid(), timestamptz '2025-02-01 08:00+00' + i * interval '1 day', 240000, \
           'android', t.title, t.artist, t.album, t.album_artist, 240000 \
         FROM generate_series(0, 59) i JOIN tracks t ON t.title = (ARRAY['Wave', 'Wave', 'Tide', 'Ölmorgon'])[1 + i % 4]",
    )
    .bind(f.sam)
    .execute(&f.db.pool)
    .await
    .unwrap();

    let years = c.wrapped_years().await.unwrap();
    assert_eq!(years.years, [2025]);
    let w = match c.wrapped(2025).await.unwrap() {
        WrappedAnswer::Ready(w) => w,
        other => panic!("{other:?}"),
    };
    assert_eq!((w.totals.listens, w.totals.ms, w.owner.as_str()), (60, 240 * 60_000, "Sam"));
    assert_eq!(w.top_songs[0].title, "Wave");
    assert_eq!(w.sources[0].source, "android");
    // A year with nothing: the note, not an error.
    match c.wrapped(2024).await.unwrap() {
        WrappedAnswer::Note { kind, message } => {
            assert_eq!(kind, "not_enough");
            assert!(message.contains("A Wrapped needs at least 50 listens"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    // A future year: not found, an error.
    assert!(matches!(c.wrapped(2999).await, Err(ClientError::Server { status: 404, .. })));

    // The image, written where the app asks.
    let png = f.base.join("sam/cache/wrapped-2025.png");
    c.wrapped_image(2025, &png).await.unwrap();
    assert_eq!(&std::fs::read(&png).unwrap()[..4], b"\x89PNG");

    // Save as playlist: in the store at once, the same one again.
    let id = c.save_wrapped_playlist(2025).await.unwrap();
    assert_eq!(c.save_wrapped_playlist(2025).await.unwrap(), id);
    let p = c.playlist(id).unwrap().expect("in the store");
    assert_eq!(p.name, "Top songs 2025");
    assert_eq!(c.playlist_tracks(id).unwrap().len(), 3);
    f.db.drop().await;
}
