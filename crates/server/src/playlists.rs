//! Playlists (decisions 15, 46 and 47, phase 3 step 3): manual playlists,
//! their entries in order, and who may see or change them. Access is
//! decided here only. Each viewer sees the entries of libraries they may
//! read; the others stay, hidden for them (decision 46).

use sqlx::PgPool;

pub const MAX_ENTRIES: i64 = 10_000;

#[derive(Debug, thiserror::Error)]
pub enum PlaylistError {
    #[error("No such playlist, or not one you can see.")]
    NotFound,
    #[error("Only the playlist's owner can do that.")]
    NotOwner,
    #[error("This playlist is not collaborative: only its owner changes it.")]
    ReadOnly,
    #[error("A playlist needs a name (up to 100 characters).")]
    BadName,
    #[error("A description holds up to 1000 characters.")]
    BadDescription,
    #[error("A playlist holds up to 10000 songs.")]
    Full,
    #[error("Share with nobody, friends or everyone here.")]
    BadScope,
    #[error("A smart playlist fills itself from its rules; change the rules instead.")]
    Smart,
    #[error("{0}")]
    Rules(String),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

type Result<T> = std::result::Result<T, PlaylistError>;

/// What the user may do with a playlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Access {
    pub owner: bool,
    /// Add, remove and reorder (the owner, or a collaborator).
    pub edit: bool,
}

pub async fn access(pool: &PgPool, user: i64, id: i64) -> Result<Access> {
    let row: Option<(i64, String, bool)> =
        sqlx::query_as("SELECT owner_id, scope, collaborative FROM playlists WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    let Some((owner, scope, collaborative)) = row else { return Err(PlaylistError::NotFound) };
    if owner == user {
        return Ok(Access { owner: true, edit: true });
    }
    let shared = match scope.as_str() {
        "everyone" => true,
        "friends" => crate::friends::are_friends(pool, user, owner).await?,
        _ => false,
    };
    if shared { Ok(Access { owner: false, edit: collaborative }) } else { Err(PlaylistError::NotFound) }
}

fn clean_name(name: &str) -> Result<String> {
    let n = name.trim();
    if n.is_empty() || n.chars().count() > 100 { Err(PlaylistError::BadName) } else { Ok(n.to_string()) }
}

pub async fn create(pool: &PgPool, user: i64, name: &str) -> Result<i64> {
    let name = clean_name(name)?;
    Ok(sqlx::query_scalar("INSERT INTO playlists (owner_id, name) VALUES ($1, $2) RETURNING id")
        .bind(user)
        .bind(name)
        .fetch_one(pool)
        .await?)
}

/// A playlist as cards and lists show it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Card {
    pub id: i64,
    pub name: String,
    pub owner: String,
    pub mine: bool,
    /// `manual` or `smart`.
    pub kind: String,
    pub tracks: i64,
    /// Up to four album covers, in playlist order.
    pub covers: Vec<String>,
}

const CARD_SQL: &str = "SELECT p.id, p.name, u.display_name AS owner, p.owner_id = $1 AS mine, p.kind, \
     (SELECT count(*) FROM playlist_tracks e WHERE e.playlist_id = p.id) AS tracks, \
     coalesce((SELECT array_agg(h ORDER BY first) FROM ( \
        SELECT c.hash AS h, min(e.position) AS first FROM playlist_tracks e \
        JOIN tracks t ON t.id = e.track_id AND t.library_id = ANY($2) \
        JOIN albums a ON a.id = t.album_id JOIN covers c ON c.id = a.cover_id \
        WHERE e.playlist_id = p.id GROUP BY c.hash ORDER BY first LIMIT 4) x), '{}') AS covers \
     FROM playlists p JOIN users u ON u.id = p.owner_id";

/// The user's own playlists, last changed first.
pub async fn mine(pool: &PgPool, user: i64, libs: &[i64]) -> Result<Vec<Card>> {
    Ok(sqlx::query_as(&format!("{CARD_SQL} WHERE p.owner_id = $1 ORDER BY p.updated_at DESC, p.id DESC"))
        .bind(user)
        .bind(libs)
        .fetch_all(pool)
        .await?)
}

/// Playlists the user may add to: their own (and, with step 4, the
/// collaborative ones shared with them), for the "Add to playlist" list.
pub async fn editable(pool: &PgPool, user: i64, libs: &[i64]) -> Result<Vec<Card>> {
    let all: Vec<Card> = sqlx::query_as(&format!(
        "{CARD_SQL} WHERE p.kind = 'manual' AND (p.owner_id = $1 OR (p.collaborative AND p.scope <> 'private')) \
         ORDER BY p.owner_id = $1 DESC, p.updated_at DESC"
    ))
    .bind(user)
    .bind(libs)
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(all.len());
    for c in all {
        if c.mine || access(pool, user, c.id).await.is_ok_and(|a| a.edit) {
            out.push(c);
        }
    }
    Ok(out)
}

/// One entry as the playlist page shows it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Entry {
    pub entry: i64,
    pub track_id: i64,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album_id: Option<i64>,
    pub album: Option<String>,
    pub cover: Option<String>,
    pub duration_ms: Option<i64>,
    pub missing: bool,
    pub added_by: Option<String>,
}

impl Entry {
    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or("Untitled")
    }

    pub fn duration(&self) -> String {
        self.duration_ms.map(crate::browse::clock).unwrap_or_default()
    }
}

#[derive(Debug, Clone)]
pub struct Detail {
    pub id: i64,
    pub name: String,
    /// The rules, for a smart playlist.
    pub rules: Option<cdrack_core::smart::Rules>,
    pub description: Option<String>,
    pub owner: String,
    pub scope: String,
    pub collaborative: bool,
    pub access: Access,
    pub entries: Vec<Entry>,
    /// Entries of libraries this viewer may not read.
    pub hidden: i64,
    pub covers: Vec<String>,
    pub duration_ms: i64,
}

pub async fn detail(pool: &PgPool, user: i64, libs: &[i64], id: i64) -> Result<Detail> {
    let access = access(pool, user, id).await?;
    type Head = (String, Option<String>, String, String, bool, String, Option<serde_json::Value>);
    let (name, description, owner, scope, collaborative, kind, rules): Head = sqlx::query_as(
        "SELECT p.name, p.description, u.display_name, p.scope, p.collaborative, p.kind, p.rules FROM playlists p \
         JOIN users u ON u.id = p.owner_id WHERE p.id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    if kind == "smart" {
        let rules: cdrack_core::smart::Rules = rules
            .and_then(|r| serde_json::from_value(r).ok())
            .ok_or_else(|| PlaylistError::Rules("These rules no longer read; edit them.".into()))?;
        let ids = crate::smart::tracks(pool, user, libs, &rules, crate::smart::seed(id)).await?;
        let entries: Vec<Entry> = sqlx::query_as(
            "SELECT t.id AS entry, t.id AS track_id, t.title, t.artist, t.album_id, a.title AS album, \
               c.hash AS cover, t.duration_ms, false AS missing, NULL::text AS added_by \
             FROM unnest($1::bigint[]) WITH ORDINALITY AS x(id, n) JOIN tracks t ON t.id = x.id \
             LEFT JOIN albums a ON a.id = t.album_id LEFT JOIN covers c ON c.id = a.cover_id ORDER BY x.n",
        )
        .bind(&ids)
        .fetch_all(pool)
        .await?;
        let mut covers: Vec<String> = Vec::new();
        for e in &entries {
            if let Some(c) = &e.cover
                && !covers.contains(c)
                && covers.len() < 4
            {
                covers.push(c.clone());
            }
        }
        let duration_ms = entries.iter().filter_map(|e| e.duration_ms).sum();
        // Nobody edits a smart playlist's songs: only the owner its rules.
        let access = Access { owner: access.owner, edit: false };
        return Ok(Detail {
            id,
            name,
            rules: Some(rules),
            description,
            owner,
            scope,
            collaborative: false,
            access,
            entries,
            hidden: 0,
            covers,
            duration_ms,
        });
    }
    let entries: Vec<Entry> = sqlx::query_as(
        "SELECT e.id AS entry, t.id AS track_id, t.title, t.artist, t.album_id, a.title AS album, c.hash AS cover, \
           t.duration_ms, t.missing_since IS NOT NULL AS missing, u.display_name AS added_by \
         FROM playlist_tracks e JOIN tracks t ON t.id = e.track_id \
         LEFT JOIN albums a ON a.id = t.album_id LEFT JOIN covers c ON c.id = a.cover_id \
         LEFT JOIN users u ON u.id = e.added_by \
         WHERE e.playlist_id = $1 AND t.library_id = ANY($2) ORDER BY e.position",
    )
    .bind(id)
    .bind(libs)
    .fetch_all(pool)
    .await?;
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM playlist_tracks WHERE playlist_id = $1")
        .bind(id)
        .fetch_one(pool)
        .await?;
    let mut covers: Vec<String> = Vec::new();
    for e in &entries {
        if let Some(c) = &e.cover
            && !covers.contains(c)
            && covers.len() < 4
        {
            covers.push(c.clone());
        }
    }
    let duration_ms = entries.iter().filter(|e| !e.missing).filter_map(|e| e.duration_ms).sum();
    Ok(Detail {
        id,
        name,
        rules: None,
        description,
        owner,
        scope,
        collaborative,
        access,
        hidden: total - entries.len() as i64,
        entries,
        covers,
        duration_ms,
    })
}

async fn manual(pool: &PgPool, id: i64) -> Result<()> {
    let kind: String = sqlx::query_scalar("SELECT kind FROM playlists WHERE id = $1").bind(id).fetch_one(pool).await?;
    if kind == "manual" { Ok(()) } else { Err(PlaylistError::Smart) }
}

/// Make a smart playlist from checked rules.
pub async fn create_smart(pool: &PgPool, user: i64, name: &str, rules: &cdrack_core::smart::Rules) -> Result<i64> {
    let name = clean_name(name)?;
    rules.check().map_err(|e| PlaylistError::Rules(e.to_string()))?;
    Ok(sqlx::query_scalar(
        "INSERT INTO playlists (owner_id, name, kind, rules) VALUES ($1, $2, 'smart', $3) RETURNING id",
    )
    .bind(user)
    .bind(name)
    .bind(sqlx::types::Json(rules))
    .fetch_one(pool)
    .await?)
}

/// Change a smart playlist's rules (the owner only).
pub async fn set_rules(pool: &PgPool, user: i64, id: i64, rules: &cdrack_core::smart::Rules) -> Result<()> {
    if !access(pool, user, id).await?.owner {
        return Err(PlaylistError::NotOwner);
    }
    if manual(pool, id).await.is_ok() {
        return Err(PlaylistError::NotFound);
    }
    rules.check().map_err(|e| PlaylistError::Rules(e.to_string()))?;
    sqlx::query("UPDATE playlists SET rules = $2, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(sqlx::types::Json(rules))
        .execute(pool)
        .await?;
    Ok(())
}

async fn touch(pool: &PgPool, id: i64) -> sqlx::Result<()> {
    sqlx::query("UPDATE playlists SET updated_at = now() WHERE id = $1").bind(id).execute(pool).await?;
    Ok(())
}

/// Append tracks (those the user may read, in the order given). Returns how
/// many were added.
pub async fn add(pool: &PgPool, user: i64, libs: &[i64], id: i64, tracks: &[i64]) -> Result<usize> {
    if !access(pool, user, id).await?.edit {
        return Err(PlaylistError::ReadOnly);
    }
    manual(pool, id).await?;
    let mut tx = pool.begin().await?;
    // One writer at a time per playlist: positions are appended.
    sqlx::query("SELECT 1 FROM playlists WHERE id = $1 FOR UPDATE").bind(id).execute(&mut *tx).await?;
    let (count, last): (i64, Option<i32>) =
        sqlx::query_as("SELECT count(*), max(position) FROM playlist_tracks WHERE playlist_id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    let readable: Vec<i64> = sqlx::query_scalar("SELECT id FROM tracks WHERE id = ANY($1) AND library_id = ANY($2)")
        .bind(tracks)
        .bind(libs)
        .fetch_all(&mut *tx)
        .await?;
    let ordered: Vec<i64> = tracks.iter().copied().filter(|t| readable.contains(t)).collect();
    if count + ordered.len() as i64 > MAX_ENTRIES {
        return Err(PlaylistError::Full);
    }
    let start = last.unwrap_or(0) + 1;
    let positions: Vec<i32> = (0..ordered.len() as i32).map(|i| start + i).collect();
    sqlx::query(
        "INSERT INTO playlist_tracks (playlist_id, position, track_id, added_by) \
         SELECT $1, p, t, $4 FROM UNNEST($2::int[], $3::bigint[]) AS u(p, t)",
    )
    .bind(id)
    .bind(&positions)
    .bind(&ordered)
    .bind(user)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE playlists SET updated_at = now() WHERE id = $1").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(ordered.len())
}

pub async fn remove(pool: &PgPool, user: i64, id: i64, entry: i64) -> Result<()> {
    if !access(pool, user, id).await?.edit {
        return Err(PlaylistError::ReadOnly);
    }
    manual(pool, id).await?;
    sqlx::query("DELETE FROM playlist_tracks WHERE id = $1 AND playlist_id = $2")
        .bind(entry)
        .bind(id)
        .execute(pool)
        .await?;
    touch(pool, id).await?;
    Ok(())
}

/// Move an entry into another entry's place: moving down it lands after
/// that entry, moving up before it. Named by entry, not by index, so
/// entries hidden from this viewer (decision 46) do not shift the aim.
pub async fn move_entry(pool: &PgPool, user: i64, id: i64, entry: i64, target: i64) -> Result<()> {
    if !access(pool, user, id).await?.edit {
        return Err(PlaylistError::ReadOnly);
    }
    manual(pool, id).await?;
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT 1 FROM playlists WHERE id = $1 FOR UPDATE").bind(id).execute(&mut *tx).await?;
    let mut order: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM playlist_tracks WHERE playlist_id = $1 ORDER BY position")
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
    let (Some(from), Some(to)) = (order.iter().position(|e| *e == entry), order.iter().position(|e| *e == target))
    else {
        return Err(PlaylistError::NotFound);
    };
    let e = order.remove(from);
    order.insert(to.min(order.len()), e);
    let positions: Vec<i32> = (1..=order.len() as i32).collect();
    sqlx::query(
        "UPDATE playlist_tracks e SET position = u.p FROM UNNEST($1::bigint[], $2::int[]) AS u(id, p) \
         WHERE e.id = u.id",
    )
    .bind(&order)
    .bind(&positions)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE playlists SET updated_at = now() WHERE id = $1").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn rename(pool: &PgPool, user: i64, id: i64, name: &str, description: &str) -> Result<()> {
    if !access(pool, user, id).await?.owner {
        return Err(PlaylistError::NotOwner);
    }
    let name = clean_name(name)?;
    let description = description.trim();
    if description.chars().count() > 1000 {
        return Err(PlaylistError::BadDescription);
    }
    sqlx::query("UPDATE playlists SET name = $2, description = $3, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(name)
        .bind((!description.is_empty()).then_some(description))
        .execute(pool)
        .await?;
    Ok(())
}

/// Who sees the playlist and whether they may change it (decision 47);
/// the owner only.
pub async fn share(pool: &PgPool, user: i64, id: i64, scope: &str, collaborative: bool) -> Result<()> {
    if !access(pool, user, id).await?.owner {
        return Err(PlaylistError::NotOwner);
    }
    if !["private", "friends", "everyone"].contains(&scope) {
        return Err(PlaylistError::BadScope);
    }
    // Private is private: nobody else to collaborate with.
    let collaborative = collaborative && scope != "private";
    sqlx::query(
        "UPDATE playlists SET scope = $2, collaborative = $3 AND kind = 'manual', updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(scope)
    .bind(collaborative)
    .execute(pool)
    .await?;
    Ok(())
}

/// Other people's playlists shared with the user: with everyone here, or
/// with friends when the owner is one.
pub async fn shared_with(pool: &PgPool, user: i64, libs: &[i64]) -> Result<Vec<Card>> {
    Ok(sqlx::query_as(&format!(
        "{CARD_SQL} WHERE p.owner_id <> $1 AND (p.scope = 'everyone' OR (p.scope = 'friends' AND EXISTS ( \
           SELECT 1 FROM friendships f WHERE f.state = 'accepted' \
             AND least(f.requester, f.addressee) = least($1, p.owner_id) \
             AND greatest(f.requester, f.addressee) = greatest($1, p.owner_id)))) \
         ORDER BY p.updated_at DESC, p.id DESC"
    ))
    .bind(user)
    .bind(libs)
    .fetch_all(pool)
    .await?)
}

pub async fn delete(pool: &PgPool, user: i64, id: i64) -> Result<()> {
    if !access(pool, user, id).await?.owner {
        return Err(PlaylistError::NotOwner);
    }
    sqlx::query("DELETE FROM playlists WHERE id = $1").bind(id).execute(pool).await?;
    Ok(())
}
