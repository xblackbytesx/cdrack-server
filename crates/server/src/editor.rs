//! The editor (phase 2 step 3): the owner's selection, the batch form and
//! helpers that stage changes into a draft, and the review of a changeset
//! (per-track before and after, and what happens to albums).
//!
//! Only tracks in libraries the account owns can be selected; everything
//! here starts from that.

use std::collections::{HashMap, HashSet};

use cdrack_core::album::{self, Placed};
use cdrack_core::editor::{self, Effect, Shared};
use cdrack_core::model::Track;
use cdrack_core::overlay::{Field, FieldEdit, Overlay, Value, effective, value_of};
use cdrack_core::tags::TagBag;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};

use crate::changesets::{self, Change, ChangesetError};

/// The most tracks one selection holds (a whole large box set fits).
pub const MAX_SELECTION: i64 = 5000;

type Result<T> = std::result::Result<T, ChangesetError>;

// ---------------------------------------------------------------------------
// The selection.

/// Of `ids`, the present tracks in libraries the user owns.
pub async fn owned_among(pool: &PgPool, user: i64, ids: &[i64]) -> sqlx::Result<HashSet<i64>> {
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let rows: Vec<i64> = sqlx::query_scalar(
        "SELECT t.id FROM tracks t JOIN libraries l ON l.id = t.library_id \
         WHERE t.id = ANY($1) AND l.owner_id = $2 AND t.missing_since IS NULL",
    )
    .bind(ids)
    .bind(user)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}

/// Of `ids`, the ones in the user's selection.
pub async fn selected_among(pool: &PgPool, user: i64, ids: &[i64]) -> sqlx::Result<HashSet<i64>> {
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let rows: Vec<i64> =
        sqlx::query_scalar("SELECT track_id FROM selections WHERE user_id = $1 AND track_id = ANY($2)")
            .bind(user)
            .bind(ids)
            .fetch_all(pool)
            .await?;
    Ok(rows.into_iter().collect())
}

/// How many tracks the user has selected (in libraries they still own).
pub async fn count(pool: &PgPool, user: i64) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "SELECT count(*) FROM selections s JOIN tracks t ON t.id = s.track_id \
         JOIN libraries l ON l.id = t.library_id WHERE s.user_id = $1 AND l.owner_id = $1",
    )
    .bind(user)
    .fetch_one(pool)
    .await
}

/// Add tracks to the selection: only present tracks in libraries the user
/// owns, up to `MAX_SELECTION`. With `replace`, the selection starts over.
/// Returns the new count.
pub async fn select(pool: &PgPool, user: i64, ids: &[i64], replace: bool) -> sqlx::Result<i64> {
    let mut tx = pool.begin().await?;
    if replace {
        sqlx::query("DELETE FROM selections WHERE user_id = $1").bind(user).execute(&mut *tx).await?;
    }
    sqlx::query(
        "INSERT INTO selections (user_id, track_id) \
         SELECT $1, t.id FROM tracks t JOIN libraries l ON l.id = t.library_id \
         WHERE t.id = ANY($2) AND l.owner_id = $1 AND t.missing_since IS NULL \
         AND (SELECT count(*) FROM selections WHERE user_id = $1) < $3 \
         ORDER BY t.id LIMIT $3 ON CONFLICT DO NOTHING",
    )
    .bind(user)
    .bind(ids)
    .bind(MAX_SELECTION)
    .execute(&mut *tx)
    .await?;
    // The LIMIT above caps one insert; trim anything past the cap.
    sqlx::query(
        "DELETE FROM selections WHERE user_id = $1 AND track_id IN ( \
           SELECT track_id FROM selections WHERE user_id = $1 ORDER BY added_at, track_id OFFSET $2)",
    )
    .bind(user)
    .bind(MAX_SELECTION)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    count(pool, user).await
}

/// The present tracks of these albums (the owner check is `select`'s).
pub async fn album_tracks(pool: &PgPool, albums: &[i64]) -> sqlx::Result<Vec<i64>> {
    if albums.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_scalar("SELECT id FROM tracks WHERE album_id = ANY($1) AND missing_since IS NULL ORDER BY id")
        .bind(albums)
        .fetch_all(pool)
        .await
}

pub async fn deselect(pool: &PgPool, user: i64, ids: &[i64]) -> sqlx::Result<i64> {
    sqlx::query("DELETE FROM selections WHERE user_id = $1 AND track_id = ANY($2)")
        .bind(user)
        .bind(ids)
        .execute(pool)
        .await?;
    count(pool, user).await
}

pub async fn clear(pool: &PgPool, user: i64) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM selections WHERE user_id = $1").bind(user).execute(pool).await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Tracks as the editor sees them.

/// A track with its file's values, the overlay, and what the catalog shows.
#[derive(Debug, Clone)]
pub struct EditTrack {
    pub id: i64,
    /// Root id and path, as grouping keys them (`<root>/<path>`).
    pub key: String,
    pub path: String,
    pub file: Track,
    pub overlay: Overlay,
    pub now: Track,
    pub album: Option<String>,
    pub disc: Option<i32>,
    pub position: Option<i32>,
}

impl EditTrack {
    pub fn file_name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    pub fn title(&self) -> &str {
        self.now.title.as_deref().unwrap_or("Untitled")
    }
}

#[derive(sqlx::FromRow)]
struct TrackRow {
    id: i64,
    root_id: i64,
    path: String,
    tags: Json<Vec<TagBag>>,
    album: Option<String>,
    album_disc: Option<i32>,
    album_position: Option<i32>,
}

const TRACK_COLS: &str = "t.id, t.root_id, t.path, t.tags, a.title AS album, t.album_disc, t.album_position";

async fn overlays(conn: &mut PgConnection, ids: &[i64]) -> sqlx::Result<HashMap<i64, Overlay>> {
    let rows: Vec<(i64, String, Option<serde_json::Value>)> =
        sqlx::query_as("SELECT track_id, field, value FROM overlays WHERE track_id = ANY($1)")
            .bind(ids)
            .fetch_all(&mut *conn)
            .await?;
    let mut by: HashMap<i64, Vec<(String, Option<serde_json::Value>)>> = HashMap::new();
    for (id, f, v) in rows {
        by.entry(id).or_default().push((f, v));
    }
    Ok(by
        .into_iter()
        .map(|(id, rows)| (id, Overlay::from_rows(rows.iter().map(|(f, v)| (f.as_str(), v.as_ref()))).0))
        .collect())
}

async fn build(conn: &mut PgConnection, rows: Vec<TrackRow>) -> sqlx::Result<Vec<EditTrack>> {
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let mut ov = overlays(conn, &ids).await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let overlay = ov.remove(&r.id).unwrap_or_default();
            let file = Track::from_tags(&r.tags.0);
            let now = effective(&r.tags.0, &overlay, &r.path);
            EditTrack {
                id: r.id,
                key: format!("{}/{}", r.root_id, r.path),
                path: r.path,
                file,
                overlay,
                now,
                album: r.album,
                disc: r.album_disc,
                position: r.album_position,
            }
        })
        .collect())
}

/// What the owner selected, in play order (album, disc, position).
#[derive(Debug, Clone)]
pub struct Selection {
    pub library: i64,
    pub tracks: Vec<EditTrack>,
}

#[derive(Debug, thiserror::Error)]
pub enum SelectionError {
    #[error("Nothing is selected.")]
    Empty,
    #[error("The selection spans {0} libraries; edit one library at a time.")]
    Libraries(usize),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

pub async fn load_selection(pool: &PgPool, user: i64) -> std::result::Result<Selection, SelectionError> {
    let mut conn = pool.acquire().await?;
    let libraries: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT t.library_id FROM selections s JOIN tracks t ON t.id = s.track_id \
         JOIN libraries l ON l.id = t.library_id \
         WHERE s.user_id = $1 AND l.owner_id = $1 AND t.missing_since IS NULL",
    )
    .bind(user)
    .fetch_all(&mut *conn)
    .await?;
    let library = match libraries.as_slice() {
        [] => return Err(SelectionError::Empty),
        [one] => *one,
        many => return Err(SelectionError::Libraries(many.len())),
    };
    let rows: Vec<TrackRow> = sqlx::query_as(&format!(
        "SELECT {TRACK_COLS} FROM selections s JOIN tracks t ON t.id = s.track_id \
         LEFT JOIN albums a ON a.id = t.album_id \
         WHERE s.user_id = $1 AND t.library_id = $2 AND t.missing_since IS NULL \
         ORDER BY a.sort_title, a.id, t.album_disc, t.album_position, t.path"
    ))
    .bind(user)
    .bind(library)
    .fetch_all(&mut *conn)
    .await?;
    Ok(Selection { library, tracks: build(&mut conn, rows).await? })
}

/// One field of the batch form.
#[derive(Debug, Clone)]
pub struct FieldRow {
    pub field: Field,
    pub label: &'static str,
    /// What the input starts with: the shared value, or empty.
    pub shown: String,
    pub several: bool,
    /// Some selected track has an edit on this field (so "back to the
    /// file's value" means something).
    pub edited: bool,
}

impl FieldRow {
    pub fn name(&self) -> &'static str {
        self.field.name()
    }

    pub fn is_list(&self) -> bool {
        self.field.kind() == cdrack_core::overlay::Kind::List
    }

    pub fn is_number(&self) -> bool {
        self.field.kind() == cdrack_core::overlay::Kind::Number
    }

    pub fn is_flag(&self) -> bool {
        self.field.kind() == cdrack_core::overlay::Kind::Flag
    }
}

/// The form's fields in the order it shows them: the track, the album, sorting.
pub const FORM_FIELDS: [Field; 17] = [
    Field::Title,
    Field::Artists,
    Field::TrackNumber,
    Field::TrackTotal,
    Field::Album,
    Field::AlbumArtists,
    Field::DiscNumber,
    Field::DiscTotal,
    Field::DiscSubtitle,
    Field::Date,
    Field::OriginalDate,
    Field::Genres,
    Field::Compilation,
    Field::SortTitle,
    Field::SortArtist,
    Field::SortAlbum,
    Field::SortAlbumArtist,
];

pub fn field_rows(sel: &Selection) -> Vec<FieldRow> {
    FORM_FIELDS
        .iter()
        .map(|&field| {
            let (shown, several) = match editor::shared(sel.tracks.iter().map(|t| &t.now), field) {
                Shared::Same(Some(v)) => (editor::show(&v), false),
                Shared::Same(None) => (String::new(), false),
                Shared::Several => (String::new(), true),
            };
            let edited = sel.tracks.iter().any(|t| t.overlay.get(field).is_some());
            FieldRow { field, label: editor::label(field), shown, several, edited }
        })
        .collect()
}

/// A field the form could not take, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormError {
    pub field: Field,
    pub message: String,
}

/// Turn the submitted form into changes for every selected track. Per field
/// `v_<name>` is the input and `s_<name>` what it showed; `a_<name>` is
/// `clear` or `file` (back to the file's value). An input left as shown,
/// or emptied, changes nothing: clearing is its own choice.
pub fn form_changes(
    sel: &Selection,
    form: &HashMap<String, String>,
) -> std::result::Result<Vec<(i64, Field, FieldEdit)>, Vec<FormError>> {
    let mut edits: Vec<(Field, FieldEdit)> = Vec::new();
    let mut errors = Vec::new();
    for field in FORM_FIELDS {
        let name = field.name();
        let get = |p: &str| form.get(&format!("{p}_{name}")).map(|s| s.trim()).unwrap_or("");
        match get("a") {
            "clear" => edits.push((field, FieldEdit::Clear)),
            "file" => edits.push((field, FieldEdit::Unset)),
            _ => {
                let (typed, shown) = (get("v"), get("s"));
                if typed.is_empty() || typed == shown {
                    continue;
                }
                match editor::parse(field, typed) {
                    Ok(v) => edits.push((field, FieldEdit::Set(v))),
                    Err(e) => errors.push(FormError { field, message: e.to_string() }),
                }
            }
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(sel.tracks.iter().flat_map(|t| edits.iter().map(|(f, e)| (t.id, *f, e.clone()))).collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Helper {
    NumberByOrder,
    TitlesFromFileNames,
    AlbumArtistFromArtist,
    /// Drop the uploaded cover: back to the files' cover.
    CoverFromFiles,
}

impl Helper {
    pub fn parse(s: &str) -> Option<Helper> {
        match s {
            "number" => Some(Helper::NumberByOrder),
            "titles" => Some(Helper::TitlesFromFileNames),
            "album-artist" => Some(Helper::AlbumArtistFromArtist),
            "cover-from-files" => Some(Helper::CoverFromFiles),
            _ => None,
        }
    }
}

/// The changes a helper stages for the selection.
pub fn helper_changes(sel: &Selection, helper: Helper) -> Vec<(i64, Field, FieldEdit)> {
    match helper {
        Helper::NumberByOrder => {
            let discs: Vec<u32> = sel.tracks.iter().map(|t| t.now.disc_number.unwrap_or(1)).collect();
            sel.tracks
                .iter()
                .zip(editor::numbers_by_order(&discs))
                .map(|(t, n)| (t.id, Field::TrackNumber, FieldEdit::Set(Value::Number(n))))
                .collect()
        }
        Helper::TitlesFromFileNames => sel
            .tracks
            .iter()
            .filter_map(|t| {
                editor::title_from_file(&t.file, &t.overlay, &t.path).map(|v| (t.id, Field::Title, FieldEdit::Set(v)))
            })
            .collect(),
        Helper::CoverFromFiles => sel
            .tracks
            .iter()
            .filter(|t| t.overlay.get(Field::Cover).is_some())
            .map(|t| (t.id, Field::Cover, FieldEdit::Unset))
            .collect(),
        Helper::AlbumArtistFromArtist => sel
            .tracks
            .iter()
            .filter_map(|t| {
                editor::album_artists_from_artists(&t.now).map(|v| (t.id, Field::AlbumArtists, FieldEdit::Set(v)))
            })
            .collect(),
    }
}

// ---------------------------------------------------------------------------
// Covers.

#[derive(Debug, thiserror::Error)]
pub enum UploadError {
    #[error("That file is not an image CDRack can use: JPEG, PNG or WebP, up to 50 MB and 12000 pixels a side.")]
    Image,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// Keep an uploaded cover: decoded with the scan's limits (decision 29),
/// thumbnails made in the cache, the bytes stored in the database. Returns
/// its hash. The same image uploaded twice is stored once.
pub async fn upload_cover(
    pool: &PgPool,
    cache_dir: &std::path::Path,
    user: i64,
    bytes: Vec<u8>,
) -> std::result::Result<String, UploadError> {
    let cache = cache_dir.to_path_buf();
    let (made, bytes) = tokio::task::spawn_blocking(move || (crate::art::make(&cache, &bytes), bytes))
        .await
        .map_err(|_| UploadError::Image)?;
    let cover = made.map_err(|e| {
        tracing::info!(error = %format!("{e:#}"), "cover upload refused");
        UploadError::Image
    })?;
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO uploaded_covers (hash, bytes, width, height, uploaded_by) VALUES ($1, $2, $3, $4, $5)          ON CONFLICT (hash) DO NOTHING",
    )
    .bind(&cover.hash)
    .bind(&bytes)
    .bind(cover.width as i32)
    .bind(cover.height as i32)
    .bind(user)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO covers (hash, width, height, accent) VALUES ($1, $2, $3, $4) ON CONFLICT (hash) DO NOTHING",
    )
    .bind(&cover.hash)
    .bind(cover.width as i32)
    .bind(cover.height as i32)
    .bind(&cover.accent)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(cover.hash)
}

/// A cover the user may see before it is applied: one they uploaded, or
/// one an overlay in a library they own names.
pub async fn may_preview(pool: &PgPool, user: i64, hash: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM uploaded_covers WHERE hash = $1 AND uploaded_by = $2)          OR EXISTS (SELECT 1 FROM overlays o JOIN tracks t ON t.id = o.track_id            JOIN libraries l ON l.id = t.library_id            WHERE o.field = 'cover' AND o.value = to_jsonb($1::text) AND l.owner_id = $2)",
    )
    .bind(hash)
    .bind(user)
    .fetch_one(pool)
    .await
}

/// The covers the selected tracks' albums show now (distinct).
pub async fn selection_covers(pool: &PgPool, sel: &Selection) -> sqlx::Result<Vec<String>> {
    let ids: Vec<i64> = sel.tracks.iter().map(|t| t.id).collect();
    sqlx::query_scalar(
        "SELECT c.hash FROM tracks t JOIN albums a ON a.id = t.album_id JOIN covers c ON c.id = a.cover_id          WHERE t.id = ANY($1) GROUP BY c.hash ORDER BY min(t.id) LIMIT 12",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await
}

/// Set an uploaded cover on every selected track.
pub fn cover_changes(sel: &Selection, hash: &str) -> Vec<(i64, Field, FieldEdit)> {
    sel.tracks.iter().map(|t| (t.id, Field::Cover, FieldEdit::Set(Value::Text(hash.to_string())))).collect()
}

/// The user's open draft in a library (not a revert), or a new one.
pub async fn open_draft(pool: &PgPool, user: i64, library: i64) -> Result<i64> {
    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT c.id FROM changesets c JOIN libraries l ON l.id = c.library_id \
         WHERE c.library_id = $1 AND l.owner_id = $2 AND c.state = 'draft' AND c.reverts IS NULL \
         ORDER BY c.id DESC LIMIT 1",
    )
    .bind(library)
    .bind(user)
    .fetch_optional(pool)
    .await?;
    match existing {
        Some(id) => Ok(id),
        None => changesets::create(pool, user, library, None).await,
    }
}

// ---------------------------------------------------------------------------
// The review.

#[derive(Debug, Clone)]
pub struct FieldDiff {
    pub field: Field,
    pub label: &'static str,
    pub before: String,
    pub after: String,
    /// `set`, `clear` or `unset` (back to the file's value).
    pub edit: &'static str,
}

#[derive(Debug, Clone)]
pub struct TrackDiff {
    pub id: i64,
    pub title: String,
    pub file_name: String,
    pub album: Option<String>,
    pub fields: Vec<FieldDiff>,
}

#[derive(Debug, Clone)]
pub struct Review {
    pub changeset: changesets::Summary,
    pub library: i64,
    pub tracks: Vec<TrackDiff>,
    /// The same change on several tracks shows once.
    pub groups: Vec<ChangeGroup>,
    /// What happens to albums (drafts only).
    pub effects: Vec<String>,
    /// Changes whose track is no longer present.
    pub missing: usize,
}

/// One change (field, before, after) and the tracks it is on.
#[derive(Debug, Clone)]
pub struct ChangeGroup {
    pub label: &'static str,
    pub field: Field,
    pub before: String,
    pub after: String,
    pub edit: &'static str,
    /// Track id, title, file name and album.
    pub tracks: Vec<(i64, String, String, Option<String>)>,
}

impl ChangeGroup {
    pub fn is_cover(&self) -> bool {
        self.field == Field::Cover
    }

    /// The changes' keys, for removing the group from a draft.
    pub fn keys(&self) -> Vec<String> {
        self.tracks.iter().map(|t| format!("{}:{}", t.0, self.field.name())).collect()
    }
}

/// Fold per-track diffs into groups, in form order, tracks in play order.
pub fn group_changes(tracks: &[TrackDiff]) -> Vec<ChangeGroup> {
    let mut groups: Vec<ChangeGroup> = Vec::new();
    for t in tracks {
        for f in &t.fields {
            let row = (t.id, t.title.clone(), t.file_name.clone(), t.album.clone());
            match groups
                .iter_mut()
                .find(|g| g.field == f.field && g.before == f.before && g.after == f.after && g.edit == f.edit)
            {
                Some(g) => g.tracks.push(row),
                None => groups.push(ChangeGroup {
                    label: f.label,
                    field: f.field,
                    before: f.before.clone(),
                    after: f.after.clone(),
                    edit: f.edit,
                    tracks: vec![row],
                }),
            }
        }
    }
    // Stable: within a field, the order tracks first appeared.
    groups.sort_by_key(|g| FORM_FIELDS.iter().position(|x| *x == g.field).unwrap_or(FORM_FIELDS.len()));
    groups
}

/// MusicBrainz ids in a review read as the artist they were matched to,
/// `Name (id)` (decision 94), so the owner sees what the ids say.
async fn name_ids(pool: &PgPool, library: i64, groups: &mut [ChangeGroup]) -> sqlx::Result<()> {
    let is_ids = |f: Field| matches!(f, Field::ArtistIds | Field::AlbumArtistIds);
    let ids: Vec<String> = groups
        .iter()
        .filter(|g| is_ids(g.field))
        .flat_map(|g| [g.before.clone(), g.after.clone()])
        .flat_map(|s| s.split(editor::LIST_SEPARATOR).map(str::to_string).collect::<Vec<_>>())
        .filter(|s| !s.is_empty())
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let names: HashMap<String, String> = sqlx::query_as::<_, (String, String)>(
        "SELECT DISTINCT ON (m.mbid) m.mbid, a.name FROM artist_matches m JOIN artists a ON a.id = m.artist_id \
         WHERE m.library_id = $1 AND m.mbid = ANY($2) ORDER BY m.mbid, a.name",
    )
    .bind(library)
    .bind(&ids)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();
    let named = |s: &str| {
        s.split(editor::LIST_SEPARATOR)
            .map(|id| match names.get(id) {
                Some(n) => format!("{n} ({id})"),
                None => id.to_string(),
            })
            .collect::<Vec<_>>()
            .join(editor::LIST_SEPARATOR)
    };
    for g in groups.iter_mut().filter(|g| is_ids(g.field)) {
        g.before = named(&g.before);
        g.after = named(&g.after);
    }
    Ok(())
}

fn shown(v: &Option<Value>) -> String {
    v.as_ref().map(editor::show).unwrap_or_default()
}

/// Everything the review page shows for a changeset the user can see.
pub async fn review(pool: &PgPool, user: i64, id: i64) -> Result<Review> {
    let changes = changesets::changes(pool, user, id).await?;
    let (summary, library) = changesets::summary(pool, user, id).await?;
    let mut conn = pool.acquire().await?;
    let ids: Vec<i64> = {
        let mut v: Vec<i64> = changes.iter().map(|c| c.track_id).collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let rows: Vec<TrackRow> = sqlx::query_as(&format!(
        "SELECT {TRACK_COLS} FROM tracks t LEFT JOIN albums a ON a.id = t.album_id \
         WHERE t.id = ANY($1) AND t.library_id = $2 AND t.missing_since IS NULL \
         ORDER BY a.sort_title, a.id, t.album_disc, t.album_position, t.path"
    ))
    .bind(&ids)
    .bind(library)
    .fetch_all(&mut *conn)
    .await?;
    let tracks = build(&mut conn, rows).await?;
    let mut by_track: HashMap<i64, Vec<&Change>> = HashMap::new();
    for c in &changes {
        by_track.entry(c.track_id).or_default().push(c);
    }
    let missing = changes.iter().filter(|c| !tracks.iter().any(|t| t.id == c.track_id)).count();
    let diffs: Vec<TrackDiff> = tracks
        .iter()
        .map(|t| {
            let mut fields: Vec<FieldDiff> = by_track
                .get(&t.id)
                .into_iter()
                .flatten()
                .map(|c| {
                    let (after, edit) = match &c.edit {
                        FieldEdit::Set(v) => (editor::show(v), "set"),
                        FieldEdit::Clear => (String::new(), "clear"),
                        FieldEdit::Unset => (shown(&value_of(&t.file, c.field)), "unset"),
                    };
                    FieldDiff { field: c.field, label: editor::label(c.field), before: shown(&c.before), after, edit }
                })
                .collect();
            fields.sort_by_key(|f| FORM_FIELDS.iter().position(|x| *x == f.field).unwrap_or(FORM_FIELDS.len()));
            TrackDiff {
                id: t.id,
                title: t.title().to_string(),
                file_name: t.file_name().to_string(),
                album: t.album.clone(),
                fields,
            }
        })
        .collect();
    let effects = if summary.state == "draft" && !changes.is_empty() {
        album_effects(&mut conn, library, &tracks, &changes).await?.iter().map(Effect::describe).collect()
    } else {
        Vec::new()
    };
    let mut groups = group_changes(&diffs);
    name_ids(pool, library, &mut groups).await?;
    Ok(Review { changeset: summary, library, tracks: diffs, groups, effects, missing })
}

/// Escape a LIKE pattern's wildcards.
fn like_prefix(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 1);
    for c in s.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

/// Group the neighborhood of the changed tracks before and after the
/// draft. Albums form within a folder family, and sibling folders join
/// their parent's (decision 27), so the tracks under each changed file's
/// grandparent folder are enough.
async fn album_effects(
    conn: &mut PgConnection,
    library: i64,
    changed: &[EditTrack],
    changes: &[Change],
) -> sqlx::Result<Vec<Effect>> {
    let mut prefixes: Vec<String> = changed
        .iter()
        .map(|t| {
            let parts: Vec<&str> = t.key.split('/').collect();
            // `<root>/<dirs...>/<file>`: keep the root and all but the last
            // folder.
            let keep = parts.len().saturating_sub(2).max(1);
            like_prefix(&format!("{}/", parts[..keep].join("/")))
        })
        .collect();
    prefixes.sort();
    prefixes.dedup();
    let rows: Vec<TrackRow> = sqlx::query_as(&format!(
        "SELECT {TRACK_COLS} FROM tracks t LEFT JOIN albums a ON a.id = t.album_id \
         WHERE t.library_id = $1 AND t.missing_since IS NULL \
         AND (t.root_id::text || '/' || t.path) LIKE ANY($2) ORDER BY t.id"
    ))
    .bind(library)
    .bind(&prefixes)
    .fetch_all(&mut *conn)
    .await?;
    let near = build(conn, rows).await?;
    let mut by_track: HashMap<i64, Vec<&Change>> = HashMap::new();
    for c in changes {
        by_track.entry(c.track_id).or_default().push(c);
    }
    let mut changed_idx = Vec::new();
    let after: Vec<Track> = near
        .iter()
        .enumerate()
        .map(|(i, t)| match by_track.get(&t.id) {
            None => t.now.clone(),
            Some(cs) => {
                changed_idx.push(i);
                let mut o = t.overlay.clone();
                for c in cs {
                    // Values were checked when staged.
                    let _ = o.edit(c.field, c.edit.clone());
                }
                // As `effective`: the file track, the overlay, the file name.
                o.apply(t.file.clone()).title_or_file_name(&t.path)
            }
        })
        .collect();
    let place = |ts: &[Track]| -> Vec<album::Album> {
        let p: Vec<Placed> = near.iter().zip(ts).map(|(t, track)| Placed { path: &t.key, track }).collect();
        album::group(&p)
    };
    let before: Vec<Track> = near.iter().map(|t| t.now.clone()).collect();
    Ok(editor::effects(&place(&before), &place(&after), near.len(), &changed_idx))
}
