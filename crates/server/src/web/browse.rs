//! Browse pages: home, albums, an album, artists, an artist, search, and
//! the cover images. Everything is filtered by the libraries the reader
//! may read (decision 30).

use std::collections::HashSet;

use askama::Template;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use super::session::WebUser;
use super::{Nav, error_page, internal, render};
use crate::browse::{self, AlbumCard, AlbumFilter, AlbumPage, ArtistCard, ArtistPage, Facets, Results, Sort};
use crate::{AppState, art, editor, libraries};

async fn readable(st: &AppState, me: &WebUser) -> Result<Vec<i64>, Response> {
    libraries::readable(&st.pool, me.user.id).await.map_err(internal)
}

fn not_here(me: &WebUser, what: &str) -> Response {
    error_page(StatusCode::NOT_FOUND, Nav::of(&me.user), "Not here", what)
}

/// Previous and next links that keep the other query parameters.
pub struct Pager {
    pub page: i64,
    pub pages: i64,
    pub prev: Option<String>,
    pub next: Option<String>,
}

impl Pager {
    fn new(path: &str, params: &[(&str, String)], page: i64, total: i64) -> Pager {
        Pager::paged(path, params, page, total, browse::PAGE_SIZE)
    }

    /// `size` items a page.
    pub fn paged(path: &str, params: &[(&str, String)], page: i64, total: i64, size: i64) -> Pager {
        let pages = ((total + size - 1) / size).max(1);
        let href = |p: i64| {
            let mut q: Vec<String> =
                params.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("{k}={}", encode(v))).collect();
            if p > 1 {
                q.push(format!("page={p}"));
            }
            if q.is_empty() { path.to_string() } else { format!("{path}?{}", q.join("&")) }
        };
        Pager { page, pages, prev: (page > 1).then(|| href(page - 1)), next: (page < pages).then(|| href(page + 1)) }
    }
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "home.html")]
struct HomePage {
    nav: Option<Nav>,
    greeting: String,
    /// The person wants the greeting (phase 6 step 0).
    show_greeting: bool,
    has_libraries: bool,
    recent: Vec<AlbumCard>,
    played: Vec<AlbumCard>,
    random: Vec<AlbumCard>,
    accent: Option<String>,
    /// A Wrapped to announce (December and January).
    wrapped: Option<i32>,
    /// "Because you play X" and "Not in your library" (decision 97).
    recs: crate::recommend::Recommendations,
    /// Where an artist we do not have is linked (MusicBrainz).
    mb_base: String,
}

impl HomePage {
    fn mb(&self, id: &str) -> String {
        format!("{}/artist/{id}", self.mb_base)
    }
}

pub async fn home(State(st): State<AppState>, me: WebUser) -> Response {
    let libs = match readable(&st, &me).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    let (recent, random, played, wrapped, recs) = tokio::join!(
        browse::recently_added(&st.pool, &libs, 12),
        browse::random_albums(&st.pool, &libs, 12),
        crate::listens::recently_played(&st.pool, me.user.id, &libs, 12),
        crate::wrapped::banner(&st.pool, me.user.id, &st.timezone),
        crate::recommend::for_person(&st.pool, me.user.id, &libs, me.user.recommend_outside)
    );
    let wrapped = match wrapped {
        Ok(w) => w,
        Err(e) => return internal(e),
    };
    let recs = match recs {
        Ok(r) => r,
        Err(e) => return internal(e),
    };
    let mb_base =
        st.musicbrainz.as_ref().map(|m| m.base().to_string()).unwrap_or_else(|| "https://musicbrainz.org".into());
    match (recent, random, played) {
        (Ok(recent), Ok(random), Ok(played)) => render(&HomePage {
            wrapped,
            nav: Nav::of(&me.user),
            greeting: format!("Hi, {}", me.user.display_name),
            show_greeting: !me.user.hide_greeting,
            has_libraries: !libs.is_empty(),
            accent: recent.iter().find_map(|a| a.accent.clone()),
            recent,
            played,
            random,
            recs,
            mb_base,
        }),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => internal(e),
    }
}

#[derive(Deserialize, Default)]
pub struct AlbumsQuery {
    sort: Option<String>,
    format: Option<String>,
    decade: Option<String>,
    genre: Option<String>,
    page: Option<i64>,
}

#[derive(Template)]
#[template(path = "albums.html")]
struct AlbumsPage {
    nav: Option<Nav>,
    albums: Vec<AlbumCard>,
    total: i64,
    facets: Facets,
    sort: &'static str,
    format: String,
    decade: String,
    genre: String,
    pager: Pager,
}

impl AlbumsPage {
    fn is_sort(&self, v: &str) -> bool {
        self.sort == v
    }

    fn sorts(&self) -> [(&'static str, &'static str); 4] {
        [("added", "Recently added"), ("title", "Title"), ("artist", "Artist"), ("year", "Year")]
    }
}

fn some(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

pub async fn albums(State(st): State<AppState>, me: WebUser, Query(q): Query<AlbumsQuery>) -> Response {
    let libs = match readable(&st, &me).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    let filter = AlbumFilter {
        sort: Sort::parse(q.sort.as_deref()),
        format: some(q.format),
        decade: some(q.decade).and_then(|d| d.parse::<i32>().ok()).filter(|d| (1000..3000).contains(d) && d % 10 == 0),
        genre: some(q.genre),
        page: q.page.unwrap_or(1).clamp(1, 100_000),
    };
    let (albums, total) = match browse::albums(&st.pool, &libs, &filter).await {
        Ok(x) => x,
        Err(e) => return internal(e),
    };
    let facets = match browse::facets_cached(&st.pool, &st.facets, &libs).await {
        Ok(f) => f,
        Err(e) => return internal(e),
    };
    let format = filter.format.clone().unwrap_or_default();
    let decade = filter.decade.map(|d| d.to_string()).unwrap_or_default();
    let genre = filter.genre.clone().unwrap_or_default();
    let sort = filter.sort.key();
    let params = [
        ("sort", if sort == "added" { String::new() } else { sort.to_string() }),
        ("format", format.clone()),
        ("decade", decade.clone()),
        ("genre", genre.clone()),
    ];
    let pager = Pager::new("/albums", &params, filter.page, total);
    render(&AlbumsPage { nav: Nav::of(&me.user), albums, total, facets, sort, format, decade, genre, pager })
}

#[derive(Template)]
#[template(path = "album.html")]
struct AlbumView {
    nav: Option<Nav>,
    a: AlbumPage,
    length: String,
    /// The reader owns the album's library: selection and editing show.
    editable: bool,
    selected: HashSet<i64>,
    selection_count: Option<i64>,
    back: String,
    album_liked: bool,
    liked: HashSet<i64>,
}

impl AlbumView {
    fn is_selected(&self, id: &i64) -> bool {
        self.selected.contains(id)
    }

    fn is_liked(&self, id: &i64) -> bool {
        self.liked.contains(id)
    }

    /// The album's tracks in play order, for "add to playlist".
    fn ids(&self) -> String {
        self.a.discs.iter().flat_map(|d| d.tracks.iter().map(|t| t.id.to_string())).collect::<Vec<_>>().join(",")
    }
}

/// For the tracks on a page: which the reader may edit, which are in their
/// selection, and the selection's size (None when nothing here is theirs).
struct Editing {
    editable: HashSet<i64>,
    selected: HashSet<i64>,
    count: Option<i64>,
}

async fn editing(st: &AppState, me: &WebUser, ids: &[i64]) -> sqlx::Result<Editing> {
    if !me.user.owns_library {
        return Ok(Editing { editable: HashSet::new(), selected: HashSet::new(), count: None });
    }
    let editable = editor::owned_among(&st.pool, me.user.id, ids).await?;
    if editable.is_empty() {
        return Ok(Editing { editable, selected: HashSet::new(), count: None });
    }
    let selected = editor::selected_among(&st.pool, me.user.id, ids).await?;
    let count = editor::count(&st.pool, me.user.id).await?;
    Ok(Editing { editable, selected, count: Some(count) })
}

pub async fn album(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>) -> Response {
    let libs = match readable(&st, &me).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    match browse::album(&st.pool, &libs, id).await {
        Ok(Some(a)) => {
            let length = browse::length(a.duration_ms);
            let ids: Vec<i64> = a.discs.iter().flat_map(|d| d.tracks.iter().map(|t| t.id)).collect();
            let e = match editing(&st, &me, &ids).await {
                Ok(e) => e,
                Err(e) => return internal(e),
            };
            let (liked, album_liked) = match tokio::try_join!(
                crate::likes::liked_tracks(&st.pool, me.user.id, &ids),
                crate::likes::likes_album(&st.pool, me.user.id, a.card.id)
            ) {
                Ok(x) => x,
                Err(e) => return internal(e),
            };
            render(&AlbumView {
                album_liked,
                liked,
                nav: Nav::of(&me.user),
                editable: !e.editable.is_empty(),
                selected: e.selected,
                selection_count: e.count,
                back: format!("/albums/{}", a.card.id),
                a,
                length,
            })
        }
        Ok(None) => not_here(&me, "No such album, or not in a library you can read."),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize, Default)]
pub struct PageQuery {
    page: Option<i64>,
}

#[derive(Template)]
#[template(path = "artists.html")]
struct ArtistsPage {
    nav: Option<Nav>,
    artists: Vec<ArtistCard>,
    total: i64,
    pager: Pager,
}

pub async fn artists(State(st): State<AppState>, me: WebUser, Query(q): Query<PageQuery>) -> Response {
    let libs = match readable(&st, &me).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    let page = q.page.unwrap_or(1).clamp(1, 100_000);
    match browse::artists(&st.pool, &libs, page).await {
        Ok((artists, total)) => {
            let pager = Pager::new("/artists", &[], page, total);
            render(&ArtistsPage { nav: Nav::of(&me.user), artists, total, pager })
        }
        Err(e) => internal(e),
    }
}

#[derive(Template)]
#[template(path = "artist.html")]
struct ArtistView {
    nav: Option<Nav>,
    a: ArtistPage,
}

pub async fn artist(State(st): State<AppState>, me: WebUser, Path(id): Path<i64>) -> Response {
    let libs = match readable(&st, &me).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    match browse::artist(&st.pool, &libs, id).await {
        Ok(Some(a)) => render(&ArtistView { nav: Nav::of(&me.user), a }),
        Ok(None) => not_here(&me, "No such artist in the libraries you can read."),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize, Default)]
pub struct SearchQuery {
    q: Option<String>,
}

#[derive(Template)]
#[template(path = "search.html")]
struct SearchPage {
    nav: Option<Nav>,
    q: String,
    results: Results,
    editable: HashSet<i64>,
    selected: HashSet<i64>,
    selection_count: Option<i64>,
    back: String,
    liked: HashSet<i64>,
}

impl SearchPage {
    fn is_liked(&self, id: &i64) -> bool {
        self.liked.contains(id)
    }

    fn is_editable(&self, id: &i64) -> bool {
        self.editable.contains(id)
    }

    fn is_selected(&self, id: &i64) -> bool {
        self.selected.contains(id)
    }
}

pub async fn search(State(st): State<AppState>, me: WebUser, Query(q): Query<SearchQuery>) -> Response {
    let libs = match readable(&st, &me).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    let q: String = q.q.unwrap_or_default().chars().take(200).collect();
    match browse::search(&st.pool, &libs, &q).await {
        Ok(results) => {
            let ids: Vec<i64> = results.tracks.iter().map(|t| t.id).collect();
            let e = match editing(&st, &me, &ids).await {
                Ok(e) => e,
                Err(e) => return internal(e),
            };
            let back = if q.is_empty() { "/search".into() } else { format!("/search?q={}", encode(&q)) };
            let liked = match crate::likes::liked_tracks(&st.pool, me.user.id, &ids).await {
                Ok(l) => l,
                Err(e) => return internal(e),
            };
            render(&SearchPage {
                liked,
                nav: Nav::of(&me.user),
                q,
                results,
                editable: e.editable,
                selected: e.selected,
                selection_count: e.count,
                back,
            })
        }
        Err(e) => internal(e),
    }
}

/// A cover thumbnail from the cache, for readers of an album that uses it.
pub async fn cover(State(st): State<AppState>, me: WebUser, Path((hash, size)): Path<(String, u32)>) -> Response {
    cover_for(&st, me.user.id, &hash, size).await
}

/// A cover thumbnail for `user` (the web's session, the phone's token).
pub async fn cover_for(st: &AppState, user: i64, hash: &str, size: u32) -> Response {
    let valid = hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !valid || !art::SIZES.contains(&size) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let libs = match libraries::readable(&st.pool, user).await {
        Ok(l) => l,
        Err(e) => return internal(e),
    };
    match browse::cover_readable(&st.pool, &libs, hash).await {
        Ok(true) => {}
        // A cover the owner uploaded or staged, before any album uses it.
        Ok(false) => match editor::may_preview(&st.pool, user, hash).await {
            Ok(true) => {}
            Ok(false) => return StatusCode::NOT_FOUND.into_response(),
            Err(e) => return internal(e),
        },
        Err(e) => return internal(e),
    }
    match tokio::fs::read(art::thumb_path(&st.scan.cache_dir, hash, size)).await {
        Ok(bytes) => (
            [
                (CONTENT_TYPE, HeaderValue::from_static("image/jpeg")),
                // Content-addressed: the bytes behind a URL never change.
                (CACHE_CONTROL, HeaderValue::from_static("private, max-age=31536000, immutable")),
            ],
            Body::from(bytes),
        )
            .into_response(),
        // The cache was cleared: the next scan makes it again.
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Template)]
#[template(path = "liked.html")]
struct LikedPage {
    nav: Option<Nav>,
    songs: Vec<browse::TrackHit>,
    albums: Vec<AlbumCard>,
}

impl LikedPage {
    /// Every liked song's id, for "play all".
    fn ids(&self) -> String {
        self.songs.iter().map(|t| t.id.to_string()).collect::<Vec<_>>().join(",")
    }

    fn is_liked(&self, _id: &i64) -> bool {
        true
    }
}

/// Liked songs and albums (phase 3 step 2).
pub async fn liked(State(st): State<AppState>, me: WebUser) -> Response {
    let libs = match readable(&st, &me).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    let (songs, albums) = tokio::join!(
        crate::likes::songs(&st.pool, me.user.id, &libs),
        crate::likes::albums(&st.pool, me.user.id, &libs)
    );
    match (songs, albums) {
        (Ok(songs), Ok(albums)) => render(&LikedPage { nav: Nav::of(&me.user), songs, albums }),
        (Err(e), _) | (_, Err(e)) => internal(e),
    }
}
