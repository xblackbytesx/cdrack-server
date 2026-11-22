//! The smart playlist editor (phase 3 step 5): a plain form of rules. A
//! select (field, operator, sort, limit) re-renders the editor through htmx;
//! typing a value refreshes the live preview only, so the field keeps its
//! focus. Saving makes or updates the playlist.

use askama::Template;
use axum::extract::{Form, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use cdrack_core::smart::{Cond, FORMATS, Field, Group, Item, Kind, Limit, Op, Rules, Sort};
use serde::Deserialize;

use super::session::WebUser;
use super::{Nav, error_page, internal, render, render_status};
use crate::playlists::{self, PlaylistError};
use crate::{AppState, libraries};

type Pairs = Vec<(String, String)>;

fn get<'a>(p: &'a Pairs, k: &str) -> &'a str {
    p.iter().find(|(x, _)| x == k).map_or("", |(_, v)| v.as_str())
}

/// A condition from the form; the operator falls back to the field's first
/// when the field changed under it.
fn cond_at(p: &Pairs, prefix: &str) -> Cond {
    let field = Field::from_name(get(p, &format!("{prefix}.field"))).unwrap_or(Field::Genre);
    let op =
        Op::from_name(get(p, &format!("{prefix}.op"))).filter(|o| field.ops().contains(o)).unwrap_or(field.ops()[0]);
    Cond {
        field,
        op,
        value: get(p, &format!("{prefix}.v")).to_string(),
        value2: get(p, &format!("{prefix}.v2")).to_string(),
    }
}

fn blank() -> Cond {
    Cond { field: Field::Genre, op: Op::Is, value: String::new(), value2: String::new() }
}

/// The rules as the form holds them, then the editing action applied.
fn parse(p: &Pairs) -> Rules {
    let mut items = Vec::new();
    for i in 0..cdrack_core::smart::MAX_CONDITIONS {
        let prefix = format!("item.{i}");
        match get(p, &format!("{prefix}.kind")) {
            "cond" => items.push(Item::Cond(cond_at(p, &prefix))),
            "group" => {
                let mut conds = Vec::new();
                for j in 0..cdrack_core::smart::MAX_CONDITIONS {
                    let cp = format!("{prefix}.c.{j}");
                    if get(p, &format!("{cp}.field")).is_empty() {
                        break;
                    }
                    conds.push(cond_at(p, &cp));
                }
                items.push(Item::Group(Group { all: get(p, &format!("{prefix}.match")) != "any", conds }));
            }
            _ => break,
        }
    }
    let n: u32 = get(p, "limit_n").trim().parse().unwrap_or(0);
    let limit = match get(p, "limit_unit") {
        "tracks" => Some(Limit::Tracks(n)),
        "minutes" => Some(Limit::Minutes(n)),
        _ => None,
    };
    let mut rules = Rules {
        all: get(p, "match") != "any",
        items,
        sort: Sort::from_name(get(p, "sort")).unwrap_or(Sort::Random),
        limit,
    };
    let action = get(p, "action");
    let index = |s: &str| s.parse::<usize>().ok();
    if action == "add-cond" {
        rules.items.push(Item::Cond(blank()));
    } else if action == "add-group" {
        rules.items.push(Item::Group(Group { all: false, conds: vec![blank(), blank()] }));
    } else if let Some(i) = action.strip_prefix("add-to.").and_then(index) {
        if let Some(Item::Group(g)) = rules.items.get_mut(i) {
            g.conds.push(blank());
        }
    } else if let Some(rest) = action.strip_prefix("remove.") {
        match rest.split_once('.') {
            Some((i, j)) => {
                if let (Some(i), Some(j)) = (index(i), index(j))
                    && let Some(Item::Group(g)) = rules.items.get_mut(i)
                    && j < g.conds.len()
                {
                    g.conds.remove(j);
                    if g.conds.is_empty() {
                        rules.items.remove(i);
                    }
                }
            }
            None => {
                if let Some(i) = index(rest).filter(|i| *i < rules.items.len()) {
                    rules.items.remove(i);
                }
            }
        }
    }
    rules
}

// ------------------------------------------------------------------ views

pub struct Opt {
    pub value: &'static str,
    pub label: &'static str,
    pub selected: bool,
}

pub struct CondView {
    pub prefix: String,
    pub fields: Vec<Opt>,
    pub ops: Vec<Opt>,
    /// `text`, `number`, `date`, `flag` or `choice`.
    pub kind: &'static str,
    pub value: String,
    pub value2: String,
    pub values: usize,
    pub formats: Vec<Opt>,
    /// The action that removes it.
    pub remove: String,
}

pub struct ItemView {
    pub prefix: String,
    pub group: bool,
    pub all: bool,
    pub conds: Vec<CondView>,
    pub index: usize,
}

fn cond_view(c: &Cond, prefix: String, remove: String) -> CondView {
    CondView {
        fields: Field::ALL.iter().map(|f| Opt { value: f.name(), label: f.label(), selected: *f == c.field }).collect(),
        ops: c.field.ops().iter().map(|o| Opt { value: o.name(), label: o.label(), selected: *o == c.op }).collect(),
        kind: match c.field.kind() {
            Kind::Text => "text",
            Kind::Number => "number",
            Kind::Date => "date",
            Kind::Flag => "flag",
            Kind::Choice => "choice",
        },
        value: c.value.clone(),
        value2: c.value2.clone(),
        values: c.op.values(),
        formats: FORMATS.iter().map(|f| Opt { value: f, label: f, selected: c.value == *f }).collect(),
        prefix,
        remove,
    }
}

fn item_views(r: &Rules) -> Vec<ItemView> {
    r.items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let prefix = format!("item.{i}");
            match item {
                Item::Cond(c) => ItemView {
                    conds: vec![cond_view(c, prefix.clone(), format!("remove.{i}"))],
                    prefix,
                    group: false,
                    all: true,
                    index: i,
                },
                Item::Group(g) => ItemView {
                    conds: g
                        .conds
                        .iter()
                        .enumerate()
                        .map(|(j, c)| cond_view(c, format!("{prefix}.c.{j}"), format!("remove.{i}.{j}")))
                        .collect(),
                    prefix,
                    group: true,
                    all: g.all,
                    index: i,
                },
            }
        })
        .collect()
}

/// What the rules pick now, for the editor's preview.
pub struct Preview {
    pub error: Option<String>,
    pub count: usize,
    pub first: Vec<(String, String)>,
}

async fn preview(st: &AppState, me: &WebUser, rules: &Rules) -> Result<Preview, Response> {
    if let Err(e) = rules.check() {
        return Ok(Preview { error: Some(e.to_string()), count: 0, first: Vec::new() });
    }
    let libs = libraries::readable(&st.pool, me.user.id).await.map_err(internal)?;
    let ids =
        crate::smart::tracks(&st.pool, me.user.id, &libs, rules, crate::smart::seed(0)).await.map_err(internal)?;
    let first: Vec<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT t.title, t.artist FROM unnest($1::bigint[]) WITH ORDINALITY AS x(id, n) \
         JOIN tracks t ON t.id = x.id ORDER BY x.n",
    )
    .bind(&ids[..ids.len().min(20)])
    .fetch_all(&st.pool)
    .await
    .map_err(internal)?;
    Ok(Preview {
        error: None,
        count: ids.len(),
        first: first
            .into_iter()
            .map(|(t, a)| (t.unwrap_or_else(|| "Untitled".into()), a.unwrap_or_default()))
            .collect(),
    })
}

#[derive(Template)]
#[template(path = "smart.html")]
struct EditorPage {
    nav: Option<Nav>,
    error: Option<String>,
    /// Saving goes here: a new playlist, or an existing one's rules.
    save: String,
    /// For a new playlist: its name field and the starting points.
    new: bool,
    name: String,
    playlist: Option<i64>,
    all: bool,
    items: Vec<ItemView>,
    sorts: Vec<Opt>,
    limit_unit: &'static str,
    limit_n: String,
    presets: Vec<(usize, &'static str)>,
    preview: Preview,
}

impl EditorPage {
    fn is_unit(&self, u: &str) -> bool {
        self.limit_unit == u
    }
}

#[derive(Template)]
#[template(path = "smart_preview.html")]
struct PreviewPart {
    preview: Preview,
}

#[allow(clippy::too_many_arguments)]
async fn editor(
    st: &AppState,
    me: &WebUser,
    rules: Rules,
    new: bool,
    name: String,
    playlist: Option<i64>,
    error: Option<String>,
) -> Result<EditorPage, Response> {
    let preview = preview(st, me, &rules).await?;
    let (limit_unit, limit_n) = match rules.limit {
        Some(Limit::Tracks(n)) => ("tracks", n.to_string()),
        Some(Limit::Minutes(n)) => ("minutes", n.to_string()),
        None => ("none", String::new()),
    };
    Ok(EditorPage {
        nav: Nav::of(&me.user),
        error,
        save: match playlist {
            Some(id) => format!("/playlists/{id}/rules"),
            None => "/playlists/smart".into(),
        },
        new,
        name,
        playlist,
        all: rules.all,
        items: item_views(&rules),
        sorts: Sort::ALL
            .iter()
            .map(|s| Opt { value: s.name(), label: s.label(), selected: *s == rules.sort })
            .collect(),
        limit_unit,
        limit_n,
        presets: if new {
            cdrack_core::smart::presets().into_iter().enumerate().map(|(i, (n, _))| (i, n)).collect()
        } else {
            Vec::new()
        },
        preview,
    })
}

#[derive(Deserialize, Default)]
pub struct NewQuery {
    preset: Option<usize>,
}

pub async fn new(State(st): State<AppState>, me: WebUser, Query(q): Query<NewQuery>) -> Response {
    let (name, rules) = match q.preset.and_then(|i| cdrack_core::smart::presets().into_iter().nth(i)) {
        Some((n, r)) => (n.to_string(), r),
        None => (String::new(), Rules::default()),
    };
    match editor(&st, &me, rules, true, name, None, None).await {
        Ok(p) => render(&p),
        Err(r) => r,
    }
}

/// The editor again, after a select changed or a rule was added or removed.
pub async fn redraw(State(st): State<AppState>, me: WebUser, Form(p): Form<Pairs>) -> Response {
    let playlist = get(&p, "playlist").parse().ok();
    let rules = parse(&p);
    match editor(&st, &me, rules, playlist.is_none(), get(&p, "name").to_string(), playlist, None).await {
        Ok(page) => render(&page),
        Err(r) => r,
    }
}

/// Only the preview, while typing.
pub async fn preview_part(State(st): State<AppState>, me: WebUser, Form(p): Form<Pairs>) -> Response {
    let rules = parse(&p);
    match preview(&st, &me, &rules).await {
        Ok(preview) => render(&PreviewPart { preview }),
        Err(r) => r,
    }
}

pub async fn create(State(st): State<AppState>, me: WebUser, Form(p): Form<Pairs>) -> Response {
    let rules = parse(&p);
    let name = get(&p, "name").to_string();
    match playlists::create_smart(&st.pool, me.user.id, &name, &rules).await {
        Ok(id) => Redirect::to(&format!("/playlists/{id}")).into_response(),
        Err(PlaylistError::Db(e)) => internal(e),
        Err(e) => match editor(&st, &me, rules, true, name, None, Some(e.to_string())).await {
            Ok(page) => render_status(StatusCode::UNPROCESSABLE_ENTITY, &page),
            Err(r) => r,
        },
    }
}

pub async fn edit(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>) -> Response {
    let libs = match libraries::readable(&st.pool, me.user.id).await {
        Ok(l) => l,
        Err(e) => return internal(e),
    };
    let d = match playlists::detail(&st.pool, me.user.id, &libs, id).await {
        Ok(d) => d,
        Err(PlaylistError::Db(e)) => return internal(e),
        Err(e) => return error_page(StatusCode::NOT_FOUND, Nav::of(&me.user), "Not here", &e.to_string()),
    };
    let (Some(rules), true) = (d.rules, d.access.owner) else {
        return error_page(
            StatusCode::NOT_FOUND,
            Nav::of(&me.user),
            "Not here",
            "Only its owner edits a smart playlist's rules.",
        );
    };
    match editor(&st, &me, rules, false, d.name, Some(id), None).await {
        Ok(p) => render(&p),
        Err(r) => r,
    }
}

pub async fn save(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>, Form(p): Form<Pairs>) -> Response {
    let rules = parse(&p);
    match playlists::set_rules(&st.pool, me.user.id, id, &rules).await {
        Ok(()) => Redirect::to(&format!("/playlists/{id}?done=saved")).into_response(),
        Err(PlaylistError::Db(e)) => internal(e),
        Err(e @ PlaylistError::Rules(_)) => {
            match editor(&st, &me, rules, false, get(&p, "name").to_string(), Some(id), Some(e.to_string())).await {
                Ok(page) => render_status(StatusCode::UNPROCESSABLE_ENTITY, &page),
                Err(r) => r,
            }
        }
        Err(e) => error_page(StatusCode::NOT_FOUND, Nav::of(&me.user), "Not here", &e.to_string()),
    }
}
