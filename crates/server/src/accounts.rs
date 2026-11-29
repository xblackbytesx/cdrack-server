//! Local accounts (decision 16): Argon2id passphrases, admin and disabled
//! flags, browser sessions. No sign-up: an admin (or the CLI) creates
//! accounts and hands out a generated passphrase.

use argon2::Argon2;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use base64::Engine as _;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

pub const SESSION_DAYS: i64 = 30;
pub const MIN_PASSPHRASE: usize = 12;
pub const MAX_PASSPHRASE: usize = 256;

/// A valid Argon2id hash of a random string: unknown names still pay one
/// verification, so timing does not tell which names exist.
const DUMMY_HASH: &str =
    "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$9sTbSlTio3Biev89thdrlKKiCaYsjjYVJxGAL3swxpQ";

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub display_name: String,
    pub is_admin: bool,
    pub disabled: bool,
    /// `system`, `dark` or `light`.
    pub theme: String,
    /// `original`, `opus` or `mp3`: what the web player streams.
    pub quality: String,
    /// `off`, `track`, `album` or `auto`.
    pub replay_gain: String,
    /// The person turned the greeting on home off (phase 6 step 0).
    #[sqlx(default)]
    pub hide_greeting: bool,
    /// Also suggest artists outside the person's libraries (decision 97).
    #[sqlx(default)]
    pub recommend_outside: bool,
    /// Owns a library, so the editor is theirs to use (filled by the
    /// session lookup; false elsewhere).
    #[sqlx(default)]
    pub owns_library: bool,
    /// Friend requests waiting for this account (the session lookup).
    #[sqlx(default)]
    pub friend_requests: i64,
    /// Connected to Last.fm and working: the player sends now playing.
    #[sqlx(default)]
    pub lastfm: bool,
    /// Who may open the stats dashboard (`private`, `friends`, `everyone`).
    #[sqlx(default)]
    pub stats_scope: String,
}

/// The account list row for the admin page.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Listed {
    pub id: i64,
    pub name: String,
    pub display_name: String,
    pub is_admin: bool,
    pub disabled: bool,
    pub last_login: Option<String>,
}

/// Messages are shown to the person, so they say what to do.
#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    #[error("Use 1 to 32 lowercase letters, digits, dots, dashes or underscores for the login name.")]
    BadName,
    #[error("That login name is taken.")]
    NameTaken,
    #[error("The display name needs 1 to 64 characters.")]
    BadDisplayName,
    #[error("Use at least 12 characters (and at most 256).")]
    BadPassphrase,
    #[error("The new passphrases do not match.")]
    Mismatch,
    #[error("The current passphrase is not right.")]
    WrongPassphrase,
    #[error("This is the last admin; make someone else admin first.")]
    LastAdmin,
    #[error("You cannot do that to your own account.")]
    NotYourself,
    #[error("No such account.")]
    NotFound,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

pub fn valid_name(s: &str) -> Result<String, AccountError> {
    let n = s.trim().to_ascii_lowercase();
    let ok = (1..=32).contains(&n.len())
        && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'));
    if ok { Ok(n) } else { Err(AccountError::BadName) }
}

fn valid_display(s: &str) -> Result<String, AccountError> {
    let d = s.trim();
    if (1..=64).contains(&d.chars().count()) { Ok(d.to_string()) } else { Err(AccountError::BadDisplayName) }
}

fn valid_passphrase(p: &str) -> Result<(), AccountError> {
    if (MIN_PASSPHRASE..=MAX_PASSPHRASE).contains(&p.chars().count()) {
        Ok(())
    } else {
        Err(AccountError::BadPassphrase)
    }
}

/// A generated passphrase: 20 characters from an alphabet without look-alikes
/// (about 99 bits), in groups of four.
pub fn generate_passphrase() -> String {
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let mut out = String::new();
    while out.chars().filter(|c| *c != '-').count() < 20 {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).expect("OS randomness");
        for x in b {
            // Rejection sampling: no bias towards the first letters.
            if usize::from(x) < ALPHABET.len() * 8 {
                let n = out.chars().filter(|c| *c != '-').count();
                if n == 20 {
                    break;
                }
                if n > 0 && n % 4 == 0 {
                    out.push('-');
                }
                out.push(char::from(ALPHABET[usize::from(x) % ALPHABET.len()]));
            }
        }
    }
    out
}

fn hash_blocking(passphrase: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default().hash_password(passphrase.as_bytes(), &salt).expect("argon2 hashing").to_string()
}

fn verify_blocking(passphrase: &str, stored: &str) -> bool {
    PasswordHash::new(stored).is_ok_and(|h| Argon2::default().verify_password(passphrase.as_bytes(), &h).is_ok())
}

/// Argon2 off the async workers.
async fn hash(passphrase: String) -> String {
    tokio::task::spawn_blocking(move || hash_blocking(&passphrase)).await.expect("hashing task")
}

async fn verify(passphrase: String, stored: String) -> bool {
    tokio::task::spawn_blocking(move || verify_blocking(&passphrase, &stored)).await.unwrap_or(false)
}

const USER_COLS: &str = "id, name, display_name, is_admin, disabled, theme, quality, replay_gain";

/// Create an account with a generated passphrase; returns both.
pub async fn create(
    pool: &PgPool,
    name: &str,
    display_name: &str,
    is_admin: bool,
) -> Result<(User, String), AccountError> {
    let name = valid_name(name)?;
    let display = if display_name.trim().is_empty() { name.clone() } else { valid_display(display_name)? };
    let passphrase = generate_passphrase();
    let h = hash(passphrase.clone()).await;
    let user: User = sqlx::query_as(&format!(
        "INSERT INTO users (name, display_name, passphrase_hash, is_admin) VALUES ($1, $2, $3, $4) RETURNING {USER_COLS}"
    ))
    .bind(&name)
    .bind(&display)
    .bind(&h)
    .bind(is_admin)
    .fetch_one(pool)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(d) if d.is_unique_violation() => AccountError::NameTaken,
        e => e.into(),
    })?;
    Ok((user, passphrase))
}

pub async fn by_name(pool: &PgPool, name: &str) -> Result<Option<User>, AccountError> {
    Ok(sqlx::query_as(&format!("SELECT {USER_COLS} FROM users WHERE name = $1"))
        .bind(name.trim().to_ascii_lowercase())
        .fetch_optional(pool)
        .await?)
}

pub async fn list(pool: &PgPool) -> Result<Vec<Listed>, AccountError> {
    Ok(sqlx::query_as(
        "SELECT id, name, display_name, is_admin, disabled, \
         to_char(last_login_at, 'YYYY-MM-DD HH24:MI') AS last_login FROM users ORDER BY name",
    )
    .fetch_all(pool)
    .await?)
}

/// The account for a name and passphrase, if both are right and the
/// account is enabled. Always one Argon2 verification.
pub async fn check_login(pool: &PgPool, name: &str, passphrase: &str) -> Result<Option<User>, AccountError> {
    if passphrase.len() > MAX_PASSPHRASE * 4 {
        return Ok(None);
    }
    let row: Option<(i64, String, bool)> =
        sqlx::query_as("SELECT id, passphrase_hash, disabled FROM users WHERE name = $1")
            .bind(name.trim().to_ascii_lowercase())
            .fetch_optional(pool)
            .await?;
    let stored = row.as_ref().map_or(DUMMY_HASH.to_string(), |r| r.1.clone());
    let ok = verify(passphrase.to_string(), stored).await;
    match row {
        Some((id, _, false)) if ok => {
            let user: User =
                sqlx::query_as(&format!("UPDATE users SET last_login_at = now() WHERE id = $1 RETURNING {USER_COLS}"))
                    .bind(id)
                    .fetch_one(pool)
                    .await?;
            Ok(Some(user))
        }
        _ => Ok(None),
    }
}

fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// A new session; the token goes in the cookie, its hash in the table.
pub async fn start_session(pool: &PgPool, user_id: i64) -> Result<String, AccountError> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).expect("OS randomness");
    let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
    sqlx::query(
        "INSERT INTO sessions (token_sha256, user_id, expires_at) VALUES ($1, $2, now() + make_interval(days => $3))",
    )
    .bind(token_hash(&token))
    .bind(user_id)
    .bind(SESSION_DAYS as i32)
    .execute(pool)
    .await?;
    // Old sessions go when new ones start.
    sqlx::query("DELETE FROM sessions WHERE expires_at < now()").execute(pool).await?;
    Ok(token)
}

pub async fn session_user(pool: &PgPool, token: &str) -> Result<Option<User>, AccountError> {
    Ok(sqlx::query_as(
        "SELECT u.id, u.name, u.display_name, u.is_admin, u.disabled, u.theme, u.quality, u.replay_gain, u.stats_scope, \
         u.hide_greeting, u.recommend_outside, \
         EXISTS (SELECT 1 FROM libraries l WHERE l.owner_id = u.id) AS owns_library, \
         (SELECT count(*) FROM friendships f WHERE f.addressee = u.id AND f.state = 'pending') AS friend_requests, \
         EXISTS (SELECT 1 FROM lastfm_accounts l WHERE l.user_id = u.id AND NOT l.broken) AS lastfm \
         FROM sessions s JOIN users u ON u.id = s.user_id \
         WHERE s.token_sha256 = $1 AND s.expires_at > now() AND NOT u.disabled",
    )
    .bind(token_hash(token))
    .fetch_optional(pool)
    .await?)
}

pub async fn end_session(pool: &PgPool, token: &str) -> Result<(), AccountError> {
    sqlx::query("DELETE FROM sessions WHERE token_sha256 = $1").bind(token_hash(token)).execute(pool).await?;
    Ok(())
}

/// Sign the account out everywhere, except the session `keep` if given.
async fn end_sessions(pool: &PgPool, user_id: i64, keep: Option<&str>) -> Result<(), AccountError> {
    sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND token_sha256 IS DISTINCT FROM $2")
        .bind(user_id)
        .bind(keep.map(token_hash))
        .execute(pool)
        .await?;
    Ok(())
}

/// The person changes their own passphrase; their other sessions end.
pub async fn change_passphrase(
    pool: &PgPool,
    user_id: i64,
    keep_session: &str,
    current: &str,
    new: &str,
    confirm: &str,
) -> Result<(), AccountError> {
    let stored: String = sqlx::query_scalar("SELECT passphrase_hash FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_optional(pool)
        .await?
        .ok_or(AccountError::NotFound)?;
    if !verify(current.to_string(), stored).await {
        return Err(AccountError::WrongPassphrase);
    }
    valid_passphrase(new)?;
    if new != confirm {
        return Err(AccountError::Mismatch);
    }
    let h = hash(new.to_string()).await;
    sqlx::query("UPDATE users SET passphrase_hash = $2 WHERE id = $1").bind(user_id).bind(h).execute(pool).await?;
    end_sessions(pool, user_id, Some(keep_session)).await
}

pub const THEMES: &[&str] = &["system", "dark", "light"];

/// The person's look: follow the system, or always dark or light.
pub async fn set_theme(pool: &PgPool, user_id: i64, theme: &str) -> Result<(), AccountError> {
    if !THEMES.contains(&theme) {
        return Err(AccountError::NotFound);
    }
    sqlx::query("UPDATE users SET theme = $2 WHERE id = $1").bind(user_id).bind(theme).execute(pool).await?;
    Ok(())
}

/// Whether home greets the person (phase 6 step 0).
pub async fn set_greeting(pool: &PgPool, user_id: i64, show: bool) -> Result<(), AccountError> {
    sqlx::query("UPDATE users SET hide_greeting = $2 WHERE id = $1").bind(user_id).bind(!show).execute(pool).await?;
    Ok(())
}

pub const QUALITIES: &[&str] = &["original", "opus", "mp3"];
pub const REPLAY_GAIN: &[&str] = &["off", "track", "album", "auto"];

/// What the web player streams and whether it applies ReplayGain.
pub async fn set_playback(pool: &PgPool, user_id: i64, quality: &str, replay_gain: &str) -> Result<(), AccountError> {
    if !QUALITIES.contains(&quality) || !REPLAY_GAIN.contains(&replay_gain) {
        return Err(AccountError::NotFound);
    }
    sqlx::query("UPDATE users SET quality = $2, replay_gain = $3 WHERE id = $1")
        .bind(user_id)
        .bind(quality)
        .bind(replay_gain)
        .execute(pool)
        .await?;
    Ok(())
}

/// A new generated passphrase for an account; all its sessions and
/// devices end (decision 61).
pub async fn reset_passphrase(pool: &PgPool, user_id: i64) -> Result<String, AccountError> {
    let passphrase = generate_passphrase();
    let h = hash(passphrase.clone()).await;
    let n = sqlx::query("UPDATE users SET passphrase_hash = $2 WHERE id = $1")
        .bind(user_id)
        .bind(h)
        .execute(pool)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(AccountError::NotFound);
    }
    end_sessions(pool, user_id, None).await?;
    crate::devices::end_all(pool, user_id).await?;
    Ok(passphrase)
}

/// Whether the change would leave no enabled admin. Runs in the
/// transaction that makes the change, with the admin rows locked.
async fn last_admin(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, target: i64) -> Result<bool, AccountError> {
    let admins: Vec<i64> = sqlx::query_scalar("SELECT id FROM users WHERE is_admin AND NOT disabled FOR UPDATE")
        .fetch_all(&mut **tx)
        .await?;
    Ok(admins == [target])
}

pub async fn set_admin(pool: &PgPool, actor: i64, target: i64, admin: bool) -> Result<(), AccountError> {
    let mut tx = pool.begin().await?;
    if !admin && last_admin(&mut tx, target).await? {
        return Err(AccountError::LastAdmin);
    }
    if !admin && actor == target {
        return Err(AccountError::NotYourself);
    }
    let n = sqlx::query("UPDATE users SET is_admin = $2 WHERE id = $1")
        .bind(target)
        .bind(admin)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(AccountError::NotFound);
    }
    tx.commit().await?;
    Ok(())
}

pub async fn set_disabled(pool: &PgPool, actor: i64, target: i64, disabled: bool) -> Result<(), AccountError> {
    if disabled && actor == target {
        return Err(AccountError::NotYourself);
    }
    let mut tx = pool.begin().await?;
    if disabled && last_admin(&mut tx, target).await? {
        return Err(AccountError::LastAdmin);
    }
    let n = sqlx::query("UPDATE users SET disabled = $2 WHERE id = $1")
        .bind(target)
        .bind(disabled)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(AccountError::NotFound);
    }
    tx.commit().await?;
    if disabled {
        end_sessions(pool, target, None).await?;
        crate::devices::end_all(pool, target).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(valid_name(" Anna ").unwrap(), "anna");
        assert_eq!(valid_name("j.de-vries_2").unwrap(), "j.de-vries_2");
        assert!(valid_name("").is_err());
        assert!(valid_name("anna smith").is_err());
        assert!(valid_name("änna").is_err());
        assert!(valid_name(&"a".repeat(33)).is_err());
    }

    #[test]
    fn generated_passphrases() {
        let p = generate_passphrase();
        assert_eq!(p.len(), 24, "{p}");
        assert_eq!(p.matches('-').count(), 4);
        assert!(p.bytes().all(|b| b == b'-' || b"abcdefghjkmnpqrstuvwxyz23456789".contains(&b)));
        assert_ne!(p, generate_passphrase());
        assert!(valid_passphrase(&p).is_ok());
    }

    #[test]
    fn hashing_round_trips_and_the_dummy_is_valid() {
        let h = hash_blocking("correct horse battery");
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_blocking("correct horse battery", &h));
        assert!(!verify_blocking("wrong", &h));
        assert!(PasswordHash::new(DUMMY_HASH).is_ok());
        assert!(!verify_blocking("anything", DUMMY_HASH));
    }
}
