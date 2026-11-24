//! Wrapped on the web (phase 5 step 2, decisions 74 to 80): one page of
//! cards for a person's year. Without JavaScript (and at `?all`) the cards
//! stack as a plain page; `app.js` turns them into the full-screen story.
//! Charts are SVG made here, as the dashboard's (decision 49): sizes are
//! SVG attributes, never inline styles (the CSP).

use askama::Template;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::response::{IntoResponse, Redirect, Response};
use cdrack_core::api;

use super::session::WebUser;
use super::{Nav, error_page, internal, render};
use crate::stats::{hours, thousands};
use crate::{AppState, libraries, wrapped};

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/// `2025-06-10` as "June 10"; anything else as it came.
pub fn day(iso: &str) -> String {
    match parse(iso) {
        Some((_, m, d)) => format!("{} {d}", MONTHS[m as usize - 1]),
        None => iso.to_string(),
    }
}

/// `2025-06-10` as "Tuesday, June 10".
pub fn weekday_day(iso: &str) -> String {
    match parse(iso) {
        Some((y, m, d)) => format!("{}, {}", WEEKDAYS[weekday(y, m, d)], day(iso)),
        None => iso.to_string(),
    }
}

fn parse(iso: &str) -> Option<(i32, u32, u32)> {
    let mut p = iso.splitn(3, '-');
    let y = p.next()?.parse().ok()?;
    let m: u32 = p.next()?.parse().ok()?;
    let d: u32 = p.next()?.parse().ok()?;
    ((1..=12).contains(&m) && (1..=31).contains(&d)).then_some((y, m, d))
}

/// 0 = Sunday (Sakamoto's method).
fn weekday(y: i32, m: u32, d: u32) -> usize {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    (y + y / 4 - y / 100 + y / 400 + T[m as usize - 1] + d as i32).rem_euclid(7) as usize
}

fn share(part: i64, whole: i64) -> i64 {
    if whole <= 0 { 0 } else { ((part as f64 / whole as f64) * 100.0).round() as i64 }
}

fn plural(n: i64, one: &str, many: &str) -> String {
    format!("{} {}", thousands(n), if n == 1 { one } else { many })
}

/// The pattern's name and what it means (decision 75).
fn pattern(key: &str) -> (&'static str, &'static str) {
    match key {
        "daytime" => ("Daytime listener", "Most of your listening falls between 11:00 and 17:00."),
        "evening" => ("Evening listener", "Most of your listening falls between 17:00 and 22:00."),
        "night_owl" => ("Night owl", "Most of your listening falls after 22:00 and before 5:00."),
        _ => ("Early bird", "Most of your listening falls between 5:00 and 11:00."),
    }
}

/// One hour of the clock: an annular wedge from the inner ring outward.
pub struct Wedge {
    pub path: String,
    pub title: String,
}

/// The clock (decision 75): 24 wedges around a ring, midnight at the top,
/// each as long as the time heard in that hour (the busiest reaching the
/// edge). One series, so no legend; the peak is named in the caption.
pub struct Clock {
    pub wedges: Vec<Wedge>,
    pub peak: String,
    pub rows: Vec<(String, String)>,
}

const CX: f64 = 120.0;
const R0: f64 = 40.0;
const R1: f64 = 104.0;

fn clock(hours_ms: &[i64]) -> Clock {
    let max = hours_ms.iter().copied().max().unwrap_or(0).max(1);
    let pt = |r: f64, deg: f64| {
        let a = (deg - 90.0).to_radians();
        (CX + r * a.cos(), CX + r * a.sin())
    };
    let wedges = hours_ms
        .iter()
        .enumerate()
        .filter(|(_, ms)| **ms > 0)
        .map(|(h, ms)| {
            // 15 degrees an hour, 1 degree of air on each side (the gap).
            let (a0, a1) = (h as f64 * 15.0 + 1.0, (h + 1) as f64 * 15.0 - 1.0);
            let r = R0 + (R1 - R0) * (*ms as f64 / max as f64).max(0.04);
            let (x0, y0) = pt(r, a0);
            let (x1, y1) = pt(r, a1);
            let (x2, y2) = pt(R0, a1);
            let (x3, y3) = pt(R0, a0);
            Wedge {
                path: format!(
                    "M{x0:.1},{y0:.1} A{r:.1},{r:.1} 0 0 1 {x1:.1},{y1:.1} L{x2:.1},{y2:.1} \
                     A{R0},{R0} 0 0 0 {x3:.1},{y3:.1} Z"
                ),
                title: format!("{h}:00 to {}:00: {}", (h + 1) % 24, hours(*ms)),
            }
        })
        .collect();
    let peak = hours_ms
        .iter()
        .enumerate()
        .filter(|(_, ms)| **ms > 0)
        .max_by_key(|(h, ms)| (**ms, std::cmp::Reverse(*h)))
        .map(|(h, ms)| format!("Most at {h}:00 to {}:00 ({}).", (h + 1) % 24, hours(*ms)))
        .unwrap_or_default();
    let rows = hours_ms.iter().enumerate().map(|(h, ms)| (format!("{h}:00"), hours(*ms))).collect();
    Clock { wedges, peak, rows }
}

/// A row of a meter list: the name, its share as text, the bar's length
/// out of 100.
pub struct Meter {
    pub name: String,
    pub share: String,
    pub width: f64,
    pub title: String,
}

/// A part of the thin segmented bar (web against phone).
pub struct Segment {
    pub class: &'static str,
    pub name: &'static str,
    pub x: f64,
    pub width: f64,
    pub share: i64,
    pub detail: String,
}

/// Names in a sentence: "you and Sam", "you, Sam, and Eve".
pub fn and_list(names: &[String]) -> String {
    match names.len() {
        0 => String::new(),
        1 => names[0].clone(),
        2 => format!("{} and {}", names[0], names[1]),
        n => format!("{}, and {}", names[..n - 1].join(", "), names[n - 1]),
    }
}

/// The Together card's sentences (decision 78).
pub struct Together {
    pub who: String,
    pub time: String,
    pub shared: Option<String>,
    pub twin: Option<(String, String)>,
}

fn together(t: &api::WrappedTogether) -> Together {
    let mut names = vec!["you".to_string()];
    names.extend(t.friends.iter().cloned());
    let all = if t.friends.len() == 1 { "both" } else { "all" };
    Together {
        who: and_list(&names),
        time: hours(t.ms),
        shared: t
            .shared_artist
            .as_ref()
            .map(|s| format!("The artist you {all} played: {}, {} together.", s.name, hours(s.ms))),
        twin: t.twin.as_ref().map(|tw| {
            let what = if tw.overlap == 1 {
                "1 of your top artists".to_string()
            } else {
                format!("{} of your top artists", tw.overlap)
            };
            (tw.name.clone(), format!("You share {what}, among them {}.", and_list(&tw.artists)))
        }),
    }
}

pub struct TopRow {
    pub name: String,
    pub sub: Option<String>,
    pub figure: String,
    pub track_id: Option<i64>,
    pub album_id: Option<i64>,
    pub cover: Option<String>,
}

/// The song on repeat: title, artist, date, plays, playable id.
pub type Repeat = (String, Option<String>, String, i64, Option<i64>);

pub struct Days {
    /// Date, time heard, listens.
    pub biggest: Option<(String, String, String)>,
    /// Days, from and to.
    pub streak: Option<(i64, String)>,
    pub repeat: Option<Repeat>,
}

#[derive(Template)]
#[template(path = "wrapped.html")]
struct WrappedPage {
    nav: Option<Nav>,
    w: api::Wrapped,
    /// Your own (the save button, "your" in the text).
    mine: bool,
    /// The story (cards one at a time) or the plain page (`?all`).
    story: bool,
    base: String,
    stats: String,
    minutes: i64,
    time: String,
    through: String,
    artists: Vec<TopRow>,
    songs: Vec<TopRow>,
    albums: Vec<TopRow>,
    top_artist_share: i64,
    genres: Vec<Meter>,
    new_artists: Vec<TopRow>,
    clock: Clock,
    pattern_name: &'static str,
    pattern_text: &'static str,
    days: Option<Days>,
    front_top: Option<TopRow>,
    segments: Vec<Segment>,
    compare: Option<String>,
    play_all: String,
    saved: Option<i64>,
    together: Option<Together>,
}

impl WrappedPage {
    /// The i-th card's accent: the top albums' colors in turn.
    fn accent(&self, i: usize) -> String {
        if self.w.accents.is_empty() { String::new() } else { self.w.accents[i % self.w.accents.len()].clone() }
    }
    fn whose(&self) -> &str {
        if self.mine { "your" } else { "their" }
    }
    fn number(&self, n: &i64) -> String {
        thousands(*n)
    }
    /// "Once", "Twice", "5 times" (a sentence's start).
    fn times(&self, n: &i64) -> String {
        match n {
            1 => "Once".into(),
            2 => "Twice".into(),
            n => format!("{} times", thousands(*n)),
        }
    }
}

#[derive(Template)]
#[template(path = "wrapped_note.html")]
struct NotePage {
    nav: Option<Nav>,
    title: String,
    message: String,
    stats: String,
}

fn rows_artists(v: &[api::WrappedArtist]) -> Vec<TopRow> {
    v.iter()
        .map(|a| TopRow {
            name: a.name.clone(),
            sub: None,
            figure: hours(a.ms),
            track_id: None,
            album_id: None,
            cover: None,
        })
        .collect()
}

fn page(
    w: api::Wrapped,
    mine: bool,
    story: bool,
    (base, stats): (String, String),
    saved: Option<i64>,
    nav: Option<Nav>,
) -> WrappedPage {
    let total = w.totals.ms;
    let genres = w
        .genres
        .iter()
        .map(|g| {
            let s = share(g.ms, total);
            Meter {
                name: g.name.clone(),
                share: format!("{s}%"),
                width: (g.ms as f64 / total.max(1) as f64 * 100.0).clamp(1.0, 100.0),
                title: format!("{}: {} ({s}% of the year)", g.name, hours(g.ms)),
            }
        })
        .collect();
    // Web and phone, when both were used: a thin bar of two parts.
    let source_total: i64 = w.sources.iter().map(|s| s.ms).sum();
    let mut x = 0.0;
    let segments = if w.sources.len() > 1 {
        w.sources
            .iter()
            .map(|s| {
                let width = s.ms as f64 / source_total.max(1) as f64 * 100.0;
                let (class, name) = if s.source == "android" { ("seg-phone", "Phone") } else { ("seg-web", "Web") };
                let seg = Segment {
                    class,
                    name,
                    x,
                    width,
                    share: share(s.ms, source_total),
                    detail: format!("{} ({})", hours(s.ms), plural(s.plays, "listen", "listens")),
                };
                x += width;
                seg
            })
            .collect()
    } else {
        Vec::new()
    };
    let days = {
        let biggest =
            w.biggest_day.as_ref().map(|d| (weekday_day(&d.date), hours(d.ms), plural(d.plays, "listen", "listens")));
        let streak = w.streak.as_ref().map(|s| (s.days, format!("{} to {}", day(&s.from), day(&s.to))));
        let repeat =
            w.on_repeat.as_ref().map(|r| (r.title.clone(), r.artist.clone(), day(&r.date), r.plays, r.track_id));
        (biggest.is_some() || streak.is_some() || repeat.is_some()).then_some(Days { biggest, streak, repeat })
    };
    let front_top = w.front_to_back.top.as_ref().map(|a| TopRow {
        name: a.title.clone(),
        sub: a.artist.clone(),
        figure: if w.front_to_back.top_times == 1 {
            "once".into()
        } else {
            format!("{} times", w.front_to_back.top_times)
        },
        track_id: None,
        album_id: a.album_id,
        cover: a.cover.clone(),
    });
    let compare = w.last_year.as_ref().map(|l| {
        let change = if l.ms > 0 { ((total as f64 / l.ms as f64 - 1.0) * 100.0).round() as i64 } else { 0 };
        let time = match change {
            0 => format!("About as much listening as in {} ({}).", w.year - 1, hours(l.ms)),
            c if c > 0 => format!("{c}% more listening than in {} ({}).", w.year - 1, hours(l.ms)),
            c => format!("{}% less listening than in {} ({}).", -c, w.year - 1, hours(l.ms)),
        };
        format!(
            "{time} {} new to you, against {} the year before.",
            plural(w.new_artists.count, "artist", "artists"),
            thousands(l.new_artists)
        )
    });
    let (pattern_name, pattern_text) = pattern(&w.pattern);
    WrappedPage {
        nav,
        mine,
        story,
        base,
        stats,
        minutes: total / 60_000,
        time: hours(total),
        through: if w.complete { String::new() } else { day(&w.through) },
        top_artist_share: w.top_artists.first().map(|a| share(a.ms, total)).unwrap_or(0),
        artists: rows_artists(&w.top_artists),
        songs: w
            .top_songs
            .iter()
            .map(|s| TopRow {
                name: s.title.clone(),
                sub: s.artist.clone(),
                figure: plural(s.plays, "play", "plays"),
                track_id: s.track_id,
                album_id: None,
                cover: None,
            })
            .collect(),
        albums: w
            .top_albums
            .iter()
            .map(|a| TopRow {
                name: a.title.clone(),
                sub: a.artist.clone(),
                figure: hours(a.ms),
                track_id: None,
                album_id: a.album_id,
                cover: a.cover.clone(),
            })
            .collect(),
        genres,
        new_artists: rows_artists(&w.new_artists.top),
        clock: clock(&w.hours),
        pattern_name,
        pattern_text,
        days,
        front_top,
        segments,
        compare,
        play_all: w.top_songs.iter().filter_map(|s| s.track_id).map(|i| i.to_string()).collect::<Vec<_>>().join(","),
        saved,
        together: w.together.as_ref().map(together),
        w,
    }
}

/// `?all` anywhere in the query: the plain page.
fn plain(q: &Option<String>) -> bool {
    q.as_deref().is_some_and(|q| q.split('&').any(|p| p == "all" || p.starts_with("all=")))
}

async fn show(st: &AppState, me: &WebUser, owner: i64, year: i32, q: Option<String>) -> Response {
    let nav = Nav::of(&me.user);
    let libs = match libraries::readable(&st.pool, me.user.id).await {
        Ok(l) => l,
        Err(e) => return internal(e),
    };
    let mine = owner == me.user.id;
    let stats = if mine { "/stats".to_string() } else { format!("/stats/{owner}") };
    match wrapped::wrapped(&st.pool, me.user.id, &libs, owner, year, &st.timezone).await {
        Ok(wrapped::Outcome::Ready(w)) => {
            let saved = if mine {
                match wrapped::saved_playlist(&st.pool, owner, year).await {
                    Ok(s) => s,
                    Err(e) => return internal(e),
                }
            } else {
                None
            };
            let base = if mine { format!("/wrapped/{year}") } else { format!("/wrapped/{year}/{owner}") };
            render(&page(*w, mine, !plain(&q), (base, stats), saved, nav))
        }
        Ok(wrapped::Outcome::NotEnough { listens, ms }) => render(&NotePage {
            nav,
            title: format!("{year}: not enough listening yet"),
            message: wrapped::not_enough_text(year, listens, ms),
            stats,
        }),
        Ok(wrapped::Outcome::NotYet { .. }) => render(&NotePage {
            nav,
            title: format!("Wrapped {year} is not open yet"),
            message: wrapped::not_yet_text().to_string(),
            stats,
        }),
        Ok(wrapped::Outcome::NotFound) => {
            error_page(StatusCode::NOT_FOUND, nav, "Not here", "No Wrapped to show here.")
        }
        Err(e) => internal(e),
    }
}

/// `/wrapped`: the latest open year, or a note on when it opens.
pub async fn latest(State(st): State<AppState>, me: WebUser) -> Response {
    match wrapped::years(&st.pool, me.user.id, me.user.id, &st.timezone).await {
        Ok(years) => match years.first() {
            Some(y) => Redirect::to(&format!("/wrapped/{y}")).into_response(),
            None => render(&NotePage {
                nav: Nav::of(&me.user),
                title: "No Wrapped yet".into(),
                message: format!(
                    "A year's Wrapped opens on December 1, once it has at least {} listens and {} hours.",
                    wrapped::MIN_LISTENS,
                    wrapped::MIN_MS / 3_600_000
                ),
                stats: "/stats".into(),
            }),
        },
        Err(e) => internal(e),
    }
}

pub async fn mine(State(st): State<AppState>, me: WebUser, Path(year): Path<i32>, RawQuery(q): RawQuery) -> Response {
    let id = me.user.id;
    show(&st, &me, id, year, q).await
}

pub async fn theirs(
    State(st): State<AppState>,
    me: WebUser,
    Path((year, id)): Path<(i32, i64)>,
    RawQuery(q): RawQuery,
) -> Response {
    if id == me.user.id {
        return Redirect::to(&format!("/wrapped/{year}")).into_response();
    }
    show(&st, &me, id, year, q).await
}

/// The summary as a PNG to share yourself (decision 79): your own year
/// only, your own figures only; a download, never cached.
pub async fn image(State(st): State<AppState>, me: WebUser, Path(year): Path<i32>) -> Response {
    let nav = Nav::of(&me.user);
    let libs = match libraries::readable(&st.pool, me.user.id).await {
        Ok(l) => l,
        Err(e) => return internal(e),
    };
    let w = match wrapped::wrapped(&st.pool, me.user.id, &libs, me.user.id, year, &st.timezone).await {
        Ok(wrapped::Outcome::Ready(w)) => w,
        Ok(_) => return error_page(StatusCode::NOT_FOUND, nav, "Not here", "No Wrapped to show here."),
        Err(e) => return internal(e),
    };
    match tokio::task::spawn_blocking(move || crate::wrapped_image::summary_png(&w)).await {
        Ok(Ok(png)) => (
            [
                (CONTENT_TYPE, "image/png".to_string()),
                (CONTENT_DISPOSITION, format!("attachment; filename=\"cdrack-wrapped-{year}.png\"")),
                (CACHE_CONTROL, "private, no-store".to_string()),
            ],
            png,
        )
            .into_response(),
        Ok(Err(e)) => internal(e),
        Err(e) => internal(e),
    }
}

/// "Save as playlist" (decision 80), your own year only: makes it once,
/// then opens it.
pub async fn save(State(st): State<AppState>, me: WebUser, Path(year): Path<i32>) -> Response {
    let nav = Nav::of(&me.user);
    let libs = match libraries::readable(&st.pool, me.user.id).await {
        Ok(l) => l,
        Err(e) => return internal(e),
    };
    // Only a year that is open and has a Wrapped.
    match wrapped::years(&st.pool, me.user.id, me.user.id, &st.timezone).await {
        Ok(y) if y.contains(&year) => {}
        Ok(_) => return error_page(StatusCode::NOT_FOUND, nav, "Not here", "No Wrapped to show here."),
        Err(e) => return internal(e),
    }
    match wrapped::save_playlist(&st.pool, me.user.id, &libs, year, &st.timezone).await {
        Ok(Some(id)) => Redirect::to(&format!("/playlists/{id}")).into_response(),
        Ok(None) => error_page(
            StatusCode::UNPROCESSABLE_ENTITY,
            nav,
            "Nothing to save",
            "None of this year's songs can be played here any more.",
        ),
        Err(e) => internal(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_read_the_american_way() {
        assert_eq!(day("2025-06-10"), "June 10");
        assert_eq!(weekday_day("2025-06-10"), "Tuesday, June 10");
        assert_eq!(weekday_day("2024-02-29"), "Thursday, February 29");
        assert_eq!(weekday_day("2026-01-01"), "Thursday, January 1");
        assert_eq!(day("nonsense"), "nonsense");
        assert_eq!(thousands(1234567), "1,234,567");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(-1000), "-1,000");
    }

    #[test]
    fn the_clock_draws_only_hours_with_listening() {
        let mut h = vec![0i64; 24];
        h[7] = 3_600_000;
        h[22] = 1_800_000;
        let c = clock(&h);
        assert_eq!(c.wedges.len(), 2);
        assert_eq!(c.peak, "Most at 7:00 to 8:00 (1 h).");
        assert_eq!(c.rows.len(), 24);
        assert!(c.wedges[0].title.starts_with("7:00 to 8:00"));
        assert_eq!(clock(&[0; 24]).wedges.len(), 0);
    }

    #[test]
    fn plain_is_any_all_in_the_query() {
        assert!(plain(&Some("all".into())));
        assert!(plain(&Some("x=1&all".into())));
        assert!(!plain(&Some("allx".into())));
        assert!(!plain(&None));
    }
}
