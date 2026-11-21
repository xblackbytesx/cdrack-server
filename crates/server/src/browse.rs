//! Browse and search queries (phase 1 step 6). Every query takes the
//! reader's library ids (`libraries::readable`) and never returns anything
//! outside them, missing tracks included.

use cdrack_core::normalize::fold;
use sqlx::PgPool;

pub const PAGE_SIZE: i64 = 48;

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct AlbumCard {
    pub id: i64,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub year: Option<i32>,
    pub cover: Option<String>,
    pub accent: Option<String>,
}

impl AlbumCard {
    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or("Untitled")
    }

    pub fn artist(&self) -> &str {
        self.artist.as_deref().unwrap_or("Various Artists")
    }
}

const CARD: &str = "SELECT a.id, a.title, a.artist_name AS artist, a.year, c.hash AS cover, c.accent \
     FROM albums a LEFT JOIN covers c ON c.id = a.cover_id";

pub async fn recently_added(pool: &PgPool, libs: &[i64], limit: i64) -> sqlx::Result<Vec<AlbumCard>> {
    sqlx::query_as(&format!(
        "WITH pick AS MATERIALIZED (SELECT a.id, a.added_at FROM albums a WHERE a.library_id = ANY($1) \
           ORDER BY a.added_at DESC, a.id DESC LIMIT $2) \
         {CARD} JOIN pick p ON p.id = a.id ORDER BY p.added_at DESC, p.id DESC"
    ))
    .bind(libs)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// A handful of albums at random, for "something different". The ids
/// come from the narrow index; only the picked rows are read.
pub async fn random_albums(pool: &PgPool, libs: &[i64], limit: i64) -> sqlx::Result<Vec<AlbumCard>> {
    sqlx::query_as(&format!(
        "WITH pick AS MATERIALIZED (SELECT a.id, random() AS r FROM albums a WHERE a.library_id = ANY($1) \
           ORDER BY 2 LIMIT $2) \
         {CARD} JOIN pick p ON p.id = a.id ORDER BY p.r"
    ))
    .bind(libs)
    .bind(limit)
    .fetch_all(pool)
    .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    #[default]
    Added,
    Title,
    Artist,
    Year,
}

impl Sort {
    pub fn parse(s: Option<&str>) -> Sort {
        match s {
            Some("title") => Sort::Title,
            Some("artist") => Sort::Artist,
            Some("year") => Sort::Year,
            _ => Sort::Added,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Sort::Added => "added",
            Sort::Title => "title",
            Sort::Artist => "artist",
            Sort::Year => "year",
        }
    }

    fn order(self) -> &'static str {
        match self {
            Sort::Added => "a.added_at DESC, a.id DESC",
            Sort::Title => "a.sort_title, a.id",
            Sort::Artist => "a.sort_artist, a.year NULLS LAST, a.sort_title, a.id",
            Sort::Year => "a.year DESC NULLS LAST, a.sort_artist, a.id",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumFilter {
    pub sort: Sort,
    pub format: Option<String>,
    /// The first year of a decade (1990 for the 1990s).
    pub decade: Option<i32>,
    pub genre: Option<String>,
    /// From 1.
    pub page: i64,
}

pub async fn albums(pool: &PgPool, libs: &[i64], f: &AlbumFilter) -> sqlx::Result<(Vec<AlbumCard>, i64)> {
    let filter = "a.library_id = ANY($1) AND ($2::text IS NULL OR $2 = ANY(a.formats)) \
         AND ($3::int IS NULL OR (a.year >= $3 AND a.year < $3 + 10)) \
         AND ($4::text IS NULL OR $4 = ANY(a.genres))";
    let page = f.page.max(1);
    // The page's ids first, by index alone; then covers for those rows
    // only (joining first made the planner sort the whole catalog).
    let order = f.sort.order();
    let rows: Vec<AlbumCard> = sqlx::query_as(&format!(
        "WITH page AS MATERIALIZED (SELECT a.id FROM albums a WHERE {filter} ORDER BY {order} LIMIT $5 OFFSET $6) \
         {CARD} JOIN page p ON p.id = a.id ORDER BY {order}"
    ))
    .bind(libs)
    .bind(&f.format)
    .bind(f.decade)
    .bind(&f.genre)
    .bind(PAGE_SIZE)
    .bind((page - 1) * PAGE_SIZE)
    .fetch_all(pool)
    .await?;
    let total: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM albums a WHERE {filter}"))
        .bind(libs)
        .bind(&f.format)
        .bind(f.decade)
        .bind(&f.genre)
        .fetch_one(pool)
        .await?;
    Ok((rows, total))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facets {
    pub formats: Vec<String>,
    pub decades: Vec<i32>,
    /// The most common genres, most common first.
    pub genres: Vec<String>,
}

pub async fn facets(pool: &PgPool, libs: &[i64]) -> sqlx::Result<Facets> {
    let formats = sqlx::query_scalar(
        "SELECT f FROM albums a, unnest(a.formats) f WHERE a.library_id = ANY($1) GROUP BY f ORDER BY count(*) DESC, f",
    )
    .bind(libs)
    .fetch_all(pool)
    .await?;
    let decades = sqlx::query_scalar(
        "SELECT DISTINCT (a.year / 10) * 10 AS d FROM albums a WHERE a.library_id = ANY($1) AND a.year IS NOT NULL ORDER BY d DESC",
    )
    .bind(libs)
    .fetch_all(pool)
    .await?;
    let genres = sqlx::query_scalar(
        "SELECT g FROM albums a, unnest(a.genres) g WHERE a.library_id = ANY($1) \
         GROUP BY g ORDER BY count(*) DESC, g LIMIT 60",
    )
    .bind(libs)
    .fetch_all(pool)
    .await?;
    Ok(Facets { formats, decades, genres })
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ArtistRef {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct TrackRow {
    /// Place in the album's play order (filled in after grouping by disc).
    #[sqlx(default)]
    pub index: i64,
    pub id: i64,
    pub disc: Option<i32>,
    pub number: Option<i32>,
    pub position: Option<i32>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub duration_ms: Option<i64>,
}

impl TrackRow {
    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or("Untitled")
    }

    pub fn number(&self) -> String {
        self.number.or(self.position).map(|n| n.to_string()).unwrap_or_default()
    }

    pub fn duration(&self) -> String {
        self.duration_ms.map(clock).unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscView {
    pub number: i32,
    pub subtitle: Option<String>,
    pub tracks: Vec<TrackRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumPage {
    pub card: AlbumCard,
    pub artists: Vec<ArtistRef>,
    pub compilation: bool,
    pub track_count: i32,
    pub duration_ms: i64,
    pub formats: Vec<String>,
    pub genres: Vec<String>,
    pub discs: Vec<DiscView>,
}

impl AlbumPage {
    /// Show a track's artist only where it differs from the album's.
    pub fn show_artist(&self, t: &TrackRow) -> bool {
        match (&t.artist, &self.card.artist) {
            (Some(a), Some(b)) => fold(a) != fold(b),
            (Some(_), None) => true,
            _ => false,
        }
    }
}

pub async fn album(pool: &PgPool, libs: &[i64], id: i64) -> sqlx::Result<Option<AlbumPage>> {
    type Head = (
        i64,
        Option<String>,
        Option<String>,
        Option<i32>,
        Option<String>,
        Option<String>,
        bool,
        i32,
        i64,
        Vec<String>,
        Vec<String>,
    );
    let head: Option<Head> = sqlx::query_as(
        "SELECT a.id, a.title, a.artist_name, a.year, c.hash, c.accent, a.compilation, a.track_count, a.duration_ms, \
         a.formats, a.genres FROM albums a LEFT JOIN covers c ON c.id = a.cover_id \
         WHERE a.id = $2 AND a.library_id = ANY($1)",
    )
    .bind(libs)
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let Some((id, title, artist, year, cover, accent, compilation, track_count, duration_ms, formats, genres)) = head
    else {
        return Ok(None);
    };
    let artists = sqlx::query_as(
        "SELECT ar.id, ar.name FROM album_artists aa JOIN artists ar ON ar.id = aa.artist_id \
         WHERE aa.album_id = $1 ORDER BY aa.position",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    let subtitles: Vec<(i32, Option<String>)> =
        sqlx::query_as("SELECT number, subtitle FROM discs WHERE album_id = $1 ORDER BY number")
            .bind(id)
            .fetch_all(pool)
            .await?;
    let tracks: Vec<TrackRow> = sqlx::query_as(
        "SELECT id, album_disc AS disc, track_number AS number, album_position AS position, title, artist, duration_ms \
         FROM tracks WHERE album_id = $1 AND missing_since IS NULL ORDER BY album_disc, album_position",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    let mut discs: Vec<DiscView> =
        subtitles.into_iter().map(|(number, subtitle)| DiscView { number, subtitle, tracks: Vec::new() }).collect();
    for (i, mut t) in tracks.into_iter().enumerate() {
        t.index = i as i64;
        let n = t.disc.unwrap_or(1);
        match discs.iter_mut().find(|d| d.number == n) {
            Some(d) => d.tracks.push(t),
            None => discs.push(DiscView { number: n, subtitle: None, tracks: vec![t] }),
        }
    }
    discs.retain(|d| !d.tracks.is_empty());
    Ok(Some(AlbumPage {
        card: AlbumCard { id, title, artist, year, cover, accent },
        artists,
        compilation,
        track_count,
        duration_ms,
        formats,
        genres,
        discs,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ArtistCard {
    pub id: i64,
    pub name: String,
    pub albums: i64,
    pub cover: Option<String>,
    pub accent: Option<String>,
}

/// Album artists with at least one readable album, by sort name. Their
/// picture is their latest album's cover.
pub async fn artists(pool: &PgPool, libs: &[i64], page: i64) -> sqlx::Result<(Vec<ArtistCard>, i64)> {
    let page = page.max(1);
    let rows = sqlx::query_as(
        "WITH la AS ( \
           SELECT artist_id, sum(albums)::bigint AS albums FROM library_artists \
           WHERE library_id = ANY($1) GROUP BY artist_id), \
         listed AS ( \
           SELECT ar.id, ar.name, ar.sort_key, la.albums FROM la JOIN artists ar ON ar.id = la.artist_id \
           ORDER BY ar.sort_key, ar.id LIMIT $2 OFFSET $3) \
         SELECT l.id, l.name, l.albums, pic.hash AS cover, pic.accent FROM listed l \
         LEFT JOIN LATERAL ( \
           SELECT c.hash, c.accent FROM album_artists aa JOIN albums a ON a.id = aa.album_id \
           JOIN covers c ON c.id = a.cover_id \
           WHERE aa.artist_id = l.id AND a.library_id = ANY($1) ORDER BY a.year DESC NULLS LAST, a.id DESC LIMIT 1 \
         ) pic ON true ORDER BY l.sort_key, l.id",
    )
    .bind(libs)
    .bind(PAGE_SIZE)
    .bind((page - 1) * PAGE_SIZE)
    .fetch_all(pool)
    .await?;
    let total: i64 =
        sqlx::query_scalar("SELECT count(DISTINCT artist_id) FROM library_artists WHERE library_id = ANY($1)")
            .bind(libs)
            .fetch_one(pool)
            .await?;
    Ok((rows, total))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistPage {
    pub id: i64,
    pub name: String,
    pub cover: Option<String>,
    pub accent: Option<String>,
    pub albums: Vec<AlbumCard>,
    pub appears_on: Vec<AlbumCard>,
    pub track_count: i64,
}

pub async fn artist(pool: &PgPool, libs: &[i64], id: i64) -> sqlx::Result<Option<ArtistPage>> {
    let name: Option<String> =
        sqlx::query_scalar("SELECT name FROM artists WHERE id = $1").bind(id).fetch_optional(pool).await?;
    let Some(name) = name else { return Ok(None) };
    let albums: Vec<AlbumCard> = sqlx::query_as(&format!(
        "{CARD} JOIN album_artists aa ON aa.album_id = a.id \
         WHERE aa.artist_id = $2 AND a.library_id = ANY($1) ORDER BY a.year DESC NULLS LAST, a.sort_title"
    ))
    .bind(libs)
    .bind(id)
    .fetch_all(pool)
    .await?;
    let appears_on: Vec<AlbumCard> = sqlx::query_as(&format!(
        "{CARD} WHERE a.library_id = ANY($1) AND a.id IN ( \
           SELECT t.album_id FROM track_artists ta JOIN tracks t ON t.id = ta.track_id \
           WHERE ta.artist_id = $2 AND t.missing_since IS NULL) \
         AND NOT EXISTS (SELECT 1 FROM album_artists aa WHERE aa.album_id = a.id AND aa.artist_id = $2) \
         ORDER BY a.year DESC NULLS LAST, a.sort_title"
    ))
    .bind(libs)
    .bind(id)
    .fetch_all(pool)
    .await?;
    let track_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM track_artists ta JOIN tracks t ON t.id = ta.track_id \
         WHERE ta.artist_id = $2 AND t.library_id = ANY($1) AND t.missing_since IS NULL",
    )
    .bind(libs)
    .bind(id)
    .fetch_one(pool)
    .await?;
    if albums.is_empty() && appears_on.is_empty() {
        return Ok(None);
    }
    let pic = albums.iter().chain(&appears_on).find(|a| a.cover.is_some());
    Ok(Some(ArtistPage {
        id,
        name,
        cover: pic.and_then(|a| a.cover.clone()),
        accent: pic.and_then(|a| a.accent.clone()),
        albums,
        appears_on,
        track_count,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct TrackHit {
    pub id: i64,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album_id: Option<i64>,
    pub album: Option<String>,
    pub cover: Option<String>,
    pub accent: Option<String>,
    pub duration_ms: Option<i64>,
}

impl TrackHit {
    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or("Untitled")
    }

    pub fn duration(&self) -> String {
        self.duration_ms.map(clock).unwrap_or_default()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Results {
    pub artists: Vec<ArtistCard>,
    pub albums: Vec<AlbumCard>,
    pub tracks: Vec<TrackHit>,
}

impl Results {
    pub fn is_empty(&self) -> bool {
        self.artists.is_empty() && self.albums.is_empty() && self.tracks.is_empty()
    }
}

/// The searchable words of a folded text: runs of letters and digits, at
/// most 40 characters. The scanner's vocabulary and queries split alike.
pub fn words(folded: &str) -> impl Iterator<Item = String> + '_ {
    folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && w.chars().count() <= 40)
        .map(str::to_string)
}

/// A query, folded like names are: its words and the whole text for
/// ranking by similarity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub words: Vec<String>,
    pub text: String,
}

impl Query {
    pub fn parse(q: &str) -> Option<Query> {
        let folded = fold(q);
        let words: Vec<String> = words(&folded).take(8).collect();
        if words.is_empty() {
            return None;
        }
        Some(Query { words, text: folded.chars().take(100).collect() })
    }

    /// Every word as a prefix: `beat:* & lov:*`.
    pub fn all_prefixes(&self) -> String {
        self.words.iter().map(|w| format!("{w}:*")).collect::<Vec<_>>().join(" & ")
    }

    /// How many edits a typo in this word may have: none below three
    /// letters, one up to four, two from five.
    pub fn edits(word: &str) -> i32 {
        match word.chars().count() {
            0..=2 => 0,
            3..=4 => 1,
            _ => 2,
        }
    }

    /// Every word as a prefix or one of its near words:
    /// `(northrn:* | northern) & (lihgts:* | lights)`.
    pub fn forgiving(&self, near: &[Vec<String>]) -> String {
        self.words
            .iter()
            .zip(near)
            .map(|(w, alts)| {
                let mut parts = vec![format!("{w}:*")];
                parts.extend(alts.iter().filter(|a| *a != w).cloned());
                format!("({})", parts.join(" | "))
            })
            .collect::<Vec<_>>()
            .join(" & ")
    }
}

/// Words of the reader's libraries within a few edits of `word`.
async fn near_words(tx: &mut sqlx::PgConnection, libs: &[i64], word: &str) -> sqlx::Result<Vec<String>> {
    let k = Query::edits(word);
    if k == 0 {
        return Ok(Vec::new());
    }
    let len = word.chars().count() as i32;
    sqlx::query_scalar(
        "SELECT word FROM (SELECT DISTINCT word FROM search_words WHERE library_id = ANY($1) \
           AND length(word) BETWEEN $3 AND $4 AND levenshtein_less_equal(word, $2, $5) <= $5) w \
         ORDER BY levenshtein(word, $2), word LIMIT 8",
    )
    .bind(libs)
    .bind(word)
    .bind(len - k)
    .bind(len + k)
    .bind(k)
    .fetch_all(&mut *tx)
    .await
}

/// Most candidates a search ranks per kind. A broad prefix ("th") can
/// match half the catalog; ranking takes the first indexed matches, and
/// the next keystroke narrows them.
const CANDIDATES: i64 = 300;

/// Search tracks, albums and artists. Every word must match, as a prefix
/// or as a near word (a typo); exact prefix matches rank first, then by
/// similarity to the whole query.
pub async fn search(pool: &PgPool, libs: &[i64], q: &str) -> sqlx::Result<Results> {
    let Some(query) = Query::parse(q) else { return Ok(Results::default()) };
    let mut tx = pool.begin().await?;
    let mut near = Vec::with_capacity(query.words.len());
    for w in &query.words {
        near.push(near_words(&mut tx, libs, w).await?);
    }
    let (matching, exact, text) = (query.forgiving(&near), query.all_prefixes(), query.text.clone());

    let artists = sqlx::query_as(
        "WITH c AS ( \
           SELECT ar.id, ar.name, ar.sort_key, ar.search_text, ar.search_vec FROM artists ar \
           WHERE ar.search_vec @@ to_tsquery('simple', $2) AND EXISTS ( \
             SELECT 1 FROM track_artists ta JOIN tracks t ON t.id = ta.track_id \
             WHERE ta.artist_id = ar.id AND t.library_id = ANY($1) AND t.missing_since IS NULL) \
           LIMIT $5), \
         hits AS ( \
           SELECT c.id, c.name, c.sort_key, (c.search_vec @@ to_tsquery('simple', $3)) AS exact, \
             word_similarity($4, c.search_text) AS sim FROM c ORDER BY exact DESC, sim DESC, c.sort_key LIMIT 6) \
         SELECT h.id, h.name, \
           (SELECT count(DISTINCT t.album_id) FROM track_artists ta JOIN tracks t ON t.id = ta.track_id \
            WHERE ta.artist_id = h.id AND t.library_id = ANY($1) AND t.missing_since IS NULL) AS albums, \
           pic.hash AS cover, pic.accent FROM hits h \
         LEFT JOIN LATERAL ( \
           SELECT cv.hash, cv.accent FROM track_artists ta JOIN tracks t ON t.id = ta.track_id \
           JOIN albums a ON a.id = t.album_id JOIN covers cv ON cv.id = a.cover_id \
           WHERE ta.artist_id = h.id AND a.library_id = ANY($1) ORDER BY a.year DESC NULLS LAST LIMIT 1 \
         ) pic ON true ORDER BY h.exact DESC, h.sim DESC, h.sort_key",
    )
    .bind(libs)
    .bind(&matching)
    .bind(&exact)
    .bind(&text)
    .bind(CANDIDATES)
    .fetch_all(&mut *tx)
    .await?;
    let albums = sqlx::query_as(
        "WITH c AS ( \
           SELECT a.id, a.title, a.artist_name, a.year, a.cover_id, a.sort_title, a.search_text, a.search_vec \
           FROM albums a WHERE a.library_id = ANY($1) AND a.search_vec @@ to_tsquery('simple', $2) LIMIT $5) \
         SELECT c.id, c.title, c.artist_name AS artist, c.year, cv.hash AS cover, cv.accent \
         FROM c LEFT JOIN covers cv ON cv.id = c.cover_id \
         ORDER BY (c.search_vec @@ to_tsquery('simple', $3)) DESC, word_similarity($4, c.search_text) DESC, \
           c.sort_title LIMIT 12",
    )
    .bind(libs)
    .bind(&matching)
    .bind(&exact)
    .bind(&text)
    .bind(CANDIDATES)
    .fetch_all(&mut *tx)
    .await?;
    let tracks = sqlx::query_as(
        "WITH c AS ( \
           SELECT t.id, t.title, t.artist, t.album_id, t.duration_ms, t.search_text, t.search_vec FROM tracks t \
           WHERE t.library_id = ANY($1) AND t.missing_since IS NULL AND t.search_vec @@ to_tsquery('simple', $2) \
           LIMIT $5) \
         SELECT c.id, c.title, c.artist, c.album_id, a.title AS album, cv.hash AS cover, cv.accent, c.duration_ms \
         FROM c LEFT JOIN albums a ON a.id = c.album_id LEFT JOIN covers cv ON cv.id = a.cover_id \
         ORDER BY (c.search_vec @@ to_tsquery('simple', $3)) DESC, word_similarity($4, c.search_text) DESC, c.title \
         LIMIT 20",
    )
    .bind(libs)
    .bind(&matching)
    .bind(&exact)
    .bind(&text)
    .bind(CANDIDATES)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Results { artists, albums, tracks })
}

/// Facets change only when a scan finishes: kept per set of readable
/// libraries until the next finished scan.
#[derive(Default)]
pub struct FacetCache {
    inner: std::sync::Mutex<(i64, std::collections::HashMap<Vec<i64>, Facets>)>,
}

pub async fn facets_cached(pool: &PgPool, cache: &FacetCache, libs: &[i64]) -> sqlx::Result<Facets> {
    let version: i64 =
        sqlx::query_scalar("SELECT coalesce(max(id), 0) FROM scans WHERE state = 'done'").fetch_one(pool).await?;
    {
        let g = cache.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.0 == version
            && let Some(f) = g.1.get(libs)
        {
            return Ok(f.clone());
        }
    }
    let f = facets(pool, libs).await?;
    let mut g = cache.inner.lock().unwrap_or_else(|e| e.into_inner());
    if g.0 != version || g.1.len() >= 64 {
        *g = (version, std::collections::HashMap::new());
    }
    g.1.insert(libs.to_vec(), f.clone());
    Ok(f)
}

/// Whether a cover belongs to an album the reader may see.
pub async fn cover_readable(pool: &PgPool, libs: &[i64], hash: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM albums a JOIN covers c ON c.id = a.cover_id \
         WHERE c.hash = $2 AND a.library_id = ANY($1))",
    )
    .bind(libs)
    .bind(hash)
    .fetch_one(pool)
    .await
}

/// `3:07`, `1:02:45`.
pub fn clock(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// `48 min`, `1 h 12 min`; under a minute, `42 s`.
pub fn length(ms: i64) -> String {
    if ms < 60_000 {
        return format!("{} s", ms.max(0) / 1000);
    }
    let m = (ms + 30_000) / 60_000;
    if m >= 60 { format!("{} h {} min", m / 60, m % 60) } else { format!("{m} min") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_fold_into_words() {
        let q = Query::parse("Beyoncé  Lov").unwrap();
        assert_eq!(q.words, ["beyonce", "lov"]);
        assert_eq!(q.text, "beyonce lov");
        assert_eq!(q.all_prefixes(), "beyonce:* & lov:*");
        assert_eq!(Query::parse("AC/DC").unwrap().words, ["ac", "dc"]);
        assert_eq!(Query::parse("  !!! "), None);
        let hostile = Query::parse("'); DROP TABLE tracks; --").unwrap();
        assert!(hostile.words.iter().all(|w| w.chars().all(char::is_alphanumeric)));
        assert!(Query::parse(&"word ".repeat(50)).unwrap().words.len() <= 8);
    }

    #[test]
    fn typos_widen_each_word() {
        assert_eq!((Query::edits("ab"), Query::edits("abba"), Query::edits("lihgts")), (0, 1, 2));
        let q = Query::parse("northrn lihgts").unwrap();
        let near = [vec!["northern".to_string()], vec!["lights".to_string(), "lihgts".to_string()]];
        assert_eq!(q.forgiving(&near), "(northrn:* | northern) & (lihgts:* | lights)");
        assert_eq!(Query::parse("ab").unwrap().forgiving(&[vec![]]), "(ab:*)");
    }

    #[test]
    fn durations() {
        assert_eq!(clock(187_400), "3:07");
        assert_eq!(clock(3_765_000), "1:02:45");
        assert_eq!(clock(-5), "0:00");
        assert_eq!(length(48 * 60_000 + 10_000), "48 min");
        assert_eq!(length(72 * 60_000), "1 h 12 min");
        assert_eq!(length(8_000), "8 s");
    }
}
