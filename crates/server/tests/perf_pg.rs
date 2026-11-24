//! The step 6 target: every browse page under 100 ms server time against a
//! generated 200k-track catalog (20k albums, 4k artists). Seeds in SQL,
//! times each page through the router (median of 5 after a warm-up).
//!
//! Ignored by default (it takes a minute): run with
//! `cargo test --release -p cdrack-server --test perf_pg -- --ignored --nocapture`.

mod common;

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use cdrack_server::accounts;
use common::web::Browser;

/// 400 made-up words from syllables, deterministic.
fn vocabulary() -> Vec<String> {
    let syl = [
        "ka", "lo", "mi", "ra", "ne", "to", "su", "vi", "del", "lan", "mor", "sel", "tin", "bar", "gol", "wen", "ster",
        "fy", "qua", "zen",
    ];
    let mut words = Vec::new();
    'outer: for a in syl {
        for b in syl {
            if a != b {
                words.push(format!("{a}{b}"));
                if words.len() == 380 {
                    break 'outer;
                }
            }
        }
    }
    words.extend(
        [
            "night", "light", "river", "summer", "heart", "blue", "road", "home", "fire", "rain", "gold", "moon",
            "dream", "song", "city", "wild", "storm", "ocean", "dance", "love",
        ]
        .map(String::from),
    );
    words
}

/// Seed the 200k-track catalog into an empty, migrated database.
async fn seed(pool: &sqlx::PgPool, words: &[String]) {
    let started = Instant::now();
    let seed = [
        "INSERT INTO libraries (name) VALUES ('Big')",
        "INSERT INTO library_roots (library_id, path) SELECT id, '/music' FROM libraries",
        "INSERT INTO covers (hash, width, height, accent) \
           SELECT lpad(to_hex(i), 64, '0'), 600, 600, '#' || lpad(to_hex((i * 7919) % 16777215), 6, '0') \
           FROM generate_series(1, 2000) i",
        "INSERT INTO artists (key, name, search_text, sort_key) \
           SELECT 'name:' || w, initcap(w), w, w FROM ( \
             SELECT DISTINCT $1[1 + (i * 7) % 400] || ' ' || $1[1 + (i * 13) % 400] || ' ' || i AS w \
             FROM generate_series(1, 4000) i) s",
        "INSERT INTO albums (library_id, grouping_key, family, title, artist_name, artist_kind, compilation, year, \
           disc_total, added_at, search_text, sort_title, sort_artist, track_count, duration_ms, formats, genres, cover_id) \
         SELECT 1, 'g' || i, 'f' || i, initcap(t), ar.name, 'tagged', false, 1960 + i % 65, \
           CASE WHEN i % 10 = 0 THEN 2 ELSE 1 END, now() - (i || ' minutes')::interval, \
           t || ' ' || ar.search_text, t, ar.sort_key, 10, 2400000, \
           CASE WHEN i % 7 = 0 THEN ARRAY['mp3'] ELSE ARRAY['flac'] END, \
           ARRAY[(ARRAY['Rock', 'Folk', 'Jazz', 'Electronic', 'Classical', 'Hip-Hop', 'Pop', 'Soul'])[1 + i % 8]], \
           1 + i % 2000 \
         FROM generate_series(1, 20000) i \
         CROSS JOIN LATERAL (SELECT $1[1 + (i * 31) % 400] || ' ' || $1[1 + (i * 17) % 400] AS t) tt \
         JOIN artists ar ON ar.id = 1 + i % 4000",
        "INSERT INTO album_artists (album_id, position, artist_id) \
           SELECT a.id, 0, ar.id FROM albums a JOIN artists ar ON ar.name = a.artist_name",
        "INSERT INTO tracks (library_id, root_id, path, size, mtime_ns, identity, container, tags, title, artist, album, \
           album_artist, track_number, disc_number, codec, duration_ms, album_id, album_disc, album_position, search_text, \
           genres, year, created_at) \
         SELECT 1, 1, 'p/' || a.id || '/' || n, 1000, 1, 'audio-sha256:' || lpad(to_hex(a.id * 100 + n), 64, '0'), \
           'flac', '[]'::jsonb, initcap(tt), a.artist_name, a.title, a.artist_name, n, \
           CASE WHEN a.disc_total = 2 AND n > 5 THEN 2 ELSE 1 END, a.formats[1], 240000, a.id, \
           CASE WHEN a.disc_total = 2 AND n > 5 THEN 2 ELSE 1 END, n, \
           tt || ' ' || a.search_text, a.genres, a.year, a.added_at \
         FROM albums a CROSS JOIN generate_series(1, 10) n \
         CROSS JOIN LATERAL (SELECT $1[1 + (a.id * 11 + n * 29) % 400] || ' ' || $1[1 + (n * 3) % 400] AS tt) x",
        "INSERT INTO track_artists (track_id, position, artist_id) \
           SELECT t.id, 0, aa.artist_id FROM tracks t JOIN album_artists aa ON aa.album_id = t.album_id",
        "INSERT INTO library_artists (library_id, artist_id, albums) \
           SELECT 1, aa.artist_id, count(*) FROM album_artists aa GROUP BY aa.artist_id",
        "INSERT INTO search_words (library_id, word) \
           SELECT DISTINCT 1, w FROM tracks t, regexp_split_to_table(t.search_text, ' ') w WHERE w <> ''",
        // What autovacuum does after a big scan: the visibility map lets
        // smart playlists read their covering index alone.
        "VACUUM ANALYZE",
    ];
    for sql in seed {
        let q = sqlx::query(sql);
        let q = if sql.contains("$1") { q.bind(words) } else { q };
        q.execute(pool).await.unwrap_or_else(|e| panic!("{e}\n{sql}"));
    }
    let tracks: i64 = sqlx::query_scalar("SELECT count(*) FROM tracks").fetch_one(pool).await.unwrap();
    assert_eq!(tracks, 200_000);
    println!("seeded {tracks} tracks in {:.1} s", started.elapsed().as_secs_f64());
}

#[tokio::test]
#[ignore]
async fn every_page_under_100ms_at_200k_tracks() {
    fn smart_rules() -> Vec<(&'static str, cdrack_core::smart::Rules)> {
        use cdrack_core::smart::{Cond, Field, Group, Item, Limit, Op, Rules, Sort};
        let c = |field, op, v: &str| Cond { field, op, value: v.into(), value2: String::new() };
        vec![
            (
                "Jazz or soul from the nineties, shuffled",
                Rules {
                    all: true,
                    items: vec![
                        Item::Group(Group {
                            all: false,
                            conds: vec![c(Field::Genre, Op::Is, "jazz"), c(Field::Genre, Op::Is, "soul")],
                        }),
                        Item::Cond(c(Field::Decade, Op::Is, "1990")),
                    ],
                    sort: Sort::Random,
                    limit: None,
                },
            ),
            (
                "Never played rock, two hours",
                Rules {
                    all: true,
                    items: vec![
                        Item::Cond(c(Field::Genre, Op::Is, "rock")),
                        Item::Cond(c(Field::LastPlayed, Op::Never, "")),
                    ],
                    sort: Sort::Random,
                    limit: Some(Limit::Minutes(120)),
                },
            ),
            (
                "An artist's songs by title (text rules read the table)",
                Rules {
                    all: true,
                    items: vec![Item::Cond(c(Field::Artist, Op::Contains, "mira"))],
                    sort: Sort::Title,
                    limit: None,
                },
            ),
            (
                "Folk-ish flac, longest unplayed",
                Rules {
                    all: true,
                    items: vec![
                        Item::Cond(c(Field::Genre, Op::Contains, "ol")),
                        Item::Cond(c(Field::Format, Op::Is, "flac")),
                    ],
                    sort: Sort::LongestUnplayed,
                    limit: Some(Limit::Tracks(200)),
                },
            ),
        ]
    }
    let Some(db) = common::Db::new().await else { return };
    let words = vocabulary();
    seed(&db.pool, &words).await;

    let (user, pass) = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap();
    cdrack_server::libraries::grant(&db.pool, 1, user.id).await.unwrap();
    // A listener's history: 30,000 played songs, 500 liked albums.
    for sql in [
        "INSERT INTO plays (user_id, track_id, count, last_played) \
           SELECT $1, id, 1 + id % 17, now() - ((id % 900) || ' days')::interval FROM tracks WHERE id % 7 < 1 + (id % 3)",
        "INSERT INTO likes (user_id, album_id) SELECT $1, id FROM albums WHERE id % 40 = 0",
        "ANALYZE",
    ] {
        let q = sqlx::query(sql);
        let q = if sql.contains("$1") { q.bind(user.id) } else { q };
        q.execute(&db.pool).await.unwrap();
    }
    // A household's listen log: four people, three years, about 50 listens
    // a day each, in runs through albums in order (so front to back has
    // work to do): 219,000 listens.
    let mut household = vec![user.id];
    for name in ["sam", "eve", "ana"] {
        household.push(accounts::create(&db.pool, name, name, false).await.unwrap().0.id);
    }
    let started = Instant::now();
    // In bulk with the triggers off, then the migration's own backfill
    // (so it is exercised at this size too).
    sqlx::query("ALTER TABLE listens DISABLE TRIGGER USER").execute(&db.pool).await.unwrap();
    for (k, who) in household.iter().enumerate() {
        sqlx::query(
            "INSERT INTO listens (user_id, track_id, album_id, client_id, started_at, played_ms, source, title, artist, \
               album, album_artist, duration_ms, track_number) \
             SELECT $1, t.id, t.album_id, gen_random_uuid(), \
               now() - ((54749 - i) * interval '28 minutes 48 seconds') - ($2 * interval '7 minutes'), \
               120000 + (i * 7919) % 120000, 'web', t.title, t.artist, t.album, t.album_artist, 240000, t.track_number \
             FROM generate_series(0, 54749) i \
             JOIN tracks t ON t.album_id = 1 + ((i / 10) * 7919 + $2 * 131) % 20000 AND t.track_number = 1 + i % 10",
        )
        .bind(who)
        .bind(k as i32)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    sqlx::query("ALTER TABLE listens ENABLE TRIGGER USER").execute(&db.pool).await.unwrap();
    let migration =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/migrations/0022_stats_rollups.sql")).unwrap();
    let backfill = migration.split("-- Listens so far").nth(1).unwrap().split("-- Periods shorter").next().unwrap();
    sqlx::raw_sql(backfill.split_once('\n').unwrap().1).execute(&db.pool).await.unwrap();
    sqlx::query("VACUUM ANALYZE").execute(&db.pool).await.unwrap();
    let listens: i64 = sqlx::query_scalar("SELECT count(*) FROM listens").fetch_one(&db.pool).await.unwrap();
    println!("seeded {listens} listens in {:.1} s", started.elapsed().as_secs_f64());
    let year: i32 = sqlx::query_scalar("SELECT extract(year FROM now())::int - 1").fetch_one(&db.pool).await.unwrap();
    let mut smart = Vec::new();
    // Text rules (title, artist, album) read the wide table rather than the
    // covering index: their pages get 150 ms (decision 54).
    let mut text_rule = Vec::new();
    for (name, rules) in cdrack_core::smart::presets().into_iter().chain(smart_rules()) {
        let id = cdrack_server::playlists::create_smart(&db.pool, user.id, name, &rules).await.unwrap();
        if rules
            .conds()
            .any(|c| c.field.kind() == cdrack_core::smart::Kind::Text && c.field != cdrack_core::smart::Field::Genre)
        {
            text_rule.push(format!("/playlists/{id}"));
        }
        smart.push(id);
    }
    let mut b = Browser::new(db.app());
    b.sign_in("kim", &pass).await;
    let album: i64 =
        sqlx::query_scalar("SELECT id FROM albums WHERE disc_total = 2 LIMIT 1").fetch_one(&db.pool).await.unwrap();
    let artist: i64 =
        sqlx::query_scalar("SELECT artist_id FROM album_artists LIMIT 1").fetch_one(&db.pool).await.unwrap();
    let (w1, w2) = (&words[40], &words[391]);
    let typo: String = {
        let mut c: Vec<char> = w1.chars().collect();
        c.swap(1, 2);
        c.into_iter().collect()
    };
    let pages = [
        "/".to_string(),
        "/albums".into(),
        "/albums?sort=artist&page=200".into(),
        "/albums?sort=year&genre=Jazz&decade=1990&format=flac".into(),
        format!("/albums/{album}"),
        "/artists".into(),
        "/artists?page=60".into(),
        format!("/artists/{artist}"),
        format!("/search?q={w1}"),
        format!("/search?q={w1}+{w2}"),
        format!("/search?q={typo}"),
        "/search?q=ka".into(),
        "/stats?period=7d".into(),
        "/stats?period=4w".into(),
        "/stats?period=12m".into(),
        format!("/stats?period=y{year}"),
        "/stats?period=all".into(),
        "/stats?period=all&by=time".into(),
    ]
    .into_iter()
    .chain(smart.iter().map(|id| format!("/playlists/{id}")))
    .collect::<Vec<_>>();
    let mut worst = Duration::ZERO;
    let mut slow_text = Duration::ZERO;
    let mut report = Vec::new();
    for p in &pages {
        let r = b.get(p).await;
        assert_eq!(r.status, StatusCode::OK, "{p}");
        let mut times = Vec::new();
        for _ in 0..5 {
            let t = Instant::now();
            let r = b.get(p).await;
            times.push(t.elapsed());
            assert_eq!(r.status, StatusCode::OK);
        }
        times.sort();
        let median = times[2];
        println!("{:>7.1} ms  {p}", median.as_secs_f64() * 1000.0);
        if text_rule.contains(p) {
            slow_text = slow_text.max(median);
        } else {
            worst = worst.max(median);
        }
        report.push(format!("{:>7.1} ms  {p}", median.as_secs_f64() * 1000.0));
    }
    // Wrapped (phase 5 step 1): last year for each person, under 500 ms.
    let libs = cdrack_server::libraries::readable(&db.pool, user.id).await.unwrap();
    let mut wrapped_worst = Duration::ZERO;
    for who in &household {
        let mut times = Vec::new();
        for _ in 0..6 {
            let t = Instant::now();
            // Each their own (the others' stats are private).
            let w = cdrack_server::wrapped::wrapped(&db.pool, *who, &libs, *who, year, "UTC").await.unwrap();
            times.push(t.elapsed());
            assert!(matches!(w, cdrack_server::wrapped::Outcome::Ready(_)), "{year} is ready: {w:?}");
        }
        // The first run warms up; the median of the other five.
        times.remove(0);
        times.sort();
        println!("{:>7.1} ms  wrapped {year} for user {who}", times[2].as_secs_f64() * 1000.0);
        wrapped_worst = wrapped_worst.max(times[2]);
    }
    // CDRACK_PERF_KEEP=1 keeps the seeded database for EXPLAIN work.
    if std::env::var_os("CDRACK_PERF_KEEP").is_some() {
        println!("kept database {}", db.name);
    } else {
        db.drop().await;
    }
    assert!(worst < Duration::from_millis(100), "slowest page {worst:?}:\n{}", report.join("\n"));
    assert!(wrapped_worst < Duration::from_millis(500), "slowest Wrapped {wrapped_worst:?}");
    assert!(slow_text < Duration::from_millis(150), "slowest text-rule page {slow_text:?}");
}

/// Phase 4 step 2: the phone's first sync of 200,000 tracks pages in
/// under 100 ms each (the server's renumbering runs beforehand, in the
/// background); after one album's edit the next sync is one small page.
#[tokio::test]
#[ignore]
async fn sync_pages_under_100ms_at_200k_tracks() {
    use sha2::Digest as _;
    let Some(db) = common::Db::new().await else { return };
    seed(&db.pool, &vocabulary()).await;
    let (user, _) = cdrack_server::accounts::create(&db.pool, "kim", "", false).await.unwrap();
    cdrack_server::libraries::grant(&db.pool, 1, user.id).await.unwrap();
    let token = format!("{:0>43}", "perf");
    sqlx::query("INSERT INTO devices (user_id, name, token_sha256) VALUES ($1, 'Phone', $2)")
        .bind(user.id)
        .bind(sha2::Sha256::digest(token.as_bytes()).to_vec())
        .execute(&db.pool)
        .await
        .unwrap();
    let t = Instant::now();
    cdrack_server::sync::refresh_dirty(&db.pool, Duration::from_secs(5)).await.unwrap();
    println!("first numbering of 220,000 rows: {:.1} s (background)", t.elapsed().as_secs_f64());
    sqlx::query("VACUUM ANALYZE sync_rows").execute(&db.pool).await.unwrap();

    let app = db.app();
    let page = |cursor: String| {
        let app = app.clone();
        let token = token.clone();
        async move {
            let req = axum::http::Request::get(format!("/api/v1/sync?cursor={cursor}"))
                .header("host", "music.test")
                .header("authorization", format!("Bearer {token}"))
                .body(axum::body::Body::empty())
                .unwrap();
            let t = Instant::now();
            let res = tower::ServiceExt::oneshot(app, req).await.unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            let bytes = http_body_util::BodyExt::collect(res.into_body()).await.unwrap().to_bytes();
            let took = t.elapsed();
            let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            (took, bytes.len(), v)
        }
    };
    let (mut cursor, mut n, mut rows, mut worst, mut total) =
        (String::new(), 0, 0usize, Duration::ZERO, Duration::ZERO);
    let mut sizes = 0usize;
    loop {
        let (took, size, v) = page(cursor.clone()).await;
        n += 1;
        rows += v["changes"].as_array().unwrap().len();
        worst = worst.max(took);
        total += took;
        sizes += size;
        cursor = v["cursor"].as_str().unwrap().to_string();
        if !v["more"].as_bool().unwrap() {
            break;
        }
    }
    println!(
        "first sync: {rows} changes in {n} pages, {:.1} MB, {:.1} s in all, slowest page {:.1} ms",
        sizes as f64 / 1e6,
        total.as_secs_f64(),
        worst.as_secs_f64() * 1000.0
    );
    assert_eq!(rows, 220_000);

    // One album retitled by its owner: renumbered in the background, then
    // one small page.
    sqlx::query("UPDATE tracks SET album = 'Renamed' WHERE album_id = 7").execute(&db.pool).await.unwrap();
    sqlx::query("UPDATE albums SET title = 'Renamed' WHERE id = 7").execute(&db.pool).await.unwrap();
    let t = Instant::now();
    cdrack_server::sync::refresh_dirty(&db.pool, Duration::from_secs(5)).await.unwrap();
    println!("renumbering after one album's edit: {:.1} s (background)", t.elapsed().as_secs_f64());
    let (took, size, v) = page(cursor).await;
    println!(
        "delta: {} changes, {size} bytes, {:.1} ms",
        v["changes"].as_array().unwrap().len(),
        took.as_secs_f64() * 1000.0
    );
    assert_eq!(v["changes"].as_array().unwrap().len(), 11, "the album and its 10 tracks");
    assert!(!v["more"].as_bool().unwrap());
    db.drop().await;
    assert!(worst < Duration::from_millis(100), "slowest sync page {worst:?}");
}

/// Development aid: `CDRACK_PERF_DB=<database>` keeps a seeded catalog
/// between runs (seeding takes a while) and prints the plans of the browse
/// and search queries. Run with `-- --ignored --nocapture explain`.
#[tokio::test]
#[ignore]
async fn explain() {
    let (Ok(base), Ok(name)) = (std::env::var("CDRACK_TEST_DATABASE_URL"), std::env::var("CDRACK_PERF_DB")) else {
        eprintln!("SKIP: set CDRACK_TEST_DATABASE_URL and CDRACK_PERF_DB");
        return;
    };
    let admin = sqlx::PgPool::connect(&base).await.unwrap();
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
        .bind(&name)
        .fetch_one(&admin)
        .await
        .unwrap();
    if !exists {
        sqlx::query(&format!("CREATE DATABASE {name}")).execute(&admin).await.unwrap();
    }
    let url = format!("{}/{name}", base.rsplit_once('/').unwrap().0);
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    cdrack_server::MIGRATOR.run(&pool).await.unwrap();
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM tracks").fetch_one(&pool).await.unwrap();
    if n == 0 {
        seed(&pool, &vocabulary()).await;
    }
    // CDRACK_PERF_PAGES=/,/search?q=mira: request pages through the router
    // with every statement's time logged.
    if let Ok(pages) = std::env::var("CDRACK_PERF_PAGES") {
        let _ = tracing_subscriber::fmt().with_env_filter("sqlx::query=debug").with_test_writer().try_init();
        let cache = std::env::temp_dir().join("cdrack-perf-cache");
        std::fs::create_dir_all(&cache).unwrap();
        let state = cdrack_server::AppState {
            cookie_secure: false,
            ..cdrack_server::AppState::new(
                cdrack_server::connect(&url, 4).await.unwrap(),
                cdrack_server::scan::Settings { cache_dir: cache, workers: 1 },
            )
        };
        let name = format!("perf{}", uuid::Uuid::new_v4().simple());
        let (user, pass) = accounts::create(&pool, &name[..20], "Perf", false).await.unwrap();
        cdrack_server::libraries::grant(&pool, 1, user.id).await.unwrap();
        let mut b = Browser::new(cdrack_server::router(state));
        b.sign_in(&name[..20], &pass).await;
        for p in pages.split(',') {
            b.get(p).await;
            println!("==== {p}");
            let t = Instant::now();
            b.get(p).await;
            println!("==== {p}: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        }
        return;
    }
    let libs = vec![1_i64];
    let sql = std::env::var("CDRACK_PERF_SQL").unwrap_or_else(|_| "SELECT 1".into());
    for stmt in sql.split(";;") {
        let rows: Vec<String> = sqlx::query_scalar(&format!("EXPLAIN (ANALYZE, BUFFERS OFF) {stmt}"))
            .bind(&libs)
            .fetch_all(&pool)
            .await
            .unwrap_or_else(|e| panic!("{e}\n{stmt}"));
        println!("---- {stmt}\n{}", rows.join("\n"));
    }
}
