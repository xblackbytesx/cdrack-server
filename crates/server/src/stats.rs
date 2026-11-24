//! The stats dashboard (decision 14, phase 3 step 7): aggregates over one
//! person's listen log for a period, in the server's time zone
//! (`CDRACK_TIMEZONE`, one household in one place). Every number comes
//! from the log's snapshots (decision 45), so a retag or a purge does not
//! rewrite the past; covers and links only for albums the viewer may read.

use sqlx::PgPool;

/// The periods offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Period {
    /// The last 7 days (today and six before).
    Week,
    /// The last 4 weeks.
    Month,
    /// The last 12 months (this month and eleven before).
    Year,
    /// A calendar year.
    Calendar(i32),
    All,
}

impl Period {
    pub fn parse(s: &str) -> Option<Period> {
        match s {
            "7d" => Some(Period::Week),
            "4w" => Some(Period::Month),
            "12m" => Some(Period::Year),
            "all" => Some(Period::All),
            _ => s
                .strip_prefix('y')
                .and_then(|y| y.parse().ok())
                .filter(|y| (2000..=2999).contains(y))
                .map(Period::Calendar),
        }
    }

    pub fn key(self) -> String {
        match self {
            Period::Week => "7d".into(),
            Period::Month => "4w".into(),
            Period::Year => "12m".into(),
            Period::Calendar(y) => format!("y{y}"),
            Period::All => "all".into(),
        }
    }

    pub fn label(self) -> String {
        match self {
            Period::Week => "Last 7 days".into(),
            Period::Month => "Last 4 weeks".into(),
            Period::Year => "Last 12 months".into(),
            Period::Calendar(y) => y.to_string(),
            Period::All => "All time".into(),
        }
    }
}

/// Rank tops by plays or by time heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    Plays,
    Time,
}

impl By {
    fn order(self) -> &'static str {
        match self {
            By::Plays => "plays DESC, ms DESC",
            By::Time => "ms DESC, plays DESC",
        }
    }
}

/// Who may open a person's dashboard.
pub const SCOPES: [&str; 3] = ["private", "friends", "everyone"];

pub async fn set_scope(pool: &PgPool, user: i64, scope: &str) -> sqlx::Result<bool> {
    if !SCOPES.contains(&scope) {
        return Ok(false);
    }
    sqlx::query("UPDATE users SET stats_scope = $2 WHERE id = $1").bind(user).bind(scope).execute(pool).await?;
    Ok(true)
}

/// Whether `viewer` may open `owner`'s dashboard (never public; decision 14).
pub async fn can_view(pool: &PgPool, viewer: i64, owner: i64) -> sqlx::Result<bool> {
    if viewer == owner {
        return Ok(true);
    }
    let scope: Option<String> = sqlx::query_scalar("SELECT stats_scope FROM users WHERE id = $1 AND NOT disabled")
        .bind(owner)
        .fetch_optional(pool)
        .await?;
    Ok(match scope.as_deref() {
        Some("everyone") => true,
        Some("friends") => crate::friends::are_friends(pool, viewer, owner).await?,
        _ => false,
    })
}

#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct Totals {
    pub listens: i64,
    pub ms: i64,
    pub artists: i64,
    pub songs: i64,
    pub days: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Bucket {
    /// Short, under the chart and in tooltips.
    pub label: String,
    /// Long, in the table view.
    pub full: String,
    pub ms: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct TopArtist {
    pub artist: String,
    pub plays: i64,
    pub ms: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct TopAlbum {
    pub album: String,
    pub artist: Option<String>,
    /// Set when the viewer may read it: a link and a cover.
    pub album_id: Option<i64>,
    pub cover: Option<String>,
    pub plays: i64,
    pub ms: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct TopTrack {
    pub title: String,
    pub artist: Option<String>,
    /// Set when the viewer may play it.
    pub track_id: Option<i64>,
    pub plays: i64,
    pub ms: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Finished {
    pub album: String,
    pub artist: Option<String>,
    pub album_id: Option<i64>,
    pub cover: Option<String>,
    pub times: i64,
}

#[derive(Debug, Clone, Default)]
pub struct New {
    pub artists: i64,
    pub songs: i64,
    /// The new artists played most this period.
    pub top: Vec<TopArtist>,
}

#[derive(Debug, Clone)]
pub struct Dashboard {
    pub totals: Totals,
    /// `day` or `month` or `year`: what a bucket is.
    pub unit: &'static str,
    pub buckets: Vec<Bucket>,
    /// Time heard per weekday (0 = Monday) and hour.
    pub heat: [[i64; 24]; 7],
    pub artists: Vec<TopArtist>,
    pub albums: Vec<TopAlbum>,
    pub tracks: Vec<TopTrack>,
    /// None for all time (everything is new).
    pub new: Option<New>,
    pub finished: Vec<Finished>,
    /// Calendar years with listens, newest first (the period choices).
    pub years: Vec<i32>,
}

/// The period's bounds on the time zone's day boundaries, in microseconds
/// since 1970 (exact both ways; queries turn them back with `at!`).
async fn bounds(pool: &PgPool, user: i64, period: Period, tz: &str) -> sqlx::Result<(i64, i64)> {
    let local_day = "date_trunc('day', now() AT TIME ZONE $2)";
    let sql = match period {
        Period::Week => format!("SELECT ({local_day} - interval '6 days') AT TIME ZONE $2, now()"),
        Period::Month => format!("SELECT ({local_day} - interval '27 days') AT TIME ZONE $2, now()"),
        Period::Year => {
            "SELECT (date_trunc('month', now() AT TIME ZONE $2) - interval '11 months') AT TIME ZONE $2, now()".into()
        }
        Period::Calendar(_) => {
            "SELECT make_timestamptz($3, 1, 1, 0, 0, 0, $2), make_timestamptz($3 + 1, 1, 1, 0, 0, 0, $2)".into()
        }
        Period::All => "SELECT coalesce(min(started_at), now()), now() + interval '1 second' FROM listens \
                        WHERE user_id = $1"
            .into(),
    };
    let year = if let Period::Calendar(y) = period { y } else { 0 };
    let sql = format!(
        "SELECT (extract(epoch FROM f) * 1000000)::bigint, (extract(epoch FROM t) * 1000000)::bigint FROM ({sql}) AS b(f, t)"
    );
    sqlx::query_as(&sql).bind(user).bind(tz).bind(year).fetch_one(pool).await
}

/// A bound (microseconds) back as a timestamp, exactly.
macro_rules! at {
    ($n:literal) => {
        concat!("('epoch'::timestamptz + ", $n, " * interval '1 microsecond')")
    };
}
const FROM: &str = at!("$2");
const TO: &str = at!("$3");
const IN: &str = concat!("l.user_id = $1 AND l.started_at >= ", at!("$2"), " AND l.started_at < ", at!("$3"));

/// Make the local-time rollups match `tz` (migration 0022's
/// `stats_use_timezone`): a no-op unless `CDRACK_TIMEZONE` changed, then
/// one rebuild. Called at start and before each dashboard.
pub async fn use_timezone(pool: &PgPool, tz: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT stats_use_timezone($1)").bind(tz).fetch_one(pool).await
}

/// The period's first and last local day, for the day rollups.
const DAYS_IN: &str = concat!(
    "d.user_id = $1 AND d.day >= (",
    at!("$2"),
    " AT TIME ZONE $4)::date AND d.day <= ((",
    at!("$3"),
    " - interval '1 microsecond') AT TIME ZONE $4)::date"
);

/// Everything the dashboard shows, the queries run side by side. All time
/// reads the rollups (migration 0022); shorter periods read the log
/// through its covering index, labels from the rollups.
pub async fn dashboard(
    pool: &PgPool,
    user: i64,
    viewer_libs: &[i64],
    period: Period,
    by: By,
    tz: &str,
) -> sqlx::Result<Dashboard> {
    use_timezone(pool, tz).await?;
    let (from, to) = bounds(pool, user, period, tz).await?;
    let all = period == Period::All;
    let unit = match period {
        Period::Week | Period::Month => "day",
        Period::Year | Period::Calendar(_) => "month",
        Period::All => {
            let months = (to - from) / 1_000_000 / 86_400 / 30;
            if months <= 60 { "month" } else { "year" }
        }
    };
    let (short, long) = match unit {
        "day" => ("Dy DD", "Dy DD Mon YYYY"),
        "month" => ("Mon", "Month YYYY"),
        _ => ("YYYY", "YYYY"),
    };
    let order = by.order();

    let totals = async {
        let (listens, ms, days): (i64, i64, i64) = sqlx::query_as(&format!(
            "SELECT coalesce(sum(d.plays), 0)::bigint, coalesce(sum(d.ms), 0)::bigint, count(*) FROM stats_days d \
             WHERE {DAYS_IN}"
        ))
        .bind(user)
        .bind(from)
        .bind(to)
        .bind(tz)
        .fetch_one(pool)
        .await?;
        let (artists, songs): (i64, i64) = if all {
            sqlx::query_as(
                "SELECT count(*) FILTER (WHERE kind = 'artist'), count(*) FILTER (WHERE kind = 'song') \
                 FROM listen_firsts WHERE user_id = $1",
            )
            .bind(user)
            .fetch_one(pool)
            .await?
        } else {
            sqlx::query_as(&format!(
                "SELECT count(DISTINCT l.artist_key), count(DISTINCT l.song_key) FROM listens l WHERE {IN}"
            ))
            .bind(user)
            .bind(from)
            .bind(to)
            .fetch_one(pool)
            .await?
        };
        Ok::<_, sqlx::Error>(Totals { listens, ms, artists, songs, days })
    };

    let buckets = async {
        sqlx::query_as::<_, Bucket>(&format!(
            "WITH b AS (SELECT generate_series(date_trunc($5, {FROM} AT TIME ZONE $4), \
                 date_trunc($5, ({TO} - interval '1 microsecond') AT TIME ZONE $4), ('1 ' || $5)::interval) AS start), \
               s AS (SELECT date_trunc($5, d.day::timestamp) AS start, sum(d.ms)::bigint AS ms FROM stats_days d \
                 WHERE {DAYS_IN} GROUP BY 1) \
             SELECT trim(to_char(b.start, $6)) AS label, trim(regexp_replace(to_char(b.start, $7), '\\s+', ' ', 'g')) AS full, \
               coalesce(s.ms, 0)::bigint AS ms FROM b LEFT JOIN s USING (start) ORDER BY b.start"
        ))
        .bind(user)
        .bind(from)
        .bind(to)
        .bind(tz)
        .bind(unit)
        .bind(short)
        .bind(long)
        .fetch_all(pool)
        .await
    };

    let heat = async {
        if all {
            sqlx::query_as::<_, (i32, i32, i64)>("SELECT dow::int, hour::int, ms FROM stats_hours WHERE user_id = $1")
                .bind(user)
                .bind(from)
                .bind(to)
                .fetch_all(pool)
                .await
        } else {
            sqlx::query_as::<_, (i32, i32, i64)>(&format!(
                "SELECT extract(isodow FROM l.local_at)::int, extract(hour FROM l.local_at)::int, sum(l.played_ms)::bigint \
                 FROM listens l WHERE {IN} GROUP BY 1, 2"
            ))
            .bind(user)
            .bind(from)
            .bind(to)
            .fetch_all(pool)
            .await
        }
    };

    // The keys that lead the period: the rollup itself for all time, the
    // log grouped by key otherwise; labels from the rollup either way.
    let ranked = |kind: &'static str, key: &'static str| {
        if all {
            format!(
                "SELECT s.key, s.plays::bigint AS plays, s.ms FROM stats_totals s \
                 WHERE s.user_id = $1 AND s.kind = '{kind}' \
                 ORDER BY {order}, s.key LIMIT 10"
            )
        } else {
            format!(
                "SELECT l.{key} AS key, count(*) AS plays, sum(l.played_ms)::bigint AS ms FROM listens l \
                 WHERE {IN} AND l.{key} IS NOT NULL GROUP BY l.{key} ORDER BY {order}, 1 LIMIT 10"
            )
        }
    };

    let artists_sql = format!(
        "SELECT s.label AS artist, r.plays, r.ms FROM ({}) r \
         JOIN stats_totals s ON s.user_id = $1 AND s.kind = 'artist' AND s.key = r.key ORDER BY {order}, s.label",
        ranked("artist", "artist_key")
    );
    let artists =
        async { sqlx::query_as::<_, TopArtist>(&artists_sql).bind(user).bind(from).bind(to).fetch_all(pool).await };

    let albums_sql = format!(
        "SELECT s.label AS album, s.sub AS artist, a.id AS album_id, c.hash AS cover, r.plays, r.ms FROM ({}) r \
         JOIN stats_totals s ON s.user_id = $1 AND s.kind = 'album' AND s.key = r.key \
         LEFT JOIN albums a ON a.id = s.ref AND a.library_id = ANY($4) LEFT JOIN covers c ON c.id = a.cover_id \
         ORDER BY {order}, s.label",
        ranked("album", "album_key")
    );
    let albums = async {
        sqlx::query_as::<_, TopAlbum>(&albums_sql)
            .bind(user)
            .bind(from)
            .bind(to)
            .bind(viewer_libs)
            .fetch_all(pool)
            .await
    };

    let tracks_sql = format!(
        "SELECT s.label AS title, s.sub AS artist, t.id AS track_id, r.plays, r.ms FROM ({}) r \
         JOIN stats_totals s ON s.user_id = $1 AND s.kind = 'song' AND s.key = r.key \
         LEFT JOIN tracks t ON t.id = s.ref AND t.library_id = ANY($4) AND t.missing_since IS NULL \
         ORDER BY {order}, s.label",
        ranked("song", "song_key")
    );
    let tracks = async {
        sqlx::query_as::<_, TopTrack>(&tracks_sql)
            .bind(user)
            .bind(from)
            .bind(to)
            .bind(viewer_libs)
            .fetch_all(pool)
            .await
    };

    let new = async {
        if all {
            return Ok(None);
        }
        // First heard: `listen_firsts`, kept by a trigger (migration 0022).
        let (artists, songs): (i64, i64) = sqlx::query_as(&format!(
            "SELECT count(*) FILTER (WHERE kind = 'artist'), count(*) FILTER (WHERE kind = 'song') \
             FROM listen_firsts WHERE user_id = $1 AND kind IN ('artist', 'song') \
               AND first_at >= {FROM} AND first_at < {TO}"
        ))
        .bind(user)
        .bind(from)
        .bind(to)
        .fetch_one(pool)
        .await?;
        let top: Vec<TopArtist> = sqlx::query_as(&format!(
            "WITH f AS (SELECT key FROM listen_firsts WHERE user_id = $1 AND kind = 'artist' \
               AND first_at >= {FROM} AND first_at < {TO}), \
             r AS (SELECT l.artist_key AS key, count(*) AS plays, sum(l.played_ms)::bigint AS ms \
               FROM listens l JOIN f ON f.key = l.artist_key WHERE {IN} GROUP BY 1) \
             SELECT s.label AS artist, r.plays, r.ms FROM r \
             JOIN stats_totals s ON s.user_id = $1 AND s.kind = 'artist' AND s.key = r.key \
             ORDER BY r.plays DESC, r.ms DESC, s.label LIMIT 5"
        ))
        .bind(user)
        .bind(from)
        .bind(to)
        .fetch_all(pool)
        .await?;
        Ok::<_, sqlx::Error>(Some(New { artists, songs, top }))
    };

    // Front to back: the listen that completed a run through an album is
    // marked when it arrives (migration 0022); a run counts in the period
    // it ended in.
    let finished = async {
        sqlx::query_as::<_, Finished>(&format!(
            "WITH d AS (SELECT l.album_id, count(*) AS times, max(l.started_at) AS at FROM listens l \
               WHERE {IN} AND l.album_done GROUP BY l.album_id) \
             SELECT a.title AS album, a.artist_name AS artist, \
               CASE WHEN a.library_id = ANY($4) THEN a.id END AS album_id, \
               CASE WHEN a.library_id = ANY($4) THEN c.hash END AS cover, d.times \
             FROM d JOIN albums a ON a.id = d.album_id LEFT JOIN covers c ON c.id = a.cover_id \
             ORDER BY d.times DESC, d.at DESC LIMIT 10"
        ))
        .bind(user)
        .bind(from)
        .bind(to)
        .bind(viewer_libs)
        .fetch_all(pool)
        .await
    };

    // Every year from the first listen to the last (two index lookups, not
    // a pass over the log; a year without listens shows as empty).
    let years = async {
        let span: (Option<i32>, Option<i32>) = sqlx::query_as(
            "SELECT extract(year FROM (SELECT min(started_at) FROM listens WHERE user_id = $1) AT TIME ZONE $2)::int, \
               extract(year FROM (SELECT max(started_at) FROM listens WHERE user_id = $1) AT TIME ZONE $2)::int",
        )
        .bind(user)
        .bind(tz)
        .fetch_one(pool)
        .await?;
        Ok::<_, sqlx::Error>(match span {
            (Some(a), Some(b)) => (a..=b).rev().collect::<Vec<i32>>(),
            _ => Vec::new(),
        })
    };

    let (totals, buckets, heat_rows, artists, albums, tracks, new, finished, years) =
        tokio::try_join!(totals, buckets, heat, artists, albums, tracks, new, finished, years)?;
    let mut heat = [[0i64; 24]; 7];
    for (dow, hour, ms) in heat_rows {
        if (1..=7).contains(&dow) && (0..24).contains(&hour) {
            heat[(dow - 1) as usize][hour as usize] = ms;
        }
    }
    Ok(Dashboard { totals, unit, buckets, heat, artists, albums, tracks, new, finished, years })
}

/// Time heard, rounded to minutes ("3 h 5 min", "40 min").
pub fn hours(ms: i64) -> String {
    let m = (ms.max(0) + 30_000) / 60_000;
    match (m / 60, m % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// 12345 as "12,345".
pub fn thousands(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// The chart's top: a round time at or above the tallest bar.
pub fn nice_max_ms(max: i64) -> i64 {
    const MINUTES: [i64; 16] = [5, 10, 15, 30, 60, 120, 180, 240, 300, 600, 900, 1200, 1800, 3000, 6000, 12_000];
    let m = (max.max(1) + 59_999) / 60_000;
    let pick = MINUTES.iter().copied().find(|x| *x >= m).unwrap_or_else(|| (m + 5999) / 6000 * 6000);
    pick * 60_000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periods_round_trip() {
        for p in [Period::Week, Period::Month, Period::Year, Period::Calendar(2025), Period::All] {
            assert_eq!(Period::parse(&p.key()), Some(p));
        }
        assert_eq!(Period::parse("y99"), None);
        assert_eq!(Period::parse("1d"), None);
    }

    #[test]
    fn times_read_plainly() {
        assert_eq!(hours(0), "0 min");
        assert_eq!(hours(40 * 60_000), "40 min");
        assert_eq!(hours(3 * 3_600_000), "3 h");
        assert_eq!(hours(3 * 3_600_000 + 5 * 60_000 + 20_000), "3 h 5 min");
        assert_eq!(nice_max_ms(50 * 60_000), 60 * 60_000);
        assert_eq!(nice_max_ms(61 * 60_000), 120 * 60_000);
        assert_eq!(nice_max_ms(0), 5 * 60_000);
    }
}
