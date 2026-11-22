//! The stats dashboard end to end (phase 3 step 7): totals, tops by plays
//! and by time, the hour of the week in the server's time zone, new this
//! period, albums front to back (and runs that are not), calendar years,
//! and who may open whose dashboard.

mod common;

use axum::http::StatusCode;
use cdrack_server::scan::{self, Outcome, Settings};
use cdrack_server::{accounts, libraries};
use common::audio;
use common::web::Browser;

/// A listen of `track` at `at` (an SQL timestamp expression), as the
/// player would have reported it.
async fn listen(db: &common::Db, user: i64, track: i64, at: &str, ms: i32) {
    sqlx::query(&format!(
        "INSERT INTO listens (user_id, track_id, album_id, client_id, started_at, played_ms, source, title, artist, album, \
           album_artist, duration_ms) \
         SELECT $1, t.id, t.album_id, gen_random_uuid(), {at}, $3, 'web', t.title, t.artist, t.album, t.album_artist, 200000 \
         FROM tracks t WHERE t.id = $2"
    ))
    .bind(user)
    .bind(track)
    .bind(ms)
    .execute(&db.pool)
    .await
    .unwrap();
}

fn pos(body: &str, s: &str) -> usize {
    body.find(s).unwrap_or_else(|| panic!("{s:?} not on the page"))
}

#[tokio::test]
async fn dashboard_numbers_and_privacy() {
    let Some(db) = common::Db::new().await else { return };
    let base = std::env::temp_dir().join(format!("cdrack-stats-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    std::fs::create_dir_all(base.join("cache")).unwrap();
    let files = [
        ("Trio/1.flac", "Opening", "Trio", "Three Songs", "1"),
        ("Trio/2.flac", "Middle", "Trio", "Three Songs", "2"),
        ("Trio/3.flac", "Closing", "Trio", "Three Songs", "3"),
        ("Solo/1.flac", "Alone", "Soloist", "One Song", "1"),
        ("New/1.flac", "Fresh", "Newcomer", "Debut", "1"),
    ];
    for (i, (path, title, artist, album, n)) in files.iter().enumerate() {
        let p = music.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let tags = [("TITLE", *title), ("ARTIST", *artist), ("ALBUM", *album), ("TRACKNUMBER", *n)];
        std::fs::write(p, audio::flac(i as u32 + 1, 4_410, &tags, None)).unwrap();
    }
    let library =
        libraries::create(&db.pool, &db.state().scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    let settings = Settings { cache_dir: base.join("cache"), workers: 2 };
    assert!(matches!(scan::scan_library(&db.pool, library, &settings).await.unwrap(), Outcome::Done(_)));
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

    let mut people = Vec::new();
    for name in ["kim", "sam", "eve"] {
        let (u, pass) = accounts::create(&db.pool, name, &name.to_uppercase(), false).await.unwrap();
        if name != "eve" {
            libraries::grant(&db.pool, library, u.id).await.unwrap();
        }
        let mut b = Browser::new(db.app());
        b.sign_in(name, &pass).await;
        people.push((u.id, b));
    }
    let (_eve_id, mut eve) = people.pop().unwrap();
    let (_sam_id, mut sam) = people.pop().unwrap();
    let (kim_id, mut kim) = people.pop().unwrap();

    // Yesterday 09:00 UTC: the trio front to back (5 min each), then once
    // more with a song between (not front to back). Soloist: 3 short plays
    // (60 days ago and twice yesterday). Newcomer: once, but for 40 min.
    let day = "date_trunc('day', now()) - interval '1 day'";
    for (i, t) in [opening, middle, closing].into_iter().enumerate() {
        listen(&db, kim_id, t, &format!("{day} + interval '9 hours' + interval '{} minutes'", i * 5), 300_000).await;
    }
    listen(&db, kim_id, opening, &format!("{day} + interval '12 hours'"), 300_000).await;
    listen(&db, kim_id, alone, &format!("{day} + interval '12 hours 5 minutes'"), 60_000).await;
    listen(&db, kim_id, middle, &format!("{day} + interval '12 hours 6 minutes'"), 300_000).await;
    listen(&db, kim_id, closing, &format!("{day} + interval '12 hours 11 minutes'"), 300_000).await;
    listen(&db, kim_id, alone, "now() - interval '60 days'", 60_000).await;
    listen(&db, kim_id, alone, &format!("{day} + interval '13 hours'"), 60_000).await;
    listen(&db, kim_id, fresh, &format!("{day} + interval '14 hours'"), 2_400_000).await;
    // Last year, for the calendar year choice.
    listen(&db, kim_id, alone, "date_trunc('year', now()) - interval '100 days'", 60_000).await;
    let (last_year, weekday): (i32, String) =
        sqlx::query_as(&format!("SELECT extract(year FROM now())::int - 1, to_char({day}, 'FMDay')"))
            .fetch_one(&db.pool)
            .await
            .unwrap();

    // The last 4 weeks.
    let page = kim.get("/stats?period=4w").await;
    assert_eq!(page.status, StatusCode::OK);
    let b = page.body;
    // 9 listens: 6 x 5 min (the trio) + 2 x 1 min + 40 min = 72 min.
    assert!(b.contains("1 h 12 min</span>") && b.contains("<dt>Listens</dt><dd>9</dd>"), "{b}");
    assert!(b.contains("<dt>Artists</dt><dd>3</dd>") && b.contains("<dt>Days you listened</dt><dd>1</dd>"), "{b}");
    // By plays: Trio (6) then Soloist (2) then Newcomer (1).
    assert!(pos(&b, ">Trio<") < pos(&b, ">Soloist<") && pos(&b, ">Soloist<") < pos(&b, ">Newcomer<"));
    // New this period: Newcomer, not Soloist (heard 60 days ago); Trio is new too.
    assert!(b.contains("2 artists and 4 songs heard for the first time"), "{b}");
    // Front to back once, not twice (a song between the second time).
    assert!(b.contains("Albums front to back") && b.contains("Three Songs</a>") && b.contains(">once<"), "{b}");
    // The hour of the week, in UTC.
    assert!(b.contains(&format!("<title>{weekday} 09:00 to 10:00: 15 min</title>")), "{weekday}");
    assert!(b.contains(&format!("?period=y{last_year}")), "the calendar year is offered");
    // By time: Newcomer's 40 minutes lead.
    let b = kim.get("/stats?period=4w&by=time").await.body;
    assert!(pos(&b, ">Newcomer<") < pos(&b, ">Trio<"));
    // The calendar year holds last year's listen only.
    let b = kim.get(&format!("/stats?period=y{last_year}")).await.body;
    assert!(b.contains("<dt>Listens</dt><dd>1</dd>"), "{b}");
    // All time: no "new" section.
    let b = kim.get("/stats?period=all").await.body;
    assert!(b.contains("<dt>Listens</dt><dd>11</dd>") && !b.contains("New this period"), "{b}");

    // Another time zone moves the hours (and days stay whole).
    let state = cdrack_server::AppState { timezone: std::sync::Arc::from("Asia/Kolkata"), ..db.state() };
    let mut kim_in = Browser { app: cdrack_server::router(state), cookie: kim.cookie.clone() };
    let b = kim_in.get("/stats?period=4w").await.body;
    assert!(
        b.contains(&format!("<title>{weekday} 14:00 to 15:00: 15 min</title>")),
        "+5:30 lands 09:00 in the 14:00 hour"
    );

    // Privacy: only Kim, until Kim opens it up.
    assert_eq!(sam.get(&format!("/stats/{kim_id}")).await.status, StatusCode::NOT_FOUND);
    assert_eq!(
        kim.post("/settings/stats", &[("scope", "friends")]).await.location().as_deref(),
        Some("/settings?done=stats")
    );
    assert_eq!(sam.get(&format!("/stats/{kim_id}")).await.status, StatusCode::NOT_FOUND, "not friends yet");
    sam.post("/friends", &[("name", "kim")]).await;
    let req: i64 = sqlx::query_scalar("SELECT id FROM friendships").fetch_one(&db.pool).await.unwrap();
    kim.post(&format!("/friends/{req}/accept"), &[]).await;
    assert!(sam.get("/friends").await.body.contains(&format!("href=\"/stats/{kim_id}\"")));
    let b = sam.get(&format!("/stats/{kim_id}?period=4w")).await;
    assert_eq!(b.status, StatusCode::OK);
    assert!(b.body.contains("KIM's stats") && b.body.contains("data-play-tracks"), "Sam may play Kim's top songs");
    assert_eq!(eve.get(&format!("/stats/{kim_id}")).await.status, StatusCode::NOT_FOUND);
    kim.post("/settings/stats", &[("scope", "everyone")]).await;
    let b = eve.get(&format!("/stats/{kim_id}?period=4w")).await.body;
    // Eve cannot read the library: names, but no links, covers or play buttons.
    assert!(b.contains("Three Songs") && !b.contains("href=\"/albums/") && !b.contains("data-play-tracks"), "{b}");
    assert_eq!(kim.post("/settings/stats", &[("scope", "public")]).await.status, StatusCode::UNPROCESSABLE_ENTITY);
    // A listen sent late (offline) from before: Newcomer is no longer new.
    listen(&db, kim_id, fresh, "now() - interval '90 days'", 60_000).await;
    let b = kim.get("/stats?period=4w").await.body;
    assert!(b.contains("1 artist and 3 songs heard for the first time"), "{b}");
    // The migration's backfill (for listens from before it) makes what
    // the triggers make: snapshot, reset, backfill, compare both ways.
    let migration =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/migrations/0022_stats_rollups.sql")).unwrap();
    let backfill = migration.split("-- Listens so far").nth(1).unwrap().split("-- Periods shorter").next().unwrap();
    let backfill = backfill.split_once('\n').unwrap().1;
    let tables = ["listen_firsts", "stats_totals", "stats_days", "stats_hours"];
    let listen_cols = "id, local_at, artist_key, song_key, album_key, run_pos, album_done";
    sqlx::query("SELECT stats_use_timezone('UTC')").execute(&db.pool).await.unwrap();
    for t in tables {
        sqlx::query(&format!("CREATE TABLE snap_{t} AS SELECT * FROM {t}")).execute(&db.pool).await.unwrap();
        sqlx::query(&format!("DELETE FROM {t}")).execute(&db.pool).await.unwrap();
    }
    sqlx::query(&format!("CREATE TABLE snap_listens AS SELECT {listen_cols} FROM listens"))
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE listens SET local_at = NULL, artist_key = NULL, song_key = NULL, album_key = NULL, run_pos = 0, album_done = false")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::raw_sql(backfill).execute(&db.pool).await.unwrap();
    let mut pairs: Vec<(String, String)> =
        tables.iter().map(|t| (format!("SELECT * FROM {t}"), format!("SELECT * FROM snap_{t}"))).collect();
    pairs.push((format!("SELECT {listen_cols} FROM listens"), "SELECT * FROM snap_listens".into()));
    for (now, then) in pairs {
        let diff: i64 = sqlx::query_scalar(&format!(
            "SELECT (SELECT count(*) FROM ({now} EXCEPT {then}) a) + (SELECT count(*) FROM ({then} EXCEPT {now}) b)"
        ))
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(diff, 0, "backfill differs from the triggers: {now}");
    }
    let done: i64 =
        sqlx::query_scalar("SELECT count(*) FROM listens WHERE album_done").fetch_one(&db.pool).await.unwrap();
    assert_eq!(done, 1, "one run front to back");
    // A delete rebuilds the rollups: without the late listen, Newcomer
    // is new again; an account's go with the account.
    sqlx::query("DELETE FROM listens WHERE user_id = $1 AND started_at < now() - interval '80 days' AND track_id = $2")
        .bind(kim_id)
        .bind(fresh)
        .execute(&db.pool)
        .await
        .unwrap();
    let b = kim.get("/stats?period=4w").await.body;
    assert!(b.contains("2 artists and 4 songs heard for the first time"), "{b}");
    assert!(kim.get("/stats?period=all").await.body.contains("<dt>Listens</dt><dd>11</dd>"));
    listen(&db, _sam_id, alone, "now() - interval '1 day'", 60_000).await;
    sqlx::query("DELETE FROM users WHERE id = $1").bind(_sam_id).execute(&db.pool).await.unwrap();
    let left: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM stats_totals WHERE user_id = $1) + (SELECT count(*) FROM stats_days WHERE user_id = $1)",
    )
    .bind(_sam_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(left, 0);
    let _ = std::fs::remove_dir_all(&base);
    db.drop().await;
}
