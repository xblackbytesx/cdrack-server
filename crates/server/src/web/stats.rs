//! The stats dashboard page (phase 3 step 7). Charts are SVG made here
//! (decision 49): no chart library, nothing new for the CSP. Every chart
//! has its table under it, and each mark names its value (an SVG title:
//! the hover tooltip and the accessible name).

use askama::Template;
use axum::extract::{Form, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::session::WebUser;
use super::{Nav, error_page, internal, render};
use crate::stats::{self, By, Dashboard, Period, hours};
use crate::{AppState, libraries};

/// The column chart's drawing area, in SVG units (stretched to the width).
const W: f64 = 720.0;
const H: f64 = 160.0;

pub struct Column {
    pub path: String,
    pub title: String,
}

pub struct ColumnChart {
    pub columns: Vec<Column>,
    /// The top gridline's value ("2 h"), printed above it.
    pub top: String,
    /// Where the x labels go: first, middle and last.
    pub first: String,
    pub middle: String,
    pub last: String,
    /// The busiest bucket, the one value labeled directly.
    pub peak: Option<String>,
    pub rows: Vec<(String, String)>,
}

fn column_chart(d: &Dashboard) -> ColumnChart {
    let n = d.buckets.len().max(1);
    let max = d.buckets.iter().map(|b| b.ms).max().unwrap_or(0);
    let top = stats::nice_max_ms(max);
    let slot = W / n as f64;
    // At most 24 units wide (about 24px at a desktop width); air between.
    let bw = (slot * 0.7).clamp(2.0, 24.0);
    let columns = d
        .buckets
        .iter()
        .enumerate()
        .filter(|(_, b)| b.ms > 0)
        .map(|(i, b)| {
            let h = (b.ms as f64 / top as f64 * H).max(1.5);
            let x = i as f64 * slot + (slot - bw) / 2.0;
            let y = H - h;
            let r = 4.0_f64.min(bw / 2.0).min(h);
            Column {
                // Rounded at the data end, square at the baseline.
                path: format!(
                    "M{x:.1},{H} V{:.1} Q{x:.1},{y:.1} {:.1},{y:.1} H{:.1} Q{:.1},{y:.1} {:.1},{:.1} V{H} Z",
                    y + r,
                    x + r,
                    x + bw - r,
                    x + bw,
                    x + bw,
                    y + r
                ),
                title: format!("{}: {}", b.full, hours(b.ms)),
            }
        })
        .collect();
    let label = |i: usize| d.buckets.get(i).map(|b| b.label.clone()).unwrap_or_default();
    let peak = d
        .buckets
        .iter()
        .filter(|b| b.ms > 0)
        .max_by_key(|b| b.ms)
        .map(|b| format!("Most: {} ({})", hours(b.ms), b.full));
    ColumnChart {
        columns,
        top: hours(top),
        first: label(0),
        middle: if n > 2 { label(n / 2) } else { String::new() },
        last: if n > 1 { label(n - 1) } else { String::new() },
        peak,
        rows: d.buckets.iter().map(|b| (b.full.clone(), hours(b.ms))).collect(),
    }
}

pub struct Cell {
    pub x: u32,
    pub y: u32,
    /// 0 (nothing) to 5.
    pub level: u8,
    pub title: String,
}

const DAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

fn heat_cells(d: &Dashboard) -> Vec<Cell> {
    let max = d.heat.iter().flatten().copied().max().unwrap_or(0).max(1);
    let mut out = Vec::with_capacity(168);
    for (day, row) in d.heat.iter().enumerate() {
        for (hour, ms) in row.iter().enumerate() {
            let level = if *ms <= 0 { 0 } else { ((*ms as f64 / max as f64) * 5.0).ceil().clamp(1.0, 5.0) as u8 };
            out.push(Cell {
                x: hour as u32 * 20,
                y: day as u32 * 20,
                level,
                title: format!("{} {:02}:00 to {:02}:00: {}", DAYS[day], hour, (hour + 1) % 24, hours(*ms)),
            });
        }
    }
    out
}

pub struct PeriodLink {
    pub key: String,
    pub label: String,
    pub current: bool,
}

#[derive(Template)]
#[template(path = "stats.html")]
struct StatsPage {
    nav: Option<Nav>,
    /// Whose dashboard: None for your own.
    whose: Option<String>,
    base: String,
    period: Period,
    periods: Vec<PeriodLink>,
    by_time: bool,
    d: Dashboard,
    chart: ColumnChart,
    cells: Vec<Cell>,
    /// The heat table: a row per day, the time per hour.
    heat_rows: Vec<(&'static str, Vec<String>)>,
    total_time: String,
    /// The years with a Wrapped open (decision 77), as links.
    wrapped: Vec<(i32, String)>,
}

impl StatsPage {
    fn time(&self, ms: &i64) -> String {
        hours(*ms)
    }
    fn unit_label(&self) -> &'static str {
        match self.d.unit {
            "day" => "Listening time per day",
            "month" => "Listening time per month",
            _ => "Listening time per year",
        }
    }
    fn link(&self, key: &str) -> String {
        format!("{}?period={key}{}", self.base, if self.by_time { "&by=time" } else { "" })
    }
    fn by_link(&self, time: bool) -> String {
        format!("{}?period={}{}", self.base, self.period.key(), if time { "&by=time" } else { "" })
    }
}

#[derive(Deserialize, Default)]
pub struct Q {
    period: Option<String>,
    by: Option<String>,
}

async fn show(st: &AppState, me: &WebUser, owner: i64, q: Q) -> Response {
    let nav = Nav::of(&me.user);
    match stats::can_view(&st.pool, me.user.id, owner).await {
        Ok(true) => {}
        Ok(false) => return error_page(StatusCode::NOT_FOUND, nav, "Not here", "No dashboard to show here."),
        Err(e) => return internal(e),
    }
    let period = q.period.as_deref().and_then(Period::parse).unwrap_or(Period::Month);
    let by = if q.by.as_deref() == Some("time") { By::Time } else { By::Plays };
    let libs = match libraries::readable(&st.pool, me.user.id).await {
        Ok(l) => l,
        Err(e) => return internal(e),
    };
    let d = match stats::dashboard(&st.pool, owner, &libs, period, by, &st.timezone).await {
        Ok(d) => d,
        Err(e) => return internal(e),
    };
    let whose = if owner == me.user.id {
        None
    } else {
        match sqlx::query_scalar::<_, String>("SELECT display_name FROM users WHERE id = $1")
            .bind(owner)
            .fetch_one(&st.pool)
            .await
        {
            Ok(n) => Some(n),
            Err(e) => return internal(e),
        }
    };
    let wrapped = match crate::wrapped::years(&st.pool, me.user.id, owner, &st.timezone).await {
        Ok(y) => y
            .into_iter()
            .map(|y| {
                let href = if owner == me.user.id { format!("/wrapped/{y}") } else { format!("/wrapped/{y}/{owner}") };
                (y, href)
            })
            .collect(),
        Err(e) => return internal(e),
    };
    let mut periods: Vec<PeriodLink> = [Period::Week, Period::Month, Period::Year]
        .into_iter()
        .chain(d.years.iter().map(|y| Period::Calendar(*y)))
        .chain([Period::All])
        .map(|p| PeriodLink { key: p.key(), label: p.label(), current: p == period })
        .collect();
    if let Period::Calendar(y) = period
        && !d.years.contains(&y)
    {
        periods.insert(3, PeriodLink { key: period.key(), label: period.label(), current: true });
    }
    let heat_rows = d
        .heat
        .iter()
        .enumerate()
        .map(|(i, row)| (DAYS[i], row.iter().map(|ms| if *ms > 0 { hours(*ms) } else { String::new() }).collect()))
        .collect();
    render(&StatsPage {
        nav,
        base: if owner == me.user.id { "/stats".into() } else { format!("/stats/{owner}") },
        whose,
        period,
        periods,
        by_time: by == By::Time,
        chart: column_chart(&d),
        cells: heat_cells(&d),
        heat_rows,
        total_time: hours(d.totals.ms),
        wrapped,
        d,
    })
}

pub async fn mine(State(st): State<AppState>, me: WebUser, Query(q): Query<Q>) -> Response {
    let id = me.user.id;
    show(&st, &me, id, q).await
}

pub async fn theirs(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>, Query(q): Query<Q>) -> Response {
    if id == me.user.id {
        return Redirect::to("/stats").into_response();
    }
    show(&st, &me, id, q).await
}

#[derive(Deserialize)]
pub struct ScopeForm {
    scope: String,
}

pub async fn set_scope(State(st): State<AppState>, me: WebUser, Form(f): Form<ScopeForm>) -> Response {
    match stats::set_scope(&st.pool, me.user.id, &f.scope).await {
        Ok(true) => Redirect::to("/settings?done=stats").into_response(),
        Ok(false) => {
            error_page(StatusCode::UNPROCESSABLE_ENTITY, Nav::of(&me.user), "Not saved", "Pick one of the choices.")
        }
        Err(e) => internal(e),
    }
}
