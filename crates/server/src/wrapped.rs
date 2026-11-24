//! Wrapped (decisions 74 to 80): a person's calendar year, computed on
//! request from the listen log and the stats rollups (migration 0022), in
//! the server's time zone, never stored. Names come from the log's
//! snapshots (decision 45); links, covers and play buttons only where the
//! viewer may read the library. The year's slice of the log is read
//! through the stats' covering index, as the dashboard's calendar years.

use cdrack_core::api;
use sqlx::PgPool;

use crate::stats;

/// Below either, "not enough listening yet" (decision 74).
pub const MIN_LISTENS: i64 = 50;
pub const MIN_MS: i64 = 3 * 3_600_000;
/// The song on repeat needs at least this many plays in one day.
pub const REPEAT_MIN: i64 = 3;
/// Each top list.
const TOP: i64 = 5;

#[derive(Debug)]
pub enum Outcome {
    Ready(Box<api::Wrapped>),
    /// The year is open but too thin to tell a story.
    NotEnough {
        listens: i64,
        ms: i64,
    },
    /// This year's opens on 1 December (`opens`, ISO).
    NotYet {
        opens: String,
    },
    /// Not this viewer's to see (decision 76), a future year, no account.
    NotFound,
}

/// Whether `year`'s Wrapped is open on a local day in `today` (year,
/// month): past years always, the current one from 1 December (decision
/// 74).
pub fn is_open(year: i32, today: (i32, i32)) -> bool {
    year < today.0 || (year == today.0 && today.1 == 12)
}

/// Where most listening falls in the day (24 hourly times): early bird
/// (5 to 11), daytime (11 to 17), evening (17 to 22), night owl (22 to 5).
/// A tie goes to the earlier part of the day.
pub fn pattern(hours: &[i64]) -> &'static str {
    let at = |h: usize| hours.get(h).copied().unwrap_or(0);
    let sum = |r: std::ops::Range<usize>| r.map(at).sum::<i64>();
    let parts = [
        ("early_bird", sum(5..11)),
        ("daytime", sum(11..17)),
        ("evening", sum(17..22)),
        ("night_owl", sum(22..24) + sum(0..5)),
    ];
    let mut best = parts[0];
    for p in parts {
        if p.1 > best.1 {
            best = p;
        }
    }
    best.0
}

/// The year's listens: `$1` the person, `$2` the year, `$3` the time zone.
const IN: &str = "l.user_id = $1 AND l.started_at >= make_timestamptz($2, 1, 1, 0, 0, 0, $3) \
                  AND l.started_at < make_timestamptz($2 + 1, 1, 1, 0, 0, 0, $3)";
/// The year's day rollups: `$1` the person, `$2` the year.
const DAYS: &str = "d.user_id = $1 AND d.day >= make_date($2, 1, 1) AND d.day < make_date($2 + 1, 1, 1)";

/// The local date today and its year and month.
async fn today(pool: &PgPool, tz: &str) -> sqlx::Result<(i32, i32, String)> {
    sqlx::query_as(
        "SELECT extract(year FROM now() AT TIME ZONE $1)::int, extract(month FROM now() AT TIME ZONE $1)::int, \
           to_char(now() AT TIME ZONE $1, 'YYYY-MM-DD')",
    )
    .bind(tz)
    .fetch_one(pool)
    .await
}

/// A year's listens and time heard, from the day rollups.
async fn year_totals(pool: &PgPool, owner: i64, year: i32) -> sqlx::Result<(i64, i64, i64)> {
    sqlx::query_as(&format!(
        "SELECT coalesce(sum(d.plays), 0)::bigint, coalesce(sum(d.ms), 0)::bigint, count(*) FROM stats_days d \
         WHERE {DAYS}"
    ))
    .bind(owner)
    .bind(year)
    .fetch_one(pool)
    .await
}

/// The years with a Wrapped open for `owner`, newest first: listened
/// enough (the minimum), and opened (decision 74). For the viewer's own
/// list, or someone else's when their scope allows (else empty).
pub async fn years(pool: &PgPool, viewer: i64, owner: i64, tz: &str) -> sqlx::Result<Vec<i32>> {
    if !stats::can_view(pool, viewer, owner).await? {
        return Ok(Vec::new());
    }
    stats::use_timezone(pool, tz).await?;
    let (ty, tm, _) = today(pool, tz).await?;
    let rows: Vec<(i32, i64, i64)> = sqlx::query_as(
        "SELECT extract(year FROM day)::int, sum(plays)::bigint, sum(ms)::bigint FROM stats_days \
         WHERE user_id = $1 GROUP BY 1 ORDER BY 1 DESC",
    )
    .bind(owner)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter(|(y, listens, ms)| is_open(*y, (ty, tm)) && *listens >= MIN_LISTENS && *ms >= MIN_MS)
        .map(|(y, _, _)| y)
        .collect())
}

type AlbumRow = (String, Option<String>, Option<i64>, Option<String>, Option<String>, i64, i64);
/// The album finished most: title, artist, id, cover, plays, time, times finished.
type FinishedRow = (String, Option<String>, Option<i64>, Option<String>, i64, i64, i64);

/// `owner`'s Wrapped for `year`, as `viewer` may see it; `viewer_libs` are
/// the libraries the viewer may read (links, covers, play buttons).
pub async fn wrapped(
    pool: &PgPool,
    viewer: i64,
    viewer_libs: &[i64],
    owner: i64,
    year: i32,
    tz: &str,
) -> sqlx::Result<Outcome> {
    if !(2000..=2999).contains(&year) || !stats::can_view(pool, viewer, owner).await? {
        return Ok(Outcome::NotFound);
    }
    let Some(name) = sqlx::query_scalar::<_, String>("SELECT display_name FROM users WHERE id = $1")
        .bind(owner)
        .fetch_optional(pool)
        .await?
    else {
        return Ok(Outcome::NotFound);
    };
    stats::use_timezone(pool, tz).await?;
    let (ty, tm, today) = today(pool, tz).await?;
    if year > ty {
        return Ok(Outcome::NotFound);
    }
    if !is_open(year, (ty, tm)) {
        return Ok(Outcome::NotYet { opens: format!("{year}-12-01") });
    }
    let (listens, ms, days) = year_totals(pool, owner, year).await?;
    if listens < MIN_LISTENS || ms < MIN_MS {
        return Ok(Outcome::NotEnough { listens, ms });
    }

    let counts = async {
        sqlx::query_as::<_, (i64, i64, i64)>(&format!(
            "SELECT count(DISTINCT l.artist_key), count(DISTINCT l.song_key), count(DISTINCT l.album_key) \
             FROM listens l WHERE {IN}"
        ))
        .bind(owner)
        .bind(year)
        .bind(tz)
        .fetch_one(pool)
        .await
    };

    // Artists and albums by time heard, songs by plays (decision 75).
    let artists = async {
        sqlx::query_as::<_, (String, i64, i64, String)>(&format!(
            "WITH r AS (SELECT l.artist_key AS key, count(*) AS plays, sum(l.played_ms)::bigint AS ms FROM listens l \
               WHERE {IN} AND l.artist_key IS NOT NULL GROUP BY 1 ORDER BY ms DESC, plays DESC, 1 LIMIT {TOP}) \
             SELECT s.label, r.plays, r.ms, r.key FROM r \
             JOIN stats_totals s ON s.user_id = $1 AND s.kind = 'artist' AND s.key = r.key \
             ORDER BY r.ms DESC, r.plays DESC, s.label"
        ))
        .bind(owner)
        .bind(year)
        .bind(tz)
        .fetch_all(pool)
        .await
    };

    let songs = async {
        sqlx::query_as::<_, (String, Option<String>, Option<i64>, i64, i64)>(&format!(
            "WITH r AS (SELECT l.song_key AS key, count(*) AS plays, sum(l.played_ms)::bigint AS ms FROM listens l \
               WHERE {IN} GROUP BY 1 ORDER BY plays DESC, ms DESC, 1 LIMIT {TOP}) \
             SELECT s.label, s.sub, t.id, r.plays, r.ms FROM r \
             JOIN stats_totals s ON s.user_id = $1 AND s.kind = 'song' AND s.key = r.key \
             LEFT JOIN tracks t ON t.id = s.ref AND t.library_id = ANY($4) AND t.missing_since IS NULL \
             ORDER BY r.plays DESC, r.ms DESC, s.label"
        ))
        .bind(owner)
        .bind(year)
        .bind(tz)
        .bind(viewer_libs)
        .fetch_all(pool)
        .await
    };

    let albums = async {
        sqlx::query_as::<_, AlbumRow>(&format!(
            "WITH r AS (SELECT l.album_key AS key, count(*) AS plays, sum(l.played_ms)::bigint AS ms FROM listens l \
               WHERE {IN} AND l.album_key IS NOT NULL GROUP BY 1 ORDER BY ms DESC, plays DESC, 1 LIMIT {TOP}) \
             SELECT s.label, s.sub, a.id, c.hash, c.accent, r.plays, r.ms FROM r \
             JOIN stats_totals s ON s.user_id = $1 AND s.kind = 'album' AND s.key = r.key \
             LEFT JOIN albums a ON a.id = s.ref AND a.library_id = ANY($4) LEFT JOIN covers c ON c.id = a.cover_id \
             ORDER BY r.ms DESC, r.plays DESC, s.label"
        ))
        .bind(owner)
        .bind(year)
        .bind(tz)
        .bind(viewer_libs)
        .fetch_all(pool)
        .await
    };

    // The catalog's genres of the songs heard; a song with several splits
    // its time between them, and genres differing only in case are one.
    let genres = async {
        sqlx::query_as::<_, (String, i64)>(&format!(
            "SELECT min(g), sum(l.played_ms::numeric / cardinality(t.genres))::bigint AS ms \
             FROM listens l JOIN tracks t ON t.id = l.track_id CROSS JOIN unnest(t.genres) g \
             WHERE {IN} AND cardinality(t.genres) > 0 GROUP BY lower(g) ORDER BY ms DESC, 1 LIMIT {TOP}"
        ))
        .bind(owner)
        .bind(year)
        .bind(tz)
        .fetch_all(pool)
        .await
    };

    // First heard this year: `listen_firsts`, kept by a trigger.
    let new_artists = async {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM listen_firsts WHERE user_id = $1 AND kind = 'artist' \
               AND first_at >= make_timestamptz($2, 1, 1, 0, 0, 0, $3) \
               AND first_at < make_timestamptz($2 + 1, 1, 1, 0, 0, 0, $3)",
        )
        .bind(owner)
        .bind(year)
        .bind(tz)
        .fetch_one(pool)
        .await?;
        let top: Vec<(String, i64, i64)> = sqlx::query_as(&format!(
            "WITH f AS (SELECT key FROM listen_firsts WHERE user_id = $1 AND kind = 'artist' \
               AND first_at >= make_timestamptz($2, 1, 1, 0, 0, 0, $3) \
               AND first_at < make_timestamptz($2 + 1, 1, 1, 0, 0, 0, $3)), \
             r AS (SELECT l.artist_key AS key, count(*) AS plays, sum(l.played_ms)::bigint AS ms \
               FROM listens l JOIN f ON f.key = l.artist_key WHERE {IN} GROUP BY 1) \
             SELECT s.label, r.plays, r.ms FROM r \
             JOIN stats_totals s ON s.user_id = $1 AND s.kind = 'artist' AND s.key = r.key \
             ORDER BY r.plays DESC, r.ms DESC, s.label LIMIT {TOP}"
        ))
        .bind(owner)
        .bind(year)
        .bind(tz)
        .fetch_all(pool)
        .await?;
        Ok::<_, sqlx::Error>((count, top))
    };

    let hours = async {
        sqlx::query_as::<_, (i32, i64)>(&format!(
            "SELECT extract(hour FROM l.local_at)::int, sum(l.played_ms)::bigint FROM listens l WHERE {IN} GROUP BY 1"
        ))
        .bind(owner)
        .bind(year)
        .bind(tz)
        .fetch_all(pool)
        .await
    };

    let biggest_day = async {
        sqlx::query_as::<_, (String, i64, i64)>(&format!(
            "SELECT to_char(d.day, 'YYYY-MM-DD'), d.plays::bigint, d.ms FROM stats_days d WHERE {DAYS} \
             ORDER BY d.ms DESC, d.day LIMIT 1"
        ))
        .bind(owner)
        .bind(year)
        .fetch_optional(pool)
        .await
    };

    // Consecutive days: a day minus its rank is the same along a run.
    let streak = async {
        sqlx::query_as::<_, (i64, String, String)>(&format!(
            "WITH r AS (SELECT d.day, d.day - (row_number() OVER (ORDER BY d.day))::int AS run FROM stats_days d \
               WHERE {DAYS}) \
             SELECT count(*), to_char(min(day), 'YYYY-MM-DD'), to_char(max(day), 'YYYY-MM-DD') FROM r \
             GROUP BY run ORDER BY count(*) DESC, min(day) DESC LIMIT 1"
        ))
        .bind(owner)
        .bind(year)
        .fetch_optional(pool)
        .await
    };

    let on_repeat = async {
        sqlx::query_as::<_, (String, Option<String>, Option<i64>, String, i64)>(&format!(
            "WITH r AS (SELECT l.song_key AS key, l.local_at::date AS day, count(*) AS plays FROM listens l \
               WHERE {IN} GROUP BY 1, 2 ORDER BY plays DESC, day DESC, 1 LIMIT 1) \
             SELECT s.label, s.sub, t.id, to_char(r.day, 'YYYY-MM-DD'), r.plays FROM r \
             JOIN stats_totals s ON s.user_id = $1 AND s.kind = 'song' AND s.key = r.key \
             LEFT JOIN tracks t ON t.id = s.ref AND t.library_id = ANY($4) AND t.missing_since IS NULL"
        ))
        .bind(owner)
        .bind(year)
        .bind(tz)
        .bind(viewer_libs)
        .fetch_optional(pool)
        .await
    };

    // Front to back: the listen completing a run is marked on arrival
    // (migration 0022); a run counts in the year it ended in.
    let front = async {
        let (times, distinct): (i64, i64) = sqlx::query_as(&format!(
            "SELECT count(*), count(DISTINCT l.album_id) FROM listens l WHERE {IN} AND l.album_done"
        ))
        .bind(owner)
        .bind(year)
        .bind(tz)
        .fetch_one(pool)
        .await?;
        let top: Option<FinishedRow> = sqlx::query_as(&format!(
            "WITH d AS (SELECT l.album_id, count(*) AS times, max(l.started_at) AS at FROM listens l \
               WHERE {IN} AND l.album_done GROUP BY 1 ORDER BY times DESC, at DESC LIMIT 1), \
             p AS (SELECT count(*) AS plays, coalesce(sum(l.played_ms), 0)::bigint AS ms FROM listens l, d \
               WHERE {IN} AND l.album_id = d.album_id) \
             SELECT a.title, a.artist_name, CASE WHEN a.library_id = ANY($4) THEN a.id END, \
               CASE WHEN a.library_id = ANY($4) THEN c.hash END, p.plays, p.ms, d.times \
             FROM d JOIN albums a ON a.id = d.album_id LEFT JOIN covers c ON c.id = a.cover_id CROSS JOIN p"
        ))
        .bind(owner)
        .bind(year)
        .bind(tz)
        .bind(viewer_libs)
        .fetch_optional(pool)
        .await?;
        Ok::<_, sqlx::Error>((times, distinct, top))
    };

    let sources = async {
        sqlx::query_as::<_, (String, i64, i64)>(&format!(
            "SELECT l.source, count(*), sum(l.played_ms)::bigint AS ms FROM listens l WHERE {IN} \
             GROUP BY 1 ORDER BY ms DESC, 1"
        ))
        .bind(owner)
        .bind(year)
        .bind(tz)
        .fetch_all(pool)
        .await
    };

    let last_year = async {
        let (listens, ms, _) = year_totals(pool, owner, year - 1).await?;
        if listens == 0 {
            return Ok::<_, sqlx::Error>(None);
        }
        let new_artists: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM listen_firsts WHERE user_id = $1 AND kind = 'artist' \
               AND first_at >= make_timestamptz($2, 1, 1, 0, 0, 0, $3) \
               AND first_at < make_timestamptz($2 + 1, 1, 1, 0, 0, 0, $3)",
        )
        .bind(owner)
        .bind(year - 1)
        .bind(tz)
        .fetch_one(pool)
        .await?;
        Ok(Some(api::WrappedCompare { ms, listens, new_artists }))
    };

    let (
        (artists_n, songs_n, albums_n),
        artist_rows,
        song_rows,
        album_rows,
        genre_rows,
        (new_count, new_rows),
        hour_rows,
        biggest,
        streak,
        repeat,
        (front_times, front_albums, front_top),
        source_rows,
        last_year,
    ) = tokio::try_join!(
        counts,
        artists,
        songs,
        albums,
        genres,
        new_artists,
        hours,
        biggest_day,
        streak,
        on_repeat,
        front,
        sources,
        last_year
    )?;

    // The top artist's most played song this year.
    let top_song = match artist_rows.first() {
        Some((_, _, _, key)) => {
            sqlx::query_scalar::<_, String>(&format!(
                "SELECT s.label FROM listens l \
                 JOIN stats_totals s ON s.user_id = $1 AND s.kind = 'song' AND s.key = l.song_key \
                 WHERE {IN} AND l.artist_key = $4 GROUP BY l.song_key, s.label \
                 ORDER BY count(*) DESC, sum(l.played_ms) DESC, s.label LIMIT 1"
            ))
            .bind(owner)
            .bind(year)
            .bind(tz)
            .bind(key)
            .fetch_optional(pool)
            .await?
        }
        None => None,
    };

    // Together: on the person's own Wrapped only (decision 78).
    let together = if viewer == owner { together(pool, owner, year, tz).await? } else { None };

    let mut hours = vec![0i64; 24];
    for (h, ms) in hour_rows {
        if (0..24).contains(&h) {
            hours[h as usize] = ms;
        }
    }
    let complete = year < ty;
    let accents = album_rows.iter().filter_map(|r| r.4.clone()).collect();
    let w = api::Wrapped {
        year,
        owner: name,
        complete,
        through: if complete { format!("{year}-12-31") } else { today },
        totals: api::WrappedTotals { listens, ms, days, artists: artists_n, songs: songs_n, albums: albums_n },
        top_artists: artist_rows
            .into_iter()
            .enumerate()
            .map(|(i, (name, plays, ms, _))| api::WrappedArtist {
                name,
                plays,
                ms,
                top_song: if i == 0 { top_song.clone() } else { None },
            })
            .collect(),
        top_songs: song_rows
            .into_iter()
            .map(|(title, artist, track_id, plays, ms)| api::WrappedSong { title, artist, track_id, plays, ms })
            .collect(),
        top_albums: album_rows
            .into_iter()
            .map(|(title, artist, album_id, cover, _, plays, ms)| api::WrappedAlbum {
                title,
                artist,
                album_id,
                cover,
                plays,
                ms,
            })
            .collect(),
        genres: genre_rows.into_iter().map(|(name, ms)| api::WrappedGenre { name, ms }).collect(),
        new_artists: api::WrappedNew {
            count: new_count,
            top: new_rows
                .into_iter()
                .map(|(name, plays, ms)| api::WrappedArtist { name, plays, ms, top_song: None })
                .collect(),
        },
        pattern: pattern(&hours).to_string(),
        hours,
        biggest_day: biggest.map(|(date, plays, ms)| api::WrappedDay { date, plays, ms }),
        streak: streak.filter(|s| s.0 >= 2).map(|(days, from, to)| api::WrappedStreak { days, from, to }),
        on_repeat: repeat
            .filter(|r| r.4 >= REPEAT_MIN)
            .map(|(title, artist, track_id, date, plays)| api::WrappedRepeat { title, artist, track_id, date, plays }),
        front_to_back: {
            let (top, top_times) = match front_top {
                Some((title, artist, album_id, cover, plays, ms, times)) => {
                    (Some(api::WrappedAlbum { title, artist, album_id, cover, plays, ms }), times)
                }
                None => (None, 0),
            };
            api::WrappedFrontToBack { times: front_times, albums: front_albums, top, top_times }
        },
        sources: source_rows.into_iter().map(|(source, plays, ms)| api::WrappedSource { source, plays, ms }).collect(),
        last_year,
        accents,
        together,
    };
    Ok(Outcome::Ready(Box::new(w)))
}

/// The note for a year below the minimum (web and phone say the same).
pub fn not_enough_text(year: i32, listens: i64, ms: i64) -> String {
    format!(
        "{} {} and {} in {year} so far. A Wrapped needs at least {MIN_LISTENS} listens and {} hours.",
        stats::thousands(listens),
        if listens == 1 { "listen" } else { "listens" },
        stats::hours(ms),
        MIN_MS / 3_600_000
    )
}

/// The note for a year not open yet.
pub fn not_yet_text() -> &'static str {
    "It opens on December 1, and keeps counting until the year ends."
}

/// How many top artists the listening twin compares.
pub const TWIN_TOP: usize = 20;

/// Together (decision 78): `viewer` and their friends whose stats scope
/// lets the viewer see them (friends or everyone) and who listened in
/// `year`. Nobody else is read. `None` when no friend counts.
pub async fn together(pool: &PgPool, viewer: i64, year: i32, tz: &str) -> sqlx::Result<Option<api::WrappedTogether>> {
    let friends: Vec<(i64, String, i64)> = sqlx::query_as(&format!(
        "WITH f AS (SELECT CASE WHEN requester = $1 THEN addressee ELSE requester END AS id FROM friendships \
           WHERE state = 'accepted' AND $1 IN (requester, addressee)) \
         SELECT u.id, u.display_name, (SELECT coalesce(sum(d.ms), 0)::bigint FROM stats_days d \
             WHERE {}) AS ms \
         FROM f JOIN users u ON u.id = f.id \
         WHERE NOT u.disabled AND u.stats_scope IN ('friends', 'everyone') ORDER BY u.display_name, u.id",
        DAYS.replace("d.user_id = $1", "d.user_id = u.id")
    ))
    .bind(viewer)
    .bind(year)
    .fetch_all(pool)
    .await?;
    let friends: Vec<(i64, String, i64)> = friends.into_iter().filter(|f| f.2 > 0).collect();
    if friends.is_empty() {
        return Ok(None);
    }
    let (_, own_ms, _) = year_totals(pool, viewer, year).await?;
    let mut people: Vec<i64> = vec![viewer];
    people.extend(friends.iter().map(|f| f.0));
    // Each person's time per artist this year.
    let rows: Vec<(i64, String, i64)> = sqlx::query_as(&format!(
        "SELECT l.user_id, l.artist_key, sum(l.played_ms)::bigint FROM listens l \
         WHERE {} AND l.artist_key IS NOT NULL GROUP BY 1, 2",
        IN.replace("l.user_id = $1", "l.user_id = ANY($1)")
    ))
    .bind(&people)
    .bind(year)
    .bind(tz)
    .fetch_all(pool)
    .await?;
    let mut per: std::collections::HashMap<i64, Vec<(String, i64)>> = Default::default();
    for (u, key, ms) in rows {
        per.entry(u).or_default().push((key, ms));
    }
    for v in per.values_mut() {
        v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    }
    let mine = per.get(&viewer).cloned().unwrap_or_default();
    // Played by every one of them, most time together.
    let mut shared: Option<(String, i64)> = None;
    for (key, ms) in &mine {
        let mut total = *ms;
        let mut everyone = true;
        for f in &friends {
            match per.get(&f.0).and_then(|v| v.iter().find(|(k, _)| k == key)) {
                Some((_, m)) => total += m,
                None => {
                    everyone = false;
                    break;
                }
            }
        }
        if everyone && shared.as_ref().is_none_or(|s| total > s.1) {
            shared = Some((key.clone(), total));
        }
    }
    // The twin: most of the viewer's top artists among theirs; a tie goes
    // to more time on those artists, then the name.
    let top: Vec<&String> = mine.iter().take(TWIN_TOP).map(|(k, _)| k).collect();
    let mut twin: Option<(usize, i64, &str, Vec<&String>)> = None;
    for f in &friends {
        let theirs: Vec<&(String, i64)> = per.get(&f.0).map(|v| v.iter().take(TWIN_TOP).collect()).unwrap_or_default();
        let common: Vec<&String> = top.iter().copied().filter(|k| theirs.iter().any(|(t, _)| t == *k)).collect();
        if common.is_empty() {
            continue;
        }
        let ms: i64 = theirs.iter().filter(|(t, _)| common.contains(&t)).map(|(_, m)| m).sum();
        let better = match &twin {
            None => true,
            Some((n, m, _, _)) => common.len() > *n || (common.len() == *n && ms > *m),
        };
        if better {
            twin = Some((common.len(), ms, f.1.as_str(), common));
        }
    }
    // Names as the viewer last saw them (their rollup's labels).
    let mut keys: Vec<String> = shared.iter().map(|s| s.0.clone()).collect();
    if let Some((_, _, _, common)) = &twin {
        keys.extend(common.iter().take(3).map(|k| (*k).clone()));
    }
    let labels: std::collections::HashMap<String, String> = sqlx::query_as::<_, (String, String)>(
        "SELECT key, label FROM stats_totals WHERE user_id = $1 AND kind = 'artist' AND key = ANY($2)",
    )
    .bind(viewer)
    .bind(&keys)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();
    let label = |k: &str| labels.get(k).cloned().unwrap_or_else(|| k.to_string());
    Ok(Some(api::WrappedTogether {
        ms: own_ms + friends.iter().map(|f| f.2).sum::<i64>(),
        shared_artist: shared.map(|(k, ms)| api::WrappedShared { name: label(&k), ms }),
        twin: twin.map(|(n, _, name, common)| api::WrappedTwin {
            name: name.to_string(),
            overlap: n as i64,
            artists: common.iter().take(3).map(|k| label(k)).collect(),
        }),
        friends: friends.into_iter().map(|f| f.1).collect(),
    }))
}

/// The year home announces (decision 77): in December this year's, in
/// January last year's, when it is open and passes the minimum.
pub async fn banner(pool: &PgPool, user: i64, tz: &str) -> sqlx::Result<Option<i32>> {
    let (ty, tm, _) = today(pool, tz).await?;
    let year = match tm {
        12 => ty,
        1 => ty - 1,
        _ => return Ok(None),
    };
    Ok(years(pool, user, user, tz).await?.contains(&year).then_some(year))
}

/// How many songs "Save as playlist" takes.
pub const PLAYLIST_SONGS: i64 = 50;

/// The playlist "Save as playlist" made for `user`'s `year`, if it still
/// exists (decision 80).
pub async fn saved_playlist(pool: &PgPool, user: i64, year: i32) -> sqlx::Result<Option<i64>> {
    sqlx::query_scalar("SELECT playlist_id FROM wrapped_playlists WHERE user_id = $1 AND year = $2")
        .bind(user)
        .bind(year)
        .fetch_optional(pool)
        .await
}

/// "Save as playlist" (decision 80): a private manual playlist "Top songs
/// {year}" of the year's most played songs that `user` may still play
/// (up to [`PLAYLIST_SONGS`], most played first), made once; again, the
/// same playlist. `None` when the year has no such song.
pub async fn save_playlist(
    pool: &PgPool,
    user: i64,
    libs: &[i64],
    year: i32,
    tz: &str,
) -> Result<Option<i64>, crate::playlists::PlaylistError> {
    if let Some(id) = saved_playlist(pool, user, year).await? {
        return Ok(Some(id));
    }
    let tracks: Vec<i64> = sqlx::query_scalar(&format!(
        "SELECT t.id FROM listens l JOIN tracks t ON t.id = l.track_id AND t.library_id = ANY($4) \
           AND t.missing_since IS NULL \
         WHERE {IN} GROUP BY t.id ORDER BY count(*) DESC, sum(l.played_ms) DESC, t.id LIMIT {PLAYLIST_SONGS}"
    ))
    .bind(user)
    .bind(year)
    .bind(tz)
    .bind(libs)
    .fetch_all(pool)
    .await?;
    if tracks.is_empty() {
        return Ok(None);
    }
    let id = crate::playlists::create(pool, user, &format!("Top songs {year}")).await?;
    crate::playlists::add(pool, user, libs, id, &tracks).await?;
    // Two presses at once: the first one's playlist stays, the second's goes.
    let kept: i64 = sqlx::query_scalar(
        "INSERT INTO wrapped_playlists (user_id, year, playlist_id) VALUES ($1, $2, $3) \
         ON CONFLICT (user_id, year) DO UPDATE SET user_id = EXCLUDED.user_id RETURNING playlist_id",
    )
    .bind(user)
    .bind(year)
    .bind(id)
    .fetch_one(pool)
    .await?;
    if kept != id {
        crate::playlists::delete(pool, user, id).await?;
    }
    Ok(Some(kept))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_year_opens_on_the_first_of_december() {
        assert!(!is_open(2026, (2026, 11)));
        assert!(is_open(2026, (2026, 12)));
        assert!(is_open(2025, (2026, 1)));
        assert!(!is_open(2027, (2026, 12)));
    }

    #[test]
    fn the_pattern_is_where_most_listening_falls() {
        let mut h = vec![0i64; 24];
        h[7] = 10;
        assert_eq!(pattern(&h), "early_bird");
        h[13] = 11;
        assert_eq!(pattern(&h), "daytime");
        h[19] = 12;
        assert_eq!(pattern(&h), "evening");
        // Night owl spans midnight: 23:00 and 02:00 together.
        h[23] = 7;
        h[2] = 6;
        assert_eq!(pattern(&h), "night_owl");
        // A tie goes to the earlier part of the day; nothing at all is early.
        assert_eq!(pattern(&[0; 24]), "early_bird");
        let mut tie = vec![0i64; 24];
        tie[8] = 5;
        tie[20] = 5;
        assert_eq!(pattern(&tie), "early_bird");
    }
}
