//! Smart playlists compiled to SQL (decision 15, phase 3 step 5). One
//! function builds the query from checked rules (`cdrack_core::smart`):
//! every value is a bound parameter, never part of the SQL text. The
//! viewer's plays and likes and readable libraries are used, so a shared
//! smart playlist is personal to whoever opens it.

use cdrack_core::smart::{Cond, Field, Item, Limit, MAX_RESULTS, Op, Rules, Sort};
use sqlx::PgPool;

/// A value the query binds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bind {
    Text(String),
    Int(i64),
}

/// The rules as SQL: a WHERE condition and an ORDER BY, with the values
/// they bind. `$1` is the viewer, `$2` their readable libraries and `$3`
/// the shuffle seed (a bigint); values start at `$4`.
#[derive(Debug, Clone)]
pub struct Compiled {
    pub condition: String,
    pub order: String,
    pub binds: Vec<Bind>,
}

const FIRST: usize = 4;

/// A LIKE pattern for text that matches itself literally.
fn like(s: &str, prefix: bool) -> String {
    let mut out = String::new();
    if !prefix {
        out.push('%');
    }
    for c in s.trim().to_lowercase().chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

struct Builder {
    binds: Vec<Bind>,
}

impl Builder {
    fn bind(&mut self, b: Bind) -> String {
        self.binds.push(b);
        format!("${}", FIRST + self.binds.len() - 1)
    }

    fn int(&mut self, v: &str) -> String {
        let n = v.trim().parse::<i64>().unwrap_or(0);
        self.bind(Bind::Int(n))
    }

    fn cond(&mut self, c: &Cond) -> String {
        let text_col = match c.field {
            Field::Artist => Some("t.artist"),
            Field::AlbumArtist => Some("t.album_artist"),
            Field::Album => Some("t.album"),
            Field::Title => Some("t.title"),
            _ => None,
        };
        if let Some(col) = text_col {
            let v = c.value.trim().to_lowercase();
            let e = format!("lower(coalesce({col}, ''))");
            return match c.op {
                Op::Is => format!("{e} = {}", self.bind(Bind::Text(v))),
                Op::IsNot => format!("{e} <> {}", self.bind(Bind::Text(v))),
                Op::Contains => format!("{e} LIKE {} ESCAPE '\\'", self.bind(Bind::Text(like(&v, false)))),
                Op::NotContains => format!("{e} NOT LIKE {} ESCAPE '\\'", self.bind(Bind::Text(like(&v, false)))),
                _ => format!("{e} LIKE {} ESCAPE '\\'", self.bind(Bind::Text(like(&v, true)))),
            };
        }
        match c.field {
            // `genre_keys` is the genres in lower case (migration 0019).
            // Contains and starts-with read them joined by a character no
            // value holds (`check` refuses control characters), so a
            // pattern never spans two genres.
            Field::Genre => {
                let v = c.value.trim().to_lowercase();
                let joined = "(chr(31) || array_to_string(t.genre_keys, chr(31)))";
                match c.op {
                    Op::Is => format!("t.genre_keys && ARRAY[{}::text]", self.bind(Bind::Text(v))),
                    Op::IsNot => format!("NOT (t.genre_keys && ARRAY[{}::text])", self.bind(Bind::Text(v))),
                    Op::Contains => format!("{joined} LIKE {} ESCAPE '\\'", self.bind(Bind::Text(like(&v, false)))),
                    Op::NotContains => {
                        format!("{joined} NOT LIKE {} ESCAPE '\\'", self.bind(Bind::Text(like(&v, false))))
                    }
                    _ => {
                        let pattern = format!("%\u{1f}{}", like(&v, true));
                        format!("{joined} LIKE {} ESCAPE '\\'", self.bind(Bind::Text(pattern)))
                    }
                }
            }
            Field::Year | Field::Length | Field::Plays => {
                let e = match c.field {
                    Field::Year => "t.year",
                    Field::Length => "(t.duration_ms / 1000)",
                    _ => "coalesce(p.count, 0)",
                };
                match c.op {
                    Op::Is => format!("{e} = {}", self.int(&c.value)),
                    Op::IsNot => format!("{e} IS DISTINCT FROM {}", self.int(&c.value)),
                    Op::Above => format!("{e} > {}", self.int(&c.value)),
                    Op::Below => format!("{e} < {}", self.int(&c.value)),
                    _ => {
                        let (a, b) = (self.int(&c.value), self.int(&c.value2));
                        format!("{e} BETWEEN least({a}, {b}) AND greatest({a}, {b})")
                    }
                }
            }
            Field::Added | Field::LastPlayed => {
                let e = if c.field == Field::Added { "t.created_at" } else { "p.last_played" };
                match c.op {
                    Op::Never => "p.last_played IS NULL".into(),
                    Op::WithinDays => format!("{e} >= now() - make_interval(days => {}::int)", self.int(&c.value)),
                    _ => format!("({e} IS NULL OR {e} < now() - make_interval(days => {}::int))", self.int(&c.value)),
                }
            }
            Field::Decade => {
                let v = self.int(&c.value);
                if c.op == Op::IsNot {
                    format!("(t.year IS NULL OR t.year / 10 * 10 <> {v})")
                } else {
                    format!("t.year / 10 * 10 = {v}")
                }
            }
            Field::Liked => {
                // Two IN lists (hashed once) rather than a probe per track.
                let test = "(t.id IN (SELECT track_id FROM likes WHERE user_id = $1 AND track_id IS NOT NULL) \
                            OR t.album_id IN (SELECT album_id FROM likes WHERE user_id = $1 AND album_id IS NOT NULL))";
                if c.op == Op::IsFalse { format!("NOT {test}") } else { test.into() }
            }
            Field::Format => {
                let v = self.bind(Bind::Text(c.value.trim().to_string()));
                if c.op == Op::IsNot { format!("t.codec IS DISTINCT FROM {v}") } else { format!("t.codec = {v}") }
            }
            _ => "TRUE".into(),
        }
    }
}

fn join(parts: Vec<String>, all: bool) -> String {
    if parts.is_empty() {
        return "TRUE".into();
    }
    format!("({})", parts.join(if all { " AND " } else { " OR " }))
}

/// Compile checked rules (`Rules::check` first).
pub fn compile(rules: &Rules) -> Compiled {
    let mut b = Builder { binds: Vec::new() };
    let parts: Vec<String> = rules
        .items
        .iter()
        .map(|i| match i {
            Item::Cond(c) => b.cond(c),
            Item::Group(g) => {
                let inner = g.conds.iter().map(|c| b.cond(c)).collect();
                join(inner, g.all)
            }
        })
        .collect();
    let order = match rules.sort {
        Sort::Random => "hashint8extended(t.id, $3), t.id",
        Sort::AddedNewest => "t.created_at DESC, t.id",
        Sort::AddedOldest => "t.created_at, t.id",
        Sort::MostPlayed => "coalesce(p.count, 0) DESC, p.last_played DESC NULLS LAST, t.id",
        Sort::RecentlyPlayed => "p.last_played DESC NULLS LAST, t.id",
        Sort::LongestUnplayed => "p.last_played NULLS FIRST, t.id",
        Sort::Title => "lower(t.title), t.id",
        Sort::Artist => "lower(t.artist), t.album_id, t.album_disc, t.album_position",
        Sort::Year => "t.year NULLS LAST, t.album_id, t.album_disc, t.album_position",
    };
    Compiled { condition: join(parts, rules.all), order: order.into(), binds: b.binds }
}

/// The SQL that picks a smart playlist's tracks and their lengths, in
/// order: a plain ORDER BY with a LIMIT, which Postgres answers with a
/// top-N sort rather than ordering every match.
pub fn select_sql(c: &Compiled, limit: Option<Limit>) -> String {
    let cap = match limit {
        Some(Limit::Tracks(n)) => n.min(MAX_RESULTS),
        _ => MAX_RESULTS,
    };
    format!(
        "SELECT t.id, t.duration_ms FROM tracks t LEFT JOIN plays p ON p.track_id = t.id AND p.user_id = $1 \
         WHERE t.library_id = ANY($2) AND t.missing_since IS NULL AND {w} ORDER BY {o} LIMIT {cap}",
        o = c.order,
        w = c.condition,
    )
}

/// A minutes limit: songs while the time before each is under it (so the
/// last may run over, as a mix does).
pub fn within(rows: Vec<(i64, Option<i64>)>, limit: Option<Limit>) -> Vec<i64> {
    let Some(Limit::Minutes(m)) = limit else {
        return rows.into_iter().map(|(id, _)| id).collect();
    };
    let budget = i64::from(m) * 60_000;
    let mut used = 0;
    let mut out = Vec::new();
    for (id, ms) in rows {
        if used >= budget {
            break;
        }
        used += ms.unwrap_or(0);
        out.push(id);
    }
    out
}

/// A shuffle seed: the same order all day, a new one the next, and
/// different per playlist.
pub fn seed(playlist: i64) -> i64 {
    let day = chrono_day();
    playlist.wrapping_mul(1_000_003).wrapping_add(day)
}

fn chrono_day() -> i64 {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    (secs / 86_400) as i64
}

/// The tracks a smart playlist holds for this viewer, in order.
pub async fn tracks(pool: &PgPool, user: i64, libs: &[i64], rules: &Rules, seed: i64) -> sqlx::Result<Vec<i64>> {
    let c = compile(rules);
    let sql = select_sql(&c, rules.limit);
    let mut q = sqlx::query_as::<_, (i64, Option<i64>)>(&sql).bind(user).bind(libs).bind(seed);
    for b in &c.binds {
        q = match b {
            Bind::Text(s) => q.bind(s.as_str()),
            Bind::Int(n) => q.bind(*n),
        };
    }
    Ok(within(q.fetch_all(pool).await?, rules.limit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cdrack_core::smart::Group;

    fn cond(field: Field, op: Op, v: &str) -> Item {
        Item::Cond(Cond { field, op, value: v.into(), value2: String::new() })
    }

    #[test]
    fn values_are_bound_never_spliced() {
        let r = Rules {
            all: true,
            items: vec![
                cond(Field::Title, Op::Contains, "50% off'; DROP TABLE tracks; --"),
                Item::Group(Group {
                    all: false,
                    conds: vec![
                        Cond { field: Field::Genre, op: Op::Is, value: "Rock".into(), value2: String::new() },
                        Cond { field: Field::Year, op: Op::Between, value: "1999".into(), value2: "1990".into() },
                    ],
                }),
            ],
            sort: Sort::MostPlayed,
            limit: Some(Limit::Minutes(60)),
        };
        let c = compile(&r);
        assert!(!c.condition.contains("DROP") && !c.condition.contains("Rock"), "{}", c.condition);
        assert_eq!(
            c.binds,
            [
                Bind::Text("%50\\% off'; drop table tracks; --%".into()),
                Bind::Text("rock".into()),
                Bind::Int(1999),
                Bind::Int(1990),
            ]
        );
        assert!(c.condition.contains(" OR ") && c.condition.contains("$4") && c.condition.contains("$7"));
        assert!(select_sql(&c, r.limit).ends_with("LIMIT 1000"));
        assert!(select_sql(&c, Some(Limit::Tracks(5))).ends_with("LIMIT 5"));
        // An hour: 25 + 25 is under it, so the third song still starts.
        let rows = vec![(1, Some(25 * 60_000)), (2, Some(25 * 60_000)), (3, Some(25 * 60_000)), (4, None)];
        assert_eq!(within(rows.clone(), r.limit), [1, 2, 3]);
        assert_eq!(within(rows, None), [1, 2, 3, 4]);
    }
}
