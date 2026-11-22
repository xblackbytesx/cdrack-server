//! Friends (decision 14, phase 3 step 4): mutual links between accounts of
//! this server. A request goes by account name (there is no directory of
//! accounts: the other person says theirs); the other accepts or declines.
//! A request to someone who already asked you makes you friends at once.

use sqlx::PgPool;

#[derive(Debug, thiserror::Error)]
pub enum FriendError {
    #[error("No account by that name.")]
    NoSuchAccount,
    #[error("That is you.")]
    Yourself,
    #[error("You are friends already.")]
    Already,
    #[error("You asked already; they have not answered yet.")]
    Pending,
    #[error("No such request.")]
    NotFound,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

type Result<T> = std::result::Result<T, FriendError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Requested {
    Sent,
    /// They had asked you: now friends.
    Friends,
}

pub async fn request(pool: &PgPool, user: i64, name: &str) -> Result<Requested> {
    let other: Option<i64> = sqlx::query_scalar("SELECT id FROM users WHERE name = $1 AND NOT disabled")
        .bind(name.trim().to_lowercase())
        .fetch_optional(pool)
        .await?;
    let other = other.ok_or(FriendError::NoSuchAccount)?;
    if other == user {
        return Err(FriendError::Yourself);
    }
    let mut tx = pool.begin().await?;
    let existing: Option<(i64, i64, String)> = sqlx::query_as(
        "SELECT id, requester, state FROM friendships \
         WHERE least(requester, addressee) = least($1::bigint, $2::bigint) \
           AND greatest(requester, addressee) = greatest($1::bigint, $2::bigint) FOR UPDATE",
    )
    .bind(user)
    .bind(other)
    .fetch_optional(&mut *tx)
    .await?;
    let out = match existing {
        Some((_, _, state)) if state == "accepted" => return Err(FriendError::Already),
        Some((_, requester, _)) if requester == user => return Err(FriendError::Pending),
        Some((id, _, _)) => {
            sqlx::query("UPDATE friendships SET state = 'accepted', accepted_at = now() WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            Requested::Friends
        }
        None => {
            sqlx::query("INSERT INTO friendships (requester, addressee) VALUES ($1, $2)")
                .bind(user)
                .bind(other)
                .execute(&mut *tx)
                .await?;
            Requested::Sent
        }
    };
    tx.commit().await?;
    Ok(out)
}

/// Accept a request made to the user.
pub async fn accept(pool: &PgPool, user: i64, id: i64) -> Result<()> {
    let n = sqlx::query(
        "UPDATE friendships SET state = 'accepted', accepted_at = now() \
         WHERE id = $1 AND addressee = $2 AND state = 'pending'",
    )
    .bind(id)
    .bind(user)
    .execute(pool)
    .await?
    .rows_affected();
    if n == 1 { Ok(()) } else { Err(FriendError::NotFound) }
}

/// Decline a request, cancel one's own, or end a friendship: either side
/// may remove the link.
pub async fn remove(pool: &PgPool, user: i64, id: i64) -> Result<()> {
    let n = sqlx::query("DELETE FROM friendships WHERE id = $1 AND (requester = $2 OR addressee = $2)")
        .bind(id)
        .bind(user)
        .execute(pool)
        .await?
        .rows_affected();
    if n == 1 { Ok(()) } else { Err(FriendError::NotFound) }
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Link {
    pub id: i64,
    pub other: i64,
    pub name: String,
    pub display_name: String,
    pub since: String,
    /// Their stats dashboard opens for friends (or everyone).
    pub stats: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Friends {
    pub friends: Vec<Link>,
    /// Asked you.
    pub incoming: Vec<Link>,
    /// You asked.
    pub outgoing: Vec<Link>,
}

pub async fn list(pool: &PgPool, user: i64) -> Result<Friends> {
    let rows: Vec<(String, Link)> = sqlx::query_as::<_, (String, i64, i64, String, String, String, bool)>(
        "SELECT CASE WHEN f.state = 'accepted' THEN 'friend' WHEN f.addressee = $1 THEN 'in' ELSE 'out' END, \
           f.id, u.id, u.name, u.display_name, to_char(coalesce(f.accepted_at, f.created_at), 'YYYY-MM-DD'), \
           f.state = 'accepted' AND u.stats_scope <> 'private' \
         FROM friendships f JOIN users u ON u.id = CASE WHEN f.requester = $1 THEN f.addressee ELSE f.requester END \
         WHERE (f.requester = $1 OR f.addressee = $1) AND NOT u.disabled ORDER BY u.display_name",
    )
    .bind(user)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|(kind, id, other, name, display_name, since, stats)| {
        (kind, Link { id, other, name, display_name, since, stats })
    })
    .collect();
    let mut out = Friends::default();
    for (kind, l) in rows {
        match kind.as_str() {
            "friend" => out.friends.push(l),
            "in" => out.incoming.push(l),
            _ => out.outgoing.push(l),
        }
    }
    Ok(out)
}

pub async fn are_friends(pool: &PgPool, a: i64, b: i64) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM friendships WHERE state = 'accepted' \
           AND least(requester, addressee) = least($1::bigint, $2::bigint) \
           AND greatest(requester, addressee) = greatest($1::bigint, $2::bigint))",
    )
    .bind(a)
    .bind(b)
    .fetch_one(pool)
    .await
}
