//! Scrobbling to Last.fm (decision 48, phase 3 step 6). The operator sets
//! an API key and secret and the server's public address; each person
//! connects through Last.fm's own sign-in (web auth) and the session key
//! Last.fm returns is kept until they disconnect.
//!
//! Listens made while connected wait in the log as `pending`; a background
//! sender posts them in batches of up to 50, oldest first, one request a
//! second at most. Last.fm takes listens up to 14 days old: older ones are
//! marked `too_old` and stay in the log. A refused session key stops that
//! account's sending until it connects again (its listens keep waiting);
//! any other failure backs off, from a minute up to six hours. Now playing
//! goes out when a track starts, best effort.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use md5::{Digest, Md5};
use sqlx::PgPool;

/// Last.fm's oldest accepted listen is 14 days; ten minutes' margin.
const TOO_OLD: &str = "13 days 23 hours 50 minutes";
/// Scrobbles per request (Last.fm's limit).
pub const BATCH: i64 = 50;

#[derive(Debug, Clone)]
pub struct Settings {
    pub key: String,
    pub secret: String,
    /// `CDRACK_PUBLIC_URL`, without a trailing slash: where Last.fm's
    /// sign-in returns (declared, never taken from a request).
    pub public_url: String,
    /// The API endpoint (a stand-in in tests).
    pub api_url: String,
    /// The sign-in page.
    pub auth_url: String,
}

pub struct Lastfm {
    pub settings: Settings,
    http: reqwest::Client,
    /// Wakes the sender when a listen is waiting.
    pub wake: tokio::sync::Notify,
}

/// What went wrong talking to Last.fm.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// The session key (or the sign-in token) was refused: the person
    /// connects again.
    #[error("Last.fm refused the connection ({0}); connect again")]
    Session(String),
    /// Anything else: tried again later.
    #[error("{0}")]
    Other(String),
}

/// Last.fm's signature: the parameters sorted by name, names and values
/// run together, the secret appended, MD5 in hex. `format` and `callback`
/// are not signed.
pub fn sign(params: &[(&str, String)], secret: &str) -> String {
    let mut sorted: Vec<&(&str, String)> = params.iter().filter(|(k, _)| *k != "format" && *k != "callback").collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let mut h = Md5::new();
    for (k, v) in sorted {
        h.update(k.as_bytes());
        h.update(v.as_bytes());
    }
    h.update(secret.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// One listen as Last.fm is told about it.
#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct Played {
    pub artist: Option<String>,
    pub title: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track_number: Option<i32>,
    pub duration_ms: Option<i32>,
}

impl Played {
    /// The track parameters, `[i]`-suffixed for a batch.
    fn params(&self, suffix: &str, out: &mut Vec<(String, String)>) {
        let mut put = |k: &str, v: Option<String>| {
            if let Some(v) = v.filter(|v| !v.trim().is_empty()) {
                out.push((format!("{k}{suffix}"), v));
            }
        };
        put("artist", self.artist.clone());
        put("track", self.title.clone());
        put("album", self.album.clone());
        // Only when it differs: Last.fm reads a missing one as the artist.
        put("albumArtist", self.album_artist.clone().filter(|a| Some(a) != self.artist.as_ref()));
        put("trackNumber", self.track_number.filter(|n| *n > 0).map(|n| n.to_string()));
        put("duration", self.duration_ms.filter(|d| *d > 0).map(|d| ((d + 500) / 1000).to_string()));
    }
}

impl Lastfm {
    pub fn new(settings: Settings) -> Result<Arc<Self>> {
        Ok(Arc::new(Lastfm { settings, http: crate::lyrics::client()?, wake: tokio::sync::Notify::new() }))
    }

    /// Where Connect sends the person: Last.fm's sign-in, coming back to
    /// our callback with `state` (ours) and `token` (Last.fm's).
    pub fn connect_url(&self, state: &str) -> Result<String> {
        let cb = format!("{}/settings/lastfm/callback?state={state}", self.settings.public_url);
        let url =
            reqwest::Url::parse_with_params(&self.settings.auth_url, &[("api_key", &self.settings.key), ("cb", &cb)])
                .context("the Last.fm sign-in address")?;
        Ok(url.into())
    }

    async fn call(&self, method: &str, mut params: Vec<(String, String)>) -> Result<serde_json::Value, CallError> {
        params.push(("method".into(), method.into()));
        params.push(("api_key".into(), self.settings.key.clone()));
        let borrowed: Vec<(&str, String)> = params.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        let sig = sign(&borrowed, &self.settings.secret);
        params.push(("api_sig".into(), sig));
        params.push(("format".into(), "json".into()));
        let resp = self
            .http
            .post(&self.settings.api_url)
            .form(&params)
            .send()
            .await
            .map_err(|e| CallError::Other(format!("Last.fm could not be reached: {e}")))?;
        let status = resp.status();
        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|_| CallError::Other(format!("Last.fm answered {status} without its usual reply")))?;
        if let Some(code) = body.get("error").and_then(serde_json::Value::as_i64) {
            let message = body.get("message").and_then(|m| m.as_str()).unwrap_or("no message").to_string();
            // 4 authentication failed, 9 invalid session key, 14 and 15
            // token not authorized or expired.
            return Err(if matches!(code, 4 | 9 | 14 | 15) {
                CallError::Session(format!("error {code}: {message}"))
            } else {
                CallError::Other(format!("Last.fm error {code}: {message}"))
            });
        }
        if !status.is_success() {
            return Err(CallError::Other(format!("Last.fm answered {status}")));
        }
        Ok(body)
    }

    /// The sign-in token for a session: the Last.fm name and session key.
    pub async fn session(&self, token: &str) -> Result<(String, String), CallError> {
        let v = self.call("auth.getSession", vec![("token".into(), token.into())]).await?;
        let s = &v["session"];
        match (s["name"].as_str(), s["key"].as_str()) {
            (Some(n), Some(k)) if !k.is_empty() => Ok((n.to_string(), k.to_string())),
            _ => Err(CallError::Other("Last.fm's sign-in answer had no session".into())),
        }
    }

    pub async fn now_playing(&self, session_key: &str, p: &Played) -> Result<(), CallError> {
        let mut params = vec![("sk".to_string(), session_key.to_string())];
        p.params("", &mut params);
        self.call("track.updateNowPlaying", params).await.map(|_| ())
    }

    /// Scrobble a batch; per listen, `None` when accepted or why Last.fm
    /// ignored it.
    pub async fn scrobble(&self, session_key: &str, batch: &[(i64, Played)]) -> Result<Vec<Option<String>>, CallError> {
        let mut params = vec![("sk".to_string(), session_key.to_string())];
        for (i, (started, p)) in batch.iter().enumerate() {
            let suffix = format!("[{i}]");
            p.params(&suffix, &mut params);
            params.push((format!("timestamp{suffix}"), started.to_string()));
        }
        let v = self.call("track.scrobble", params).await?;
        // One scrobble comes back as an object, several as a list.
        let items: Vec<serde_json::Value> = match &v["scrobbles"]["scrobble"] {
            serde_json::Value::Array(a) => a.clone(),
            serde_json::Value::Null => Vec::new(),
            one => vec![one.clone()],
        };
        if items.len() != batch.len() {
            return Err(CallError::Other(format!("Last.fm answered for {} of {} listens", items.len(), batch.len())));
        }
        Ok(items
            .iter()
            .map(|it| {
                let m = &it["ignoredMessage"];
                let code =
                    m["code"].as_str().and_then(|c| c.parse::<i64>().ok()).or_else(|| m["code"].as_i64()).unwrap_or(0);
                (code != 0).then(|| {
                    let text = m["#text"].as_str().unwrap_or("").trim();
                    if text.is_empty() {
                        format!("ignored by Last.fm (code {code})")
                    } else {
                        format!("ignored by Last.fm: {text}")
                    }
                })
            })
            .collect())
    }
}

// ---------------------------------------------------------------- accounts

/// A person's connection, for Settings.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Connection {
    pub name: String,
    pub broken: bool,
    pub last_error: Option<String>,
    pub last_sent: Option<String>,
    pub pending: i64,
    pub sent: i64,
    pub failed: i64,
    pub too_old: i64,
}

pub async fn connection(pool: &PgPool, user: i64) -> sqlx::Result<Option<Connection>> {
    sqlx::query_as(
        "SELECT a.name, a.broken, a.last_error, to_char(a.last_sent_at, 'YYYY-MM-DD HH24:MI') AS last_sent, \
           count(*) FILTER (WHERE l.scrobble = 'pending') AS pending, \
           count(*) FILTER (WHERE l.scrobble = 'sent') AS sent, \
           count(*) FILTER (WHERE l.scrobble = 'failed') AS failed, \
           count(*) FILTER (WHERE l.scrobble = 'too_old') AS too_old \
         FROM lastfm_accounts a LEFT JOIN listens l ON l.user_id = a.user_id \
         WHERE a.user_id = $1 GROUP BY a.user_id",
    )
    .bind(user)
    .fetch_optional(pool)
    .await
}

/// A one-use state for the sign-in round trip (old ones are cleared).
pub async fn new_state(pool: &PgPool, user: i64) -> Result<String> {
    use base64::Engine as _;
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    let state = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    sqlx::query("DELETE FROM lastfm_states WHERE created_at < now() - interval '10 minutes'").execute(pool).await?;
    sqlx::query("INSERT INTO lastfm_states (state, user_id) VALUES ($1, $2)")
        .bind(&state)
        .bind(user)
        .execute(pool)
        .await?;
    Ok(state)
}

/// Use a state once: true when it is this account's and fresh.
pub async fn take_state(pool: &PgPool, user: i64, state: &str) -> sqlx::Result<bool> {
    let hit: Option<i32> = sqlx::query_scalar(
        "DELETE FROM lastfm_states WHERE state = $1 AND user_id = $2 AND created_at > now() - interval '10 minutes' \
         RETURNING 1",
    )
    .bind(state)
    .bind(user)
    .fetch_optional(pool)
    .await?;
    Ok(hit.is_some())
}

/// Keep the session Last.fm gave; a reconnection clears any error.
pub async fn save(pool: &PgPool, user: i64, name: &str, session_key: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO lastfm_accounts (user_id, name, session_key) VALUES ($1, $2, $3) \
         ON CONFLICT (user_id) DO UPDATE SET name = EXCLUDED.name, session_key = EXCLUDED.session_key, \
           connected_at = now(), broken = false, failures = 0, retry_after = NULL, last_error = NULL",
    )
    .bind(user)
    .bind(name)
    .bind(session_key)
    .execute(pool)
    .await?;
    Ok(())
}

/// Forget the session key; waiting listens are no longer to be sent.
pub async fn disconnect(pool: &PgPool, user: i64) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM lastfm_accounts WHERE user_id = $1").bind(user).execute(&mut *tx).await?;
    sqlx::query("UPDATE listens SET scrobble = 'none' WHERE user_id = $1 AND scrobble = 'pending'")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

/// Tell Last.fm what this person started playing, if they are connected
/// and may read the track. Errors are only logged: it is a courtesy.
pub async fn now_playing(pool: &PgPool, lf: &Lastfm, user: i64, track: i64) -> Result<()> {
    let key: Option<String> =
        sqlx::query_scalar("SELECT session_key FROM lastfm_accounts WHERE user_id = $1 AND NOT broken")
            .bind(user)
            .fetch_optional(pool)
            .await?;
    let Some(key) = key else { return Ok(()) };
    let libs = crate::libraries::readable(pool, user).await.map_err(|e| anyhow::anyhow!("{e}"))?;
    let played: Option<Played> = sqlx::query_as(
        "SELECT artist, title, album, album_artist, track_number, duration_ms::int AS duration_ms FROM tracks \
         WHERE id = $1 AND library_id = ANY($2) AND missing_since IS NULL",
    )
    .bind(track)
    .bind(&libs)
    .fetch_optional(pool)
    .await?;
    let Some(p) = played.filter(|p| p.artist.is_some() && p.title.is_some()) else { return Ok(()) };
    match lf.now_playing(&key, &p).await {
        Err(CallError::Session(e)) => mark_broken(pool, user, &e).await?,
        Err(CallError::Other(e)) => tracing::debug!(error = %e, "Last.fm now playing"),
        Ok(()) => {}
    }
    Ok(())
}

async fn mark_broken(pool: &PgPool, user: i64, why: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE lastfm_accounts SET broken = true, last_error = $2 WHERE user_id = $1")
        .bind(user)
        .bind(why)
        .execute(pool)
        .await?;
    Ok(())
}

// ------------------------------------------------------------------ sender

/// The wait after `failures` failed requests in a row: a minute, doubling,
/// at most six hours.
pub fn back_off(failures: i32) -> Duration {
    let n = failures.clamp(1, 20) as u32 - 1;
    Duration::from_secs((60u64 << n.min(9)).min(6 * 3600))
}

#[derive(sqlx::FromRow)]
struct Waiting {
    id: i64,
    started: i64,
    #[sqlx(flatten)]
    played: Played,
}

/// Send one batch for the account whose oldest listen has waited longest.
/// `Ok(false)`: nothing to send now.
pub async fn send_next(pool: &PgPool, lf: &Lastfm) -> Result<bool> {
    sqlx::query(&format!(
        "UPDATE listens SET scrobble = 'too_old' WHERE scrobble = 'pending' AND started_at < now() - interval '{TOO_OLD}'"
    ))
    .execute(pool)
    .await?;
    let next: Option<(i64, String)> = sqlx::query_as(
        "SELECT a.user_id, a.session_key FROM lastfm_accounts a \
         JOIN LATERAL (SELECT min(started_at) AS oldest FROM listens l \
           WHERE l.user_id = a.user_id AND l.scrobble = 'pending') w ON w.oldest IS NOT NULL \
         WHERE NOT a.broken AND (a.retry_after IS NULL OR a.retry_after <= now()) \
         ORDER BY w.oldest LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    let Some((user, key)) = next else { return Ok(false) };
    let waiting: Vec<Waiting> = sqlx::query_as(
        "SELECT id, extract(epoch FROM started_at)::bigint AS started, artist, title, album, album_artist, \
           track_number, duration_ms FROM listens \
         WHERE user_id = $1 AND scrobble = 'pending' ORDER BY started_at, id LIMIT $2",
    )
    .bind(user)
    .bind(BATCH)
    .fetch_all(pool)
    .await?;
    // Last.fm needs an artist and a title.
    let (ok, bare): (Vec<Waiting>, Vec<Waiting>) = waiting.into_iter().partition(|w| {
        w.played.artist.as_deref().is_some_and(|a| !a.trim().is_empty())
            && w.played.title.as_deref().is_some_and(|t| !t.trim().is_empty())
    });
    if !bare.is_empty() {
        let ids: Vec<i64> = bare.iter().map(|w| w.id).collect();
        sqlx::query(
            "UPDATE listens SET scrobble = 'failed', scrobble_note = 'no artist or title to send' WHERE id = ANY($1)",
        )
        .bind(&ids)
        .execute(pool)
        .await?;
    }
    if ok.is_empty() {
        return Ok(true);
    }
    let batch: Vec<(i64, Played)> = ok.iter().map(|w| (w.started, w.played.clone())).collect();
    match lf.scrobble(&key, &batch).await {
        Ok(results) => {
            let mut tx = pool.begin().await?;
            for (w, r) in ok.iter().zip(results) {
                sqlx::query("UPDATE listens SET scrobble = $2, scrobble_note = $3 WHERE id = $1")
                    .bind(w.id)
                    .bind(if r.is_none() { "sent" } else { "failed" })
                    .bind(r)
                    .execute(&mut *tx)
                    .await?;
            }
            sqlx::query(
                "UPDATE lastfm_accounts SET failures = 0, retry_after = NULL, last_error = NULL, last_sent_at = now() \
                 WHERE user_id = $1",
            )
            .bind(user)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        Err(CallError::Session(e)) => {
            tracing::warn!(user, error = %e, "Last.fm refused a session key; waiting for the person to connect again");
            mark_broken(pool, user, &e).await?;
        }
        Err(CallError::Other(e)) => {
            let failures: i32 = sqlx::query_scalar(
                "UPDATE lastfm_accounts SET failures = failures + 1 WHERE user_id = $1 RETURNING failures",
            )
            .bind(user)
            .fetch_one(pool)
            .await?;
            let wait = back_off(failures);
            tracing::warn!(user, error = %e, retry_in = ?wait, "Last.fm scrobbling failed");
            sqlx::query(
                "UPDATE lastfm_accounts SET retry_after = now() + make_interval(secs => $2), last_error = $3 \
                 WHERE user_id = $1",
            )
            .bind(user)
            .bind(wait.as_secs_f64())
            .bind(&e)
            .execute(pool)
            .await?;
        }
    }
    Ok(true)
}

/// The sender: a batch a second while there is work; otherwise woken by a
/// new listen, or a look every minute (for back-offs running out).
pub fn spawn(pool: PgPool, lf: Arc<Lastfm>) {
    tokio::spawn(async move {
        loop {
            let pause = match send_next(&pool, &lf).await {
                Ok(true) => Some(Duration::from_secs(1)),
                Ok(false) => None,
                Err(e) => {
                    tracing::warn!(error = %format!("{e:#}"), "Last.fm sender");
                    Some(Duration::from_secs(60))
                }
            };
            match pause {
                Some(d) => tokio::time::sleep(d).await,
                None => {
                    let _ = tokio::time::timeout(Duration::from_secs(60), lf.wake.notified()).await;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_is_lastfm_s() {
        // Sorted by name, format left out, secret last.
        let p = [
            ("method", "auth.getSession".to_string()),
            ("api_key", "k".into()),
            ("token", "t".into()),
            ("format", "json".into()),
        ];
        let expected: String =
            Md5::digest(b"api_keykmethodauth.getSessiontokentsecret").iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(sign(&p, "secret"), expected);
    }

    #[test]
    fn back_off_doubles_to_six_hours() {
        assert_eq!(back_off(1), Duration::from_secs(60));
        assert_eq!(back_off(2), Duration::from_secs(120));
        assert_eq!(back_off(30), Duration::from_secs(6 * 3600));
    }

    #[test]
    fn album_artist_only_when_it_differs() {
        let p = Played {
            artist: Some("A".into()),
            title: Some("T".into()),
            album_artist: Some("A".into()),
            duration_ms: Some(181_600),
            track_number: Some(0),
            ..Played::default()
        };
        let mut out = Vec::new();
        p.params("[0]", &mut out);
        let keys: Vec<&str> = out.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["artist[0]", "track[0]", "duration[0]"]);
        assert_eq!(out[2].1, "182");
    }
}
