//! Wrapped's numbers (phase 5 step 1, decisions 74 to 80) against the real
//! database: every card's figures on a made-up 2025 in Europe/Amsterdam,
//! the year's edge in that time zone, the minimum, who may see whose,
//! a purged track, a late phone batch, and which years are open.

mod common;

use axum::http::StatusCode;
use cdrack_core::api;
use cdrack_server::scan::{self, Outcome as Scan, Settings};
use cdrack_server::wrapped::{self, Outcome};
use cdrack_server::{accounts, friends, libraries, stats};
use common::audio;
use common::web::Browser;

const TZ: &str = "Europe/Amsterdam";

/// A file to make: path, title, artist, album, number, genres, with a cover.
type Song = (&'static str, &'static str, &'static str, &'static str, &'static str, &'static [&'static str], bool);

/// A listen of `track` at local time `local` (Amsterdam), `ms` heard.
async fn listen(db: &common::Db, user: i64, track: i64, local: &str, ms: i32, source: &str) {
    sqlx::query(
        "INSERT INTO listens (user_id, track_id, album_id, client_id, started_at, played_ms, source, title, artist, album, \
           album_artist, duration_ms) \
         SELECT $1, t.id, t.album_id, gen_random_uuid(), ($3::timestamp AT TIME ZONE $4), $5, $6, t.title, t.artist, \
           t.album, t.album_artist, 300000 \
         FROM tracks t WHERE t.id = $2",
    )
    .bind(user)
    .bind(track)
    .bind(local)
    .bind(TZ)
    .bind(ms)
    .bind(source)
    .execute(&db.pool)
    .await
    .unwrap();
}

async fn ready(db: &common::Db, viewer: i64, libs: &[i64], owner: i64, year: i32) -> api::Wrapped {
    match wrapped::wrapped(&db.pool, viewer, libs, owner, year, TZ).await.unwrap() {
        Outcome::Ready(w) => *w,
        other => panic!("not ready: {other:?}"),
    }
}

#[tokio::test]
async fn a_year_told_in_cards() {
    let Some(db) = common::Db::new().await else { return };
    let base = std::env::temp_dir().join(format!("cdrack-wrapped-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    std::fs::create_dir_all(base.join("cache")).unwrap();
    let cover = audio::jpeg([200, 40, 40]);
    let files: [Song; 5] = [
        ("Trio/1.flac", "Opening", "Trio", "Three Songs", "1", &["Rock"], false),
        ("Trio/2.flac", "Middle", "Trio", "Three Songs", "2", &["Rock"], false),
        ("Trio/3.flac", "Closing", "Trio", "Three Songs", "3", &["rock"], false),
        ("Solo/1.flac", "Alone", "Soloist", "One Song", "1", &["Jazz", "Folk"], false),
        ("New/1.flac", "Fresh", "Newcomer", "Debut", "1", &["Pop"], true),
    ];
    for (i, (path, title, artist, album, n, genres, pic)) in files.iter().enumerate() {
        let p = music.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let mut tags = vec![("TITLE", *title), ("ARTIST", *artist), ("ALBUM", *album), ("TRACKNUMBER", *n)];
        tags.extend(genres.iter().map(|g| ("GENRE", *g)));
        std::fs::write(p, audio::flac(i as u32 + 1, 4_410, &tags, pic.then_some(cover.as_slice()))).unwrap();
    }
    let library =
        libraries::create(&db.pool, &db.state().scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    let settings = Settings { cache_dir: base.join("cache"), workers: 2 };
    assert!(matches!(scan::scan_library(&db.pool, library, &settings).await.unwrap(), Scan::Done(_)));
    let id = |title: &'static str| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT id FROM tracks WHERE title = $1")
                .bind(title)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let (opening, middle, closing, alone, fresh) =
        (id("Opening").await, id("Middle").await, id("Closing").await, id("Alone").await, id("Fresh").await);

    let mut ids = Vec::new();
    let mut browsers = Vec::new();
    for name in ["kim", "sam", "eve"] {
        let (u, pass) = accounts::create(&db.pool, name, &name.to_uppercase(), false).await.unwrap();
        if name != "eve" {
            libraries::grant(&db.pool, library, u.id).await.unwrap();
        }
        ids.push(u.id);
        // The server in Amsterdam too (CDRACK_TIMEZONE), as the queries above.
        let mut b = Browser::new(cdrack_server::router(cdrack_server::AppState { timezone: TZ.into(), ..db.state() }));
        b.sign_in(name, &pass).await;
        browsers.push(b);
    }
    let (mut kim_web, mut eve_web) = (browsers.remove(0), browsers.remove(1));
    let (kim, sam, eve) = (ids[0], ids[1], ids[2]);
    let libs = vec![library];
    // The time zone first, so the triggers file listens in Amsterdam days.
    stats::use_timezone(&db.pool, TZ).await.unwrap();

    // 2024: Trio once (so Trio is not new in 2025).
    listen(&db, kim, opening, "2024-05-01 08:00", 300_000, "web").await;
    // 2025: the trio front to back on 1, 2 and 3 March, 08:00 (a streak).
    for day in 1..=3 {
        for (i, t) in [opening, middle, closing].into_iter().enumerate() {
            listen(&db, kim, t, &format!("2025-03-0{day} 08:{:02}", i * 5), 300_000, "web").await;
        }
    }
    // Alone on repeat: six times on 10 June (the biggest day, 24 min).
    for i in 0..6 {
        listen(&db, kim, alone, &format!("2025-06-10 07:{:02}", i * 5), 240_000, "web").await;
    }
    // Fresh on the phone: 40 days, every third from 1 August (the last on
    // 26 November), 5 min each.
    for i in 0..40 {
        let day: String = sqlx::query_scalar("SELECT to_char(date '2025-08-01' + $1 * 3, 'YYYY-MM-DD')")
            .bind(i)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        listen(&db, kim, fresh, &format!("{day} 07:30"), 300_000, "android").await;
    }
    // The year's edge in Amsterdam: 23:30 on 31 December is 2025 (22:30
    // UTC); 00:30 on 1 January is 2026, though still 2025 in UTC.
    listen(&db, kim, alone, "2025-12-31 23:30", 60_000, "web").await;
    listen(&db, kim, alone, "2026-01-01 00:30", 60_000, "web").await;

    let w = ready(&db, kim, &libs, kim, 2025).await;
    assert_eq!((w.year, w.owner.as_str(), w.complete, w.through.as_str()), (2025, "KIM", true, "2025-12-31"));
    // 9 + 6 + 40 + 1 listens; 45 + 24 + 200 + 1 minutes.
    let t = &w.totals;
    assert_eq!((t.listens, t.ms), (56, 270 * 60_000), "{t:?}");
    assert_eq!((t.days, t.artists, t.songs, t.albums), (3 + 1 + 40 + 1, 3, 5, 3), "{t:?}");

    // Artists by time: Newcomer 200 min, Trio 45, Soloist 25.
    let names = |v: &[api::WrappedArtist]| v.iter().map(|a| a.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&w.top_artists), ["Newcomer", "Trio", "Soloist"]);
    assert_eq!(w.top_artists[0].top_song.as_deref(), Some("Fresh"));
    assert_eq!(w.top_artists[1].top_song, None, "only the top artist carries a song");
    // Songs by plays: Fresh 40, Alone 7, then the trio's three at 3.
    let songs: Vec<(&str, i64)> = w.top_songs.iter().map(|s| (s.title.as_str(), s.plays)).collect();
    assert_eq!(songs[..2], [("Fresh", 40), ("Alone", 7)]);
    assert_eq!(songs.len(), 5);
    assert!(w.top_songs.iter().all(|s| s.track_id.is_some()), "kim may play them all");
    // Albums by time, with the cover and its accent where there is one.
    let albums: Vec<&str> = w.top_albums.iter().map(|a| a.title.as_str()).collect();
    assert_eq!(albums, ["Debut", "Three Songs", "One Song"]);
    assert!(w.top_albums[0].cover.is_some() && w.top_albums[1].cover.is_none());
    assert_eq!(w.accents.len(), 1);
    assert!(w.accents[0].starts_with('#') && w.accents[0].len() == 7, "{:?}", w.accents);

    // Genres by time; "rock" and "Rock" are one; Alone splits its 25 min.
    let genres: Vec<(&str, i64)> = w.genres.iter().map(|g| (g.name.as_str(), g.ms / 1000)).collect();
    assert_eq!(genres, [("Pop", 12_000), ("Rock", 2_700), ("Folk", 750), ("Jazz", 750)], "{genres:?}");

    // New this year: Newcomer and Soloist (Trio was heard in 2024).
    assert_eq!(w.new_artists.count, 2);
    assert_eq!(names(&w.new_artists.top), ["Newcomer", "Soloist"]);

    // Mornings, in Amsterdam hours: an early bird.
    assert_eq!(w.hours.len(), 24);
    assert_eq!((w.hours[7], w.hours[8], w.hours[23]), ((24 + 200) * 60_000, 45 * 60_000, 60_000));
    assert_eq!(w.pattern, "early_bird");

    let day = w.biggest_day.as_ref().unwrap();
    assert_eq!((day.date.as_str(), day.plays, day.ms), ("2025-06-10", 6, 24 * 60_000));
    let streak = w.streak.as_ref().unwrap();
    assert_eq!((streak.days, streak.from.as_str(), streak.to.as_str()), (3, "2025-03-01", "2025-03-03"));
    let repeat = w.on_repeat.as_ref().unwrap();
    assert_eq!((repeat.title.as_str(), repeat.date.as_str(), repeat.plays), ("Alone", "2025-06-10", 6));

    // Front to back three times, one album.
    let f = &w.front_to_back;
    assert_eq!((f.times, f.albums, f.top_times), (3, 1, 3));
    let top = f.top.as_ref().unwrap();
    assert_eq!((top.title.as_str(), top.plays, top.ms), ("Three Songs", 9, 45 * 60_000));

    let sources: Vec<(&str, i64)> = w.sources.iter().map(|s| (s.source.as_str(), s.plays)).collect();
    assert_eq!(sources, [("android", 40), ("web", 16)]);
    let last = w.last_year.as_ref().unwrap();
    assert_eq!((last.listens, last.ms, last.new_artists), (1, 300_000, 1));

    // The contract round-trips as JSON (the phone's answer).
    let json = serde_json::to_string(&w).unwrap();
    assert_eq!(serde_json::from_str::<api::Wrapped>(&json).unwrap(), w);

    // Too little: 2024 has one listen.
    match wrapped::wrapped(&db.pool, kim, &libs, kim, 2024, TZ).await.unwrap() {
        Outcome::NotEnough { listens, ms } => assert_eq!((listens, ms), (1, 300_000)),
        other => panic!("{other:?}"),
    }
    // A future year is not found; this year opens on 1 December.
    let (this_year, month): (i32, i32) = sqlx::query_as(
        "SELECT extract(year FROM now() AT TIME ZONE $1)::int, extract(month FROM now() AT TIME ZONE $1)::int",
    )
    .bind(TZ)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(matches!(wrapped::wrapped(&db.pool, kim, &libs, kim, this_year + 1, TZ).await.unwrap(), Outcome::NotFound));
    let now = wrapped::wrapped(&db.pool, kim, &libs, kim, this_year, TZ).await.unwrap();
    if month == 12 {
        assert!(matches!(now, Outcome::NotEnough { .. } | Outcome::Ready(_)), "{now:?}");
    } else {
        assert!(matches!(&now, Outcome::NotYet { opens } if *opens == format!("{this_year}-12-01")), "{now:?}");
    }
    assert_eq!(wrapped::years(&db.pool, kim, kim, TZ).await.unwrap(), [2025]);
    // Home's banner: December announces this year, January last year, and
    // only a year that is open and passes the minimum.
    let banner = wrapped::banner(&db.pool, kim, TZ).await.unwrap();
    match month {
        1 if this_year - 1 == 2025 => assert_eq!(banner, Some(2025)),
        1 | 12 => assert!(banner.is_none() || banner == Some(this_year), "{banner:?}"),
        _ => assert_eq!(banner, None),
    }

    // Who sees it (decision 76): kim's scope is private.
    for viewer in [sam, eve] {
        assert!(matches!(wrapped::wrapped(&db.pool, viewer, &libs, kim, 2025, TZ).await.unwrap(), Outcome::NotFound));
        assert!(wrapped::years(&db.pool, viewer, kim, TZ).await.unwrap().is_empty());
    }
    // Friends: sam (a friend) sees it, eve (not one) still does not.
    stats::set_scope(&db.pool, kim, "friends").await.unwrap();
    friends::request(&db.pool, kim, "sam").await.unwrap();
    friends::request(&db.pool, sam, "kim").await.unwrap();
    assert_eq!(ready(&db, sam, &libs, kim, 2025).await.totals.listens, 56);
    assert!(matches!(wrapped::wrapped(&db.pool, eve, &[], kim, 2025, TZ).await.unwrap(), Outcome::NotFound));
    // Together (decision 78): no friend shares stats yet.
    assert_eq!(ready(&db, kim, &libs, kim, 2025).await.together, None);
    // Sam (a friend) shares with friends and listened: Trio 5 x 5 min,
    // Newcomer 2 x 5 min. Eve shares with everyone and listened, but is
    // no friend: never counted.
    stats::set_scope(&db.pool, sam, "friends").await.unwrap();
    stats::set_scope(&db.pool, eve, "everyone").await.unwrap();
    for i in 0..5 {
        listen(&db, sam, opening, &format!("2025-04-0{} 20:00", i + 1), 300_000, "web").await;
    }
    for i in 0..2 {
        listen(&db, sam, fresh, &format!("2025-05-0{} 20:00", i + 1), 300_000, "web").await;
    }
    listen(&db, eve, alone, "2025-05-01 20:00", 300_000, "web").await;
    let w = ready(&db, kim, &libs, kim, 2025).await;
    let t = w.together.as_ref().expect("together");
    assert_eq!((t.friends.as_slice(), t.ms), (&["SAM".to_string()][..], (270 + 35) * 60_000));
    let shared = t.shared_artist.as_ref().unwrap();
    assert_eq!((shared.name.as_str(), shared.ms), ("Newcomer", 210 * 60_000));
    let twin = t.twin.as_ref().unwrap();
    assert_eq!(
        (twin.name.as_str(), twin.overlap, twin.artists.as_slice()),
        ("SAM", 2, &["Newcomer".to_string(), "Trio".to_string()][..])
    );
    // Only on your own Wrapped: sam looking at kim's sees none.
    assert_eq!(ready(&db, sam, &libs, kim, 2025).await.together, None);
    // The summary image: a PNG of the summary's size, from the same data.
    let png = cdrack_server::wrapped_image::summary_png(&w).unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let dims =
        (u32::from_be_bytes(png[16..20].try_into().unwrap()), u32::from_be_bytes(png[20..24].try_into().unwrap()));
    assert_eq!(dims, (1080, 1350));
    // Its SVG has kim's figures and nothing of Together's.
    let svg = cdrack_server::wrapped_image::summary_svg(&w);
    assert!(svg.contains("KIM&apos;s 2025") && svg.contains(">Newcomer<") && !svg.contains("SAM"), "{svg}");

    // Everyone: eve sees the names, but no play buttons or covers (she
    // may not read the library).
    stats::set_scope(&db.pool, kim, "everyone").await.unwrap();
    let seen = ready(&db, eve, &[], kim, 2025).await;
    assert_eq!(seen.top_songs[0].title, "Fresh");
    assert!(seen.top_songs.iter().all(|s| s.track_id.is_none()));
    assert!(seen.top_albums.iter().all(|a| a.cover.is_none() && a.album_id.is_none()) && seen.accents.is_empty());
    assert!(seen.on_repeat.as_ref().unwrap().track_id.is_none());

    // On the web (step 2). The story: every card in the markup, the story
    // flag on, the counted figure there in full for screen readers.
    let page = kim_web.get("/wrapped/2025").await;
    assert_eq!(page.status, StatusCode::OK);
    let b = &page.body;
    assert!(b.contains(r#"class="wrapped" data-story"#), "{b}");
    assert!(b.contains(r#"data-count="270""#) && b.contains(r#"<span class="sr-text">270</span>"#), "{b}");
    for card in [
        "wc-intro",
        "wc-artist",
        "wc-artists",
        "wc-songs",
        "wc-albums",
        "wc-genres",
        "wc-new",
        "wc-when",
        "wc-days",
        "wc-front",
        "wc-where",
        "wc-compare",
        "wc-together",
        "wc-summary",
    ] {
        assert!(b.contains(&format!(r#"id="{card}""#)), "{card} missing");
    }
    assert!(b.contains("Early bird") && b.contains("Tuesday, June 10") && b.contains("March 1 to March 3"), "{b}");
    assert!(b.contains("Save as playlist") && b.contains("/wrapped/2025/playlist"), "{b}");
    assert!(b.contains("between you and SAM in 2025") && b.contains("Your listening twin"), "{b}");
    // The image: a download, never cached; only for your own year.
    let (status, headers, body) = kim_web.get_raw("/wrapped/2025/summary.png", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "image/png");
    assert_eq!(headers["content-disposition"], "attachment; filename=\"cdrack-wrapped-2025.png\"");
    assert_eq!(headers["cache-control"], "private, no-store");
    assert_eq!(&body[..4], b"\x89PNG");
    assert!(
        b.contains(r#"href="/wrapped/2025/summary.png" download="cdrack-wrapped-2025.png" hx-boost="false""#),
        "{b}"
    );
    // Web against phone: the two parts and their shares (200 of 270 min).
    assert!(b.contains(">Phone</span> <strong>74%</strong>") && b.contains(">Web</span> <strong>26%</strong>"), "{b}");
    // The plain page: no story flag, the same cards.
    let plain = kim_web.get("/wrapped/2025?all").await;
    assert!(!plain.body.contains(r#"class="wrapped" data-story"#) && !plain.body.contains("data-story-chrome"));
    assert!(plain.body.contains(r#"id="wc-summary""#) && plain.body.contains("Play as a story"));
    // /wrapped: the latest open year.
    if month != 1 && month != 12 {
        assert!(!kim_web.get("/").await.body.contains("wrapped-banner"), "no banner in month {month}");
    }
    let latest = kim_web.get("/wrapped").await;
    assert_eq!(latest.location().as_deref(), Some("/wrapped/2025"));
    // Too little, as a note; the stats page links the open years.
    let thin = kim_web.get("/wrapped/2024").await;
    assert!(thin.status == StatusCode::OK && thin.body.contains("not enough listening yet"), "{}", thin.body);
    assert!(kim_web.get("/stats").await.body.contains(r#"<a href="/wrapped/2025">2025</a>"#));
    // Someone else's: eve may (scope everyone), without play buttons or
    // the save button; with kim's scope private again, not found.
    let theirs = eve_web.get(&format!("/wrapped/2025/{kim}")).await;
    assert_eq!(theirs.status, StatusCode::OK);
    assert!(theirs.body.contains("KIM's 2025") && !theirs.body.contains("data-play-tracks"));
    assert!(!theirs.body.contains("Save as playlist") && !theirs.body.contains("summary.png"));
    assert!(!theirs.body.contains("wc-together"), "Together is the viewer's own");
    // Eve's own 2025 is too thin for an image; kim's is not hers to fetch.
    assert_eq!(eve_web.get_raw("/wrapped/2025/summary.png", &[]).await.0, StatusCode::NOT_FOUND);
    assert!(eve_web.get(&format!("/stats/{kim}")).await.body.contains(&format!(r#"href="/wrapped/2025/{kim}""#)));
    stats::set_scope(&db.pool, kim, "private").await.unwrap();
    assert_eq!(eve_web.get(&format!("/wrapped/2025/{kim}")).await.status, StatusCode::NOT_FOUND);
    stats::set_scope(&db.pool, kim, "everyone").await.unwrap();
    // Save as playlist: made once, most played first; again, the same one.
    let saved = kim_web.post("/wrapped/2025/playlist", &[]).await;
    let to = saved.location().unwrap();
    assert!(to.starts_with("/playlists/"), "{to}");
    let again = kim_web.post("/wrapped/2025/playlist", &[]).await;
    assert_eq!(again.location().as_deref(), Some(to.as_str()));
    let id: i64 = to.trim_start_matches("/playlists/").parse().unwrap();
    let entries: Vec<String> = sqlx::query_scalar(
        "SELECT t.title FROM playlist_tracks e JOIN tracks t ON t.id = e.track_id WHERE e.playlist_id = $1 ORDER BY e.position",
    )
    .bind(id)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(entries[..2], ["Fresh", "Alone"]);
    assert_eq!(entries.len(), 5);
    let name: String =
        sqlx::query_scalar("SELECT name FROM playlists WHERE id = $1").bind(id).fetch_one(&db.pool).await.unwrap();
    assert_eq!(name, "Top songs 2025");
    assert!(
        kim_web.get("/wrapped/2025").await.body.contains(&format!(r#"href="/playlists/{id}">Open Top songs 2025"#))
    );
    // Not for someone else's year, nor one that is not open.
    assert_eq!(eve_web.post("/wrapped/2024/playlist", &[]).await.status, StatusCode::NOT_FOUND);

    // A late phone batch counts at once (nothing is stored).
    listen(&db, kim, fresh, "2025-11-30 07:30", 300_000, "android").await;
    assert_eq!(ready(&db, kim, &libs, kim, 2025).await.totals.listens, 57);

    // A purged track keeps its name (the log's snapshot) but loses its
    // genre and its play button.
    sqlx::query("DELETE FROM tracks WHERE id = $1").bind(closing).execute(&db.pool).await.unwrap();
    let w = ready(&db, kim, &libs, kim, 2025).await;
    let gone = w.top_songs.iter().find(|s| s.title == "Closing").unwrap();
    assert_eq!((gone.track_id, gone.plays), (None, 3));
    let rock = w.genres.iter().find(|g| g.name == "Rock").unwrap();
    assert_eq!(rock.ms, 30 * 60_000, "two of the trio's songs left with a genre");

    db.drop().await;
    let _ = std::fs::remove_dir_all(base);
}
