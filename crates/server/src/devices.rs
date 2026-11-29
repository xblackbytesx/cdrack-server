//! Devices and pairing (decision 61). A phone asks for a code and shows
//! it; the person types it under Settings, Devices and approves; the
//! phone's next poll collects its bearer token, once. Codes last
//! [`PAIRING_MINUTES`] and are single use; only SHA-256 of the poll secret
//! and of the token is stored. Revoking deletes the device: its next
//! request is refused.

use base64::Engine as _;
use cdrack_core::api::{self, CODE_ALPHABET, CODE_LEN};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::accounts::User;

pub const PAIRING_MINUTES: i32 = 10;
/// How often the phone is told to poll.
pub const POLL_INTERVAL_S: u32 = 3;
/// `last_used_at` is written at most this often per device.
const LAST_USED_EVERY_S: i32 = 60;

#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    #[error("Give the device a name of 1 to 64 characters.")]
    BadName,
    #[error("No device is waiting with that code. Check it, or ask for a new code on the phone.")]
    NoSuchCode,
    #[error("No such device.")]
    NotFound,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// A device name: trimmed, 1 to 64 characters, no control characters.
pub fn valid_name(s: &str) -> Result<String, DeviceError> {
    let n = s.trim();
    if (1..=64).contains(&n.chars().count()) && !n.chars().any(char::is_control) {
        Ok(n.to_string())
    } else {
        Err(DeviceError::BadName)
    }
}

fn sha(s: &str) -> Vec<u8> {
    Sha256::digest(s.as_bytes()).to_vec()
}

fn secret() -> String {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).expect("OS randomness");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
}

/// 43 characters of base64url: the shape of every secret handed out here.
pub fn secret_shaped(s: &str) -> bool {
    s.len() == 43 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn code() -> String {
    let mut out = String::with_capacity(CODE_LEN);
    while out.len() < CODE_LEN {
        let mut b = [0u8; 16];
        getrandom::fill(&mut b).expect("OS randomness");
        for x in b {
            // Rejection sampling: 248 = 31 * 8, no bias.
            if usize::from(x) < CODE_ALPHABET.len() * 8 && out.len() < CODE_LEN {
                out.push(char::from(CODE_ALPHABET[usize::from(x) % CODE_ALPHABET.len()]));
            }
        }
    }
    out
}

/// A new pairing for a phone: its code and poll secret.
pub async fn start(pool: &PgPool, device_name: &str) -> Result<api::PairingStarted, DeviceError> {
    let name = valid_name(device_name)?;
    sqlx::query("DELETE FROM pairings WHERE expires_at < now()").execute(pool).await?;
    let poll = secret();
    // A clash of 40-bit codes among a handful of live ones is rare; retry.
    for _ in 0..5 {
        let c = code();
        let r = sqlx::query(
            "INSERT INTO pairings (code, poll_sha256, device_name, expires_at) \
             VALUES ($1, $2, $3, now() + make_interval(mins => $4))",
        )
        .bind(&c)
        .bind(sha(&poll))
        .bind(&name)
        .bind(PAIRING_MINUTES)
        .execute(pool)
        .await;
        match r {
            Ok(_) => {
                return Ok(api::PairingStarted {
                    approve_path: format!("/settings/devices?code={}", api::show_code(&c)),
                    code: api::show_code(&c),
                    poll,
                    expires_in_s: PAIRING_MINUTES as u32 * 60,
                    interval_s: POLL_INTERVAL_S,
                });
            }
            Err(sqlx::Error::Database(d)) if d.is_unique_violation() => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(DeviceError::Db(sqlx::Error::Protocol("no free pairing code".into())))
}

/// A pairing waiting for an answer, as the approve page shows it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Waiting {
    pub code: String,
    pub device_name: String,
    pub minutes_left: i32,
}

/// The waiting pairing with this code, if any (typed form accepted).
pub async fn waiting(pool: &PgPool, typed: &str) -> Result<Option<Waiting>, DeviceError> {
    let Some(c) = api::normalize_code(typed) else { return Ok(None) };
    Ok(sqlx::query_as(
        "SELECT code, device_name, \
         GREATEST(1, ceil(extract(epoch FROM expires_at - now()) / 60))::int AS minutes_left \
         FROM pairings WHERE code = $1 AND state = 'waiting' AND expires_at > now()",
    )
    .bind(c)
    .fetch_optional(pool)
    .await?)
}

/// Approve (with the name the person chose) or refuse a waiting pairing.
/// The device becomes `user_id`'s when its phone collects the token.
pub async fn answer(pool: &PgPool, user_id: i64, typed: &str, approve: bool, name: &str) -> Result<(), DeviceError> {
    let c = api::normalize_code(typed).ok_or(DeviceError::NoSuchCode)?;
    let name = if approve { Some(valid_name(name)?) } else { None };
    let n = sqlx::query(
        "UPDATE pairings SET state = $3, user_id = $2, device_name = COALESCE($4, device_name) \
         WHERE code = $1 AND state = 'waiting' AND expires_at > now()",
    )
    .bind(c)
    .bind(user_id)
    .bind(if approve { "approved" } else { "refused" })
    .bind(name)
    .execute(pool)
    .await?
    .rows_affected();
    if n == 0 { Err(DeviceError::NoSuchCode) } else { Ok(()) }
}

/// The phone's poll. Approved: the device is made and its token returned,
/// once; the pairing is gone after any final answer.
pub async fn poll(pool: &PgPool, poll: &str) -> Result<api::PollAnswer, DeviceError> {
    use api::PairingState as S;
    let none = |state| api::PollAnswer { state, token: None, me: None };
    if !secret_shaped(poll) {
        return Ok(none(S::Expired));
    }
    let mut tx = pool.begin().await?;
    let row: Option<(i64, String, String, Option<i64>, bool)> = sqlx::query_as(
        "SELECT id, state, device_name, user_id, expires_at > now() FROM pairings WHERE poll_sha256 = $1 FOR UPDATE",
    )
    .bind(sha(poll))
    .fetch_optional(&mut *tx)
    .await?;
    let Some((id, state, device_name, user_id, live)) = row else { return Ok(none(S::Expired)) };
    if state == "waiting" && live {
        return Ok(none(S::Waiting));
    }
    sqlx::query("DELETE FROM pairings WHERE id = $1").bind(id).execute(&mut *tx).await?;
    let answer = match (state.as_str(), user_id) {
        ("approved", Some(uid)) if live => {
            let user: Option<(String, String, String, bool)> = sqlx::query_as(
                "SELECT name, display_name, replay_gain, hide_greeting FROM users WHERE id = $1 AND NOT disabled",
            )
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await?;
            match user {
                Some((uname, display_name, replay_gain, hide_greeting)) => {
                    let token = secret();
                    let device_id: i64 = sqlx::query_scalar(
                        "INSERT INTO devices (user_id, name, token_sha256) VALUES ($1, $2, $3) RETURNING id",
                    )
                    .bind(uid)
                    .bind(&device_name)
                    .bind(sha(&token))
                    .fetch_one(&mut *tx)
                    .await?;
                    api::PollAnswer {
                        state: S::Approved,
                        token: Some(token),
                        me: Some(api::Me {
                            account: api::Account { id: uid, name: uname, display_name },
                            device: api::Device { id: device_id, name: device_name },
                            server_version: env!("CARGO_PKG_VERSION").into(),
                            replay_gain,
                            hide_greeting,
                        }),
                    }
                }
                None => none(S::Expired),
            }
        }
        ("refused", _) if live => none(S::Refused),
        _ => none(S::Expired),
    };
    tx.commit().await?;
    Ok(answer)
}

/// A device and its account, for a bearer token.
#[derive(Debug, Clone)]
pub struct DeviceUser {
    pub user: User,
    pub device: api::Device,
}

impl DeviceUser {
    pub fn me(&self) -> api::Me {
        api::Me {
            account: api::Account {
                id: self.user.id,
                name: self.user.name.clone(),
                display_name: self.user.display_name.clone(),
            },
            device: self.device.clone(),
            server_version: env!("CARGO_PKG_VERSION").into(),
            replay_gain: self.user.replay_gain.clone(),
            hide_greeting: self.user.hide_greeting,
        }
    }
}

#[derive(sqlx::FromRow)]
struct AuthRow {
    device_id: i64,
    device_name: String,
    stale: bool,
    #[sqlx(flatten)]
    user: User,
}

/// The device and account a token belongs to; none for an unknown or
/// revoked token or a disabled account. Notes the use, at most once a
/// minute.
pub async fn authenticate(pool: &PgPool, token: &str) -> Result<Option<DeviceUser>, DeviceError> {
    if !secret_shaped(token) {
        return Ok(None);
    }
    let row: Option<AuthRow> = sqlx::query_as(
        "SELECT d.id AS device_id, d.name AS device_name, \
         d.last_used_at IS NULL OR d.last_used_at < now() - make_interval(secs => $2) AS stale, \
         u.id, u.name, u.display_name, u.is_admin, u.disabled, u.theme, u.quality, u.replay_gain, u.stats_scope, \
         u.hide_greeting, u.recommend_outside FROM devices d JOIN users u ON u.id = d.user_id WHERE d.token_sha256 = $1 AND NOT u.disabled",
    )
    .bind(sha(token))
    .bind(f64::from(LAST_USED_EVERY_S))
    .fetch_optional(pool)
    .await?;
    let Some(r) = row else { return Ok(None) };
    if r.stale {
        sqlx::query("UPDATE devices SET last_used_at = now() WHERE id = $1").bind(r.device_id).execute(pool).await?;
    }
    Ok(Some(DeviceUser { user: r.user, device: api::Device { id: r.device_id, name: r.device_name } }))
}

/// A device in the person's list.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Listed {
    pub id: i64,
    pub name: String,
    pub added: String,
    pub last_used: Option<String>,
}

pub async fn list(pool: &PgPool, user_id: i64) -> Result<Vec<Listed>, DeviceError> {
    Ok(sqlx::query_as(
        "SELECT id, name, to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD') AS added, \
         to_char(last_used_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI') AS last_used \
         FROM devices WHERE user_id = $1 ORDER BY created_at, id",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?)
}

pub async fn rename(pool: &PgPool, user_id: i64, id: i64, name: &str) -> Result<(), DeviceError> {
    let name = valid_name(name)?;
    let n = sqlx::query("UPDATE devices SET name = $3 WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user_id)
        .bind(name)
        .execute(pool)
        .await?
        .rows_affected();
    if n == 0 { Err(DeviceError::NotFound) } else { Ok(()) }
}

/// Revoke: the device's next request is refused.
pub async fn revoke(pool: &PgPool, user_id: i64, id: i64) -> Result<(), DeviceError> {
    let n = sqlx::query("DELETE FROM devices WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user_id)
        .execute(pool)
        .await?
        .rows_affected();
    if n == 0 { Err(DeviceError::NotFound) } else { Ok(()) }
}

/// Every device of an account goes, and pairings it approved that no
/// phone collected yet (a disabled account, a reset passphrase).
pub async fn end_all(pool: &PgPool, user_id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM devices WHERE user_id = $1").bind(user_id).execute(pool).await?;
    sqlx::query("DELETE FROM pairings WHERE user_id = $1").bind(user_id).execute(pool).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_and_secrets() {
        let c = code();
        assert_eq!(c.len(), CODE_LEN);
        assert_eq!(api::normalize_code(&c).as_deref(), Some(c.as_str()));
        assert_ne!(c, code());
        assert!(secret_shaped(&secret()));
        assert!(!secret_shaped("short"));
        assert!(!secret_shaped(&format!("{}=", "a".repeat(42))));
    }

    #[test]
    fn names() {
        assert_eq!(valid_name("  Pixel 10 Pro ").unwrap(), "Pixel 10 Pro");
        assert!(valid_name("").is_err());
        assert!(valid_name("a\nb").is_err());
        assert!(valid_name(&"x".repeat(65)).is_err());
        assert!(valid_name(&"é".repeat(64)).is_ok());
    }
}
