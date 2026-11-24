//! Pairing (decision 61), before the phone has a token: ask the server
//! for a code, then poll until the person answers on the web.

use std::time::Duration;

use cdrack_core::api;

use crate::{ClientError, Result, json};

fn http() -> Result<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    crate::tls::apply(reqwest::Client::builder())
        .user_agent(format!("CDRack-Android/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| ClientError::Storage(format!("HTTP client: {e}")))
}

fn url(server: &str, path: &str) -> String {
    format!("{}/api/v1{path}", server.trim_end_matches('/'))
}

/// Ask `server` for a code to show (`device_name`: "Pixel 10 Pro").
pub async fn start(server: &str, device_name: &str) -> Result<api::PairingStarted> {
    let body = api::PairingRequest { device_name: device_name.to_string() };
    json(http()?.post(url(server, "/pairings")).json(&body).send().await?).await
}

/// One poll; call every `interval_s` while the answer is `Waiting`.
pub async fn poll(server: &str, poll: &str) -> Result<api::PollAnswer> {
    let body = api::PollRequest { poll: poll.to_string() };
    json(http()?.post(url(server, "/pairings/poll")).json(&body).send().await?).await
}
