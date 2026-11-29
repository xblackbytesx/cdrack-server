//! Changesets (decision 7, phase 2 step 2): the owner stages changes in a
//! draft, each with the effective value it was staged against; Apply
//! writes them to the overlay and regroups the library in one transaction,
//! and refuses when any track's value moved on since (another changeset,
//! or the file was retagged). A revert is a new draft that puts back what
//! the overlay held before, so history only grows.
//!
//! Only a library's owner sees, stages, applies and reverts its changesets
//! (decision 6); to anyone else they do not exist.

use std::collections::HashMap;

use cdrack_core::model::Track;
use cdrack_core::overlay::{Field, FieldEdit, Overlay, OverlayError, Value, effective, value_of};
use cdrack_core::tags::TagBag;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use crate::scan::{self, Edit, Locked, Settings};

pub const MAX_NOTE: usize = 500;

#[derive(Debug, thiserror::Error)]
pub enum ChangesetError {
    #[error("No such changeset or library.")]
    NotFound,
    #[error("This changeset is applied; changes go in a new one.")]
    NotDraft,
    #[error("Only an applied changeset can be reverted.")]
    NotApplied,
    #[error("A track is not in this library, or its file is missing.")]
    Track,
    #[error("{0}")]
    Value(#[from] OverlayError),
    #[error("A note holds up to {MAX_NOTE} characters.")]
    Note,
    #[error("This changeset has no changes.")]
    Empty,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

type Result<T> = std::result::Result<T, ChangesetError>;

/// One staged change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub track_id: i64,
    pub field: Field,
    pub edit: FieldEdit,
    /// The effective value when it was staged.
    pub before: Option<Value>,
}

/// A change whose track no longer has the value it was staged against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stale {
    pub track_id: i64,
    pub field: Field,
    pub before: Option<Value>,
    /// `None` inside: the value is now empty. `missing`: the file is gone.
    pub now: Option<Value>,
    pub missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    Applied {
        changes: usize,
    },
    /// Nothing applied; restage these (or drop them) and apply again.
    Stale(Vec<Stale>),
    /// A scan or another edit holds the library; try again.
    Busy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// A later changeset changed the field; reverting would undo that too.
    ChangedSince,
    /// The track's file is missing.
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reverted {
    /// The draft that reverts (an existing one is reused); `None` when
    /// every change was skipped.
    pub draft: Option<i64>,
    pub skipped: Vec<(i64, Field, Skip)>,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Summary {
    pub id: i64,
    pub state: String,
    pub note: Option<String>,
    pub author: Option<String>,
    pub created: String,
    pub applied: Option<String>,
    pub reverts: Option<i64>,
    pub changes: i64,
    pub tracks: i64,
}

#[derive(sqlx::FromRow)]
struct ChangeRow {
    track_id: i64,
    field: String,
    edit: String,
    value: Option<serde_json::Value>,
    before: Option<serde_json::Value>,
    prior_edit: Option<String>,
    prior_value: Option<serde_json::Value>,
}

fn json(v: &Option<Value>) -> Option<serde_json::Value> {
    v.as_ref().map(|v| serde_json::to_value(v).expect("a value serializes"))
}

fn from_json(v: Option<serde_json::Value>) -> Option<Value> {
    v.and_then(|v| serde_json::from_value(v).ok())
}

/// A library the user owns.
async fn owned(conn: &mut PgConnection, user: i64, library: i64) -> Result<()> {
    let ok: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM libraries WHERE id = $1 AND owner_id = $2)")
        .bind(library)
        .bind(user)
        .fetch_one(&mut *conn)
        .await?;
    if ok { Ok(()) } else { Err(ChangesetError::NotFound) }
}

/// A changeset in a library the user owns: its library and state. With
/// `lock`, the row is locked until the transaction ends.
async fn find(conn: &mut PgConnection, user: i64, id: i64, lock: bool) -> Result<(i64, String, Option<i64>)> {
    let sql = format!(
        "SELECT c.library_id, c.state, c.reverts FROM changesets c JOIN libraries l ON l.id = c.library_id \
         WHERE c.id = $1 AND l.owner_id = $2{}",
        if lock { " FOR UPDATE OF c" } else { "" }
    );
    sqlx::query_as(&sql).bind(id).bind(user).fetch_optional(&mut *conn).await?.ok_or(ChangesetError::NotFound)
}

/// What a track looks like now, for the present tracks of the library among
/// `ids`.
struct Now {
    /// What the catalog shows (a missing title falls back to the file name).
    shown: Track,
    overlay: Overlay,
    /// The tags with the overlay, without that fallback.
    tagged: Track,
}

async fn current(conn: &mut PgConnection, library: i64, ids: &[i64]) -> Result<HashMap<i64, Now>> {
    let rows: Vec<(i64, String, Json<Vec<TagBag>>)> = sqlx::query_as(
        "SELECT id, path, tags FROM tracks WHERE library_id = $1 AND id = ANY($2) AND missing_since IS NULL",
    )
    .bind(library)
    .bind(ids)
    .fetch_all(&mut *conn)
    .await?;
    let overlay_rows: Vec<(i64, String, Option<serde_json::Value>)> =
        sqlx::query_as("SELECT track_id, field, value FROM overlays WHERE track_id = ANY($1)")
            .bind(ids)
            .fetch_all(&mut *conn)
            .await?;
    let mut by_track: HashMap<i64, Vec<(String, Option<serde_json::Value>)>> = HashMap::new();
    for (id, field, value) in overlay_rows {
        by_track.entry(id).or_default().push((field, value));
    }
    Ok(rows
        .into_iter()
        .map(|(id, path, bags)| {
            let rows = by_track.remove(&id).unwrap_or_default();
            let (overlay, _) = Overlay::from_rows(rows.iter().map(|(f, v)| (f.as_str(), v.as_ref())));
            let tagged = overlay.apply(Track::from_tags(&bags.0));
            (id, Now { shown: effective(&bags.0, &overlay, &path), overlay, tagged })
        })
        .collect())
}

/// The present tracks among `ids` as their tags and overlay make them (no
/// file-name fallback), for matching names to ids (phase 6).
pub async fn tagged(pool: &PgPool, library: i64, ids: &[i64]) -> Result<HashMap<i64, Track>> {
    let mut conn = pool.acquire().await?;
    let mut out = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(5000) {
        out.extend(current(&mut conn, library, chunk).await?.into_iter().map(|(id, n)| (id, n.tagged)));
    }
    Ok(out)
}

/// Start a draft in a library the user owns.
pub async fn create(pool: &PgPool, user: i64, library: i64, note: Option<&str>) -> Result<i64> {
    let note = note.map(str::trim).filter(|n| !n.is_empty());
    if note.is_some_and(|n| n.chars().count() > MAX_NOTE) {
        return Err(ChangesetError::Note);
    }
    let mut conn = pool.acquire().await?;
    owned(&mut conn, user, library).await?;
    Ok(sqlx::query_scalar("INSERT INTO changesets (library_id, author_id, note) VALUES ($1, $2, $3) RETURNING id")
        .bind(library)
        .bind(user)
        .bind(note)
        .fetch_one(&mut *conn)
        .await?)
}

/// Stage changes in a draft, each against the track's value now. Staging a
/// field again replaces the earlier change; a change that leaves the
/// overlay as it is, or sets a value the tags already carry, drops out.
/// All or nothing: a bad value or a track that is not present in the
/// library stages none. Returns how many are staged.
pub async fn stage(pool: &PgPool, user: i64, id: i64, changes: &[(i64, Field, FieldEdit)]) -> Result<usize> {
    let mut tx = pool.begin().await?;
    let (library, state, _) = find(&mut tx, user, id, true).await?;
    if state != "draft" {
        return Err(ChangesetError::NotDraft);
    }
    let ids: Vec<i64> = changes.iter().map(|c| c.0).collect();
    let now = current(&mut tx, library, &ids).await?;
    let mut staged = 0;
    for (track, field, edit) in changes {
        let edit = match edit.clone() {
            FieldEdit::Set(v) => FieldEdit::Set(v.checked(*field)?),
            e => e,
        };
        let Now { shown: t, overlay, tagged } = now.get(track).ok_or(ChangesetError::Track)?;
        // Nothing to do: the overlay holds this already, or the tags carry
        // the value being set (a "1 to 1" row helps nobody). A title shown
        // from the file name is not a tag, so filling it is a change.
        let carried = matches!(&edit, FieldEdit::Set(v) if value_of(tagged, *field).as_ref() == Some(v));
        if overlay.state(*field) == edit || carried {
            sqlx::query("DELETE FROM changes WHERE changeset_id = $1 AND track_id = $2 AND field = $3")
                .bind(id)
                .bind(track)
                .bind(field.name())
                .execute(&mut *tx)
                .await?;
            continue;
        }
        let (kind, value) = edit.to_row();
        sqlx::query(
            "INSERT INTO changes (changeset_id, track_id, field, edit, value, before) VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (changeset_id, track_id, field) DO UPDATE \
             SET edit = EXCLUDED.edit, value = EXCLUDED.value, before = EXCLUDED.before",
        )
        .bind(id)
        .bind(track)
        .bind(field.name())
        .bind(kind)
        .bind(value)
        .bind(json(&value_of(t, *field)))
        .execute(&mut *tx)
        .await?;
        staged += 1;
    }
    tx.commit().await?;
    Ok(staged)
}

/// Take one change out of a draft.
pub async fn unstage(pool: &PgPool, user: i64, id: i64, track: i64, field: Field) -> Result<()> {
    let mut tx = pool.begin().await?;
    let (library, state, _) = find(&mut tx, user, id, true).await?;
    if state != "draft" {
        return Err(ChangesetError::NotDraft);
    }
    sqlx::query("DELETE FROM changes WHERE changeset_id = $1 AND track_id = $2 AND field = $3")
        .bind(id)
        .bind(track)
        .bind(field.name())
        .execute(&mut *tx)
        .await?;
    crate::musicbrainz::forget_staged(&mut tx, library).await?;
    tx.commit().await?;
    Ok(())
}

/// Throw a draft away (applied changesets stay: they are history).
pub async fn discard(pool: &PgPool, user: i64, id: i64) -> Result<()> {
    let mut tx = pool.begin().await?;
    let (library, state, _) = find(&mut tx, user, id, true).await?;
    if state != "draft" {
        return Err(ChangesetError::NotDraft);
    }
    sqlx::query("DELETE FROM changesets WHERE id = $1").bind(id).execute(&mut *tx).await?;
    crate::musicbrainz::forget_staged(&mut tx, library).await?;
    tx.commit().await?;
    Ok(())
}

/// The changes of a changeset, by track and field.
pub async fn changes(pool: &PgPool, user: i64, id: i64) -> Result<Vec<Change>> {
    let mut conn = pool.acquire().await?;
    find(&mut conn, user, id, false).await?;
    load(&mut conn, id).await
}

async fn load(conn: &mut PgConnection, id: i64) -> Result<Vec<Change>> {
    let rows: Vec<ChangeRow> = sqlx::query_as(
        "SELECT track_id, field, edit, value, before, prior_edit, prior_value FROM changes \
         WHERE changeset_id = $1 ORDER BY track_id, field",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|ChangeRow { track_id, field, edit, value, before, .. }| {
            let field = Field::from_name(&field)?;
            let edit = FieldEdit::from_row(field, &edit, value.as_ref());
            if edit.is_none() {
                tracing::warn!(
                    changeset = id,
                    track = track_id,
                    field = field.name(),
                    "change skipped: does not parse"
                );
            }
            Some(Change { track_id, field, edit: edit?, before: from_json(before) })
        })
        .collect())
}

/// The library's changesets, newest first.
pub async fn list(pool: &PgPool, user: i64, library: i64) -> Result<Vec<Summary>> {
    let mut conn = pool.acquire().await?;
    owned(&mut conn, user, library).await?;
    Ok(sqlx::query_as(&format!("{SUMMARY_SQL} WHERE c.library_id = $1 ORDER BY c.id DESC"))
        .bind(library)
        .fetch_all(&mut *conn)
        .await?)
}

const SUMMARY_SQL: &str = "SELECT c.id, c.state, c.note, u.display_name AS author, \
     to_char(c.created_at, 'YYYY-MM-DD HH24:MI') AS created, \
     to_char(c.applied_at, 'YYYY-MM-DD HH24:MI') AS applied, c.reverts, \
     (SELECT count(*) FROM changes x WHERE x.changeset_id = c.id) AS changes, \
     (SELECT count(DISTINCT x.track_id) FROM changes x WHERE x.changeset_id = c.id) AS tracks \
     FROM changesets c LEFT JOIN users u ON u.id = c.author_id";

/// One changeset's summary and its library.
pub async fn summary(pool: &PgPool, user: i64, id: i64) -> Result<(Summary, i64)> {
    let mut conn = pool.acquire().await?;
    let (library, _, _) = find(&mut conn, user, id, false).await?;
    let s = sqlx::query_as(&format!("{SUMMARY_SQL} WHERE c.id = $1")).bind(id).fetch_one(&mut *conn).await?;
    Ok((s, library))
}

/// Stage these changes again against the tracks' values now (after Apply
/// found them stale): the same edits, a new `before`.
pub async fn restage(pool: &PgPool, user: i64, id: i64, which: &[(i64, Field)]) -> Result<usize> {
    let current = changes(pool, user, id).await?;
    let again: Vec<(i64, Field, FieldEdit)> = current
        .into_iter()
        .filter(|c| which.contains(&(c.track_id, c.field)))
        .map(|c| (c.track_id, c.field, c.edit))
        .collect();
    stage(pool, user, id, &again).await
}

/// Take several changes out of a draft.
pub async fn unstage_many(pool: &PgPool, user: i64, id: i64, which: &[(i64, Field)]) -> Result<()> {
    let mut tx = pool.begin().await?;
    let (library, state, _) = find(&mut tx, user, id, true).await?;
    if state != "draft" {
        return Err(ChangesetError::NotDraft);
    }
    for (track, field) in which {
        sqlx::query("DELETE FROM changes WHERE changeset_id = $1 AND track_id = $2 AND field = $3")
            .bind(id)
            .bind(track)
            .bind(field.name())
            .execute(&mut *tx)
            .await?;
    }
    crate::musicbrainz::forget_staged(&mut tx, library).await?;
    tx.commit().await?;
    Ok(())
}

struct ApplyEdit {
    user: i64,
    id: i64,
}

enum ApplyOutput {
    Applied(usize),
    Stale(Vec<Stale>),
    Refused(ChangesetError),
}

impl Edit for ApplyEdit {
    type Output = ApplyOutput;

    async fn run(self, tx: &mut Transaction<'_, Postgres>) -> anyhow::Result<(ApplyOutput, Option<Vec<i64>>)> {
        let refused = |e| Ok((ApplyOutput::Refused(e), None));
        let (library, state, reverts) = match find(tx, self.user, self.id, true).await {
            Ok(found) => found,
            Err(ChangesetError::NotFound) => return refused(ChangesetError::NotFound),
            Err(e) => return Err(anyhow::anyhow!(e)),
        };
        if state != "draft" {
            return refused(ChangesetError::NotDraft);
        }
        let changes = load(tx, self.id).await.map_err(anyhow::Error::from)?;
        if changes.is_empty() {
            return refused(ChangesetError::Empty);
        }
        let mut ids: Vec<i64> = changes.iter().map(|c| c.track_id).collect();
        ids.sort_unstable();
        ids.dedup();
        let now = current(tx, library, &ids).await.map_err(anyhow::Error::from)?;

        // Under the library lock nothing else writes: what is checked here
        // is what the overlay is applied to.
        let stale: Vec<Stale> = changes
            .iter()
            .filter_map(|c| {
                let Some(Now { shown: t, .. }) = now.get(&c.track_id) else {
                    return Some(Stale {
                        track_id: c.track_id,
                        field: c.field,
                        before: c.before.clone(),
                        now: None,
                        missing: true,
                    });
                };
                let value = value_of(t, c.field);
                (value != c.before).then(|| Stale {
                    track_id: c.track_id,
                    field: c.field,
                    before: c.before.clone(),
                    now: value,
                    missing: false,
                })
            })
            .collect();
        if !stale.is_empty() {
            return Ok((ApplyOutput::Stale(stale), None));
        }

        for c in &changes {
            let (prior_kind, prior_value) = now[&c.track_id].overlay.state(c.field).to_row();
            sqlx::query(
                "UPDATE changes SET prior_edit = $4, prior_value = $5 \
                 WHERE changeset_id = $1 AND track_id = $2 AND field = $3",
            )
            .bind(self.id)
            .bind(c.track_id)
            .bind(c.field.name())
            .bind(prior_kind)
            .bind(prior_value)
            .execute(&mut **tx)
            .await?;
            match &c.edit {
                FieldEdit::Unset => {
                    sqlx::query("DELETE FROM overlays WHERE track_id = $1 AND field = $2")
                        .bind(c.track_id)
                        .bind(c.field.name())
                        .execute(&mut **tx)
                        .await?;
                }
                edit => {
                    let (_, value) = edit.to_row();
                    sqlx::query(
                        "INSERT INTO overlays (track_id, field, value, changeset_id) VALUES ($1, $2, $3, $4) \
                         ON CONFLICT (track_id, field) DO UPDATE \
                         SET value = EXCLUDED.value, changeset_id = EXCLUDED.changeset_id, set_at = now()",
                    )
                    .bind(c.track_id)
                    .bind(c.field.name())
                    .bind(value)
                    .bind(self.id)
                    .execute(&mut **tx)
                    .await?;
                }
            }
        }
        sqlx::query("UPDATE changesets SET state = 'applied', applied_at = now() WHERE id = $1")
            .bind(self.id)
            .execute(&mut **tx)
            .await?;
        if let Some(original) = reverts {
            sqlx::query("UPDATE changesets SET state = 'reverted' WHERE id = $1 AND state = 'applied'")
                .bind(original)
                .execute(&mut **tx)
                .await?;
        }
        Ok((ApplyOutput::Applied(changes.len()), Some(ids)))
    }
}

/// Apply a draft: check every change against its track's value now, write
/// the overlay, regroup the library, all in one transaction. Any stale
/// change refuses the whole changeset.
pub async fn apply(pool: &PgPool, settings: &Settings, user: i64, id: i64) -> Result<Applied> {
    let library = {
        let mut conn = pool.acquire().await?;
        let (library, state, _) = find(&mut conn, user, id, false).await?;
        if state != "draft" {
            return Err(ChangesetError::NotDraft);
        }
        library
    };
    match scan::edit_library(pool, library, settings, ApplyEdit { user, id }).await? {
        Locked::Busy => Ok(Applied::Busy),
        Locked::Done(ApplyOutput::Applied(changes), _) => {
            // A revert took edits back: what the Artists tab staged may be
            // gone, so it offers it again (decision 94).
            let reverts: Option<i64> =
                sqlx::query_scalar("SELECT reverts FROM changesets WHERE id = $1").bind(id).fetch_one(pool).await?;
            if reverts.is_some() {
                let mut conn = pool.acquire().await?;
                crate::musicbrainz::forget_staged(&mut conn, library).await?;
            }
            Ok(Applied::Applied { changes })
        }
        Locked::Done(ApplyOutput::Stale(stale), _) => Ok(Applied::Stale(stale)),
        Locked::Done(ApplyOutput::Refused(e), _) => Err(e),
    }
}

/// Stage a revert of an applied changeset: a draft that puts each field
/// back as the overlay held it before. A field a later changeset changed is
/// skipped (reverting would silently undo that one too), as is a track
/// whose file is missing. An open revert draft is reused.
pub async fn revert(pool: &PgPool, user: i64, id: i64) -> Result<Reverted> {
    let mut tx = pool.begin().await?;
    let (library, state, _) = find(&mut tx, user, id, true).await?;
    if state != "applied" {
        return Err(ChangesetError::NotApplied);
    }
    let rows: Vec<ChangeRow> = sqlx::query_as(
        "SELECT track_id, field, edit, value, before, prior_edit, prior_value FROM changes \
         WHERE changeset_id = $1 ORDER BY track_id, field",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let ids: Vec<i64> = rows.iter().map(|r| r.track_id).collect();
    let now = current(&mut tx, library, &ids).await?;
    let mut skipped = Vec::new();
    let mut back = Vec::new();
    for ChangeRow { track_id: track, field, edit, value, prior_edit, prior_value, .. } in rows {
        let Some(field) = Field::from_name(&field) else { continue };
        let (Some(done), Some(prior)) = (
            FieldEdit::from_row(field, &edit, value.as_ref()),
            prior_edit.and_then(|p| FieldEdit::from_row(field, &p, prior_value.as_ref())),
        ) else {
            tracing::warn!(changeset = id, track, field = field.name(), "revert skipped a change: does not parse");
            continue;
        };
        match now.get(&track) {
            None => skipped.push((track, field, Skip::Missing)),
            Some(n) if n.overlay.state(field) != done => skipped.push((track, field, Skip::ChangedSince)),
            Some(n) => back.push((track, field, prior, value_of(&n.shown, field))),
        }
    }
    if back.is_empty() {
        tx.commit().await?;
        return Ok(Reverted { draft: None, skipped });
    }
    let existing: Option<i64> =
        sqlx::query_scalar("SELECT id FROM changesets WHERE reverts = $1 AND state = 'draft' ORDER BY id LIMIT 1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    let draft =
        match existing {
            Some(d) => {
                sqlx::query("DELETE FROM changes WHERE changeset_id = $1").bind(d).execute(&mut *tx).await?;
                d
            }
            None => sqlx::query_scalar(
                "INSERT INTO changesets (library_id, author_id, reverts, note) VALUES ($1, $2, $3, $4) RETURNING id",
            )
            .bind(library)
            .bind(user)
            .bind(id)
            .bind(format!("Revert of changeset {id}"))
            .fetch_one(&mut *tx)
            .await?,
        };
    for (track, field, edit, before) in back {
        let (kind, value) = edit.to_row();
        sqlx::query(
            "INSERT INTO changes (changeset_id, track_id, field, edit, value, before) VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(draft)
        .bind(track)
        .bind(field.name())
        .bind(kind)
        .bind(value)
        .bind(json(&before))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Reverted { draft: Some(draft), skipped })
}
