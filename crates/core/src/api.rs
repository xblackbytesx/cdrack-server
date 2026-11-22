//! `/api/v1`, the phone's contract (decision 60): request and answer types
//! shared by the server and `cdrack-client`. `v1` only grows by new
//! fields; readers ignore fields they do not know (serde's default, never
//! `deny_unknown_fields`), and new fields carry `#[serde(default)]` so an
//! older server's answers still read. Described in `docs/api-v1.md`.

use serde::{Deserialize, Serialize};

/// Every refusal: a stable machine `error` and a sentence for the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
    pub message: String,
}

/// `POST /api/v1/pairings`: the phone asks for a code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingRequest {
    /// What the device calls itself ("Pixel 10 Pro"); the person may
    /// rename it when approving.
    pub device_name: String,
}

/// The code to show and the secret to poll with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingStarted {
    /// Shown on the phone, typed under Settings, Devices on the web
    /// (`XXXX-XXXX`, no look-alike characters; case and dashes ignored).
    pub code: String,
    /// Kept by the phone only: proves it asked for this code.
    pub poll: String,
    pub expires_in_s: u32,
    /// How often to poll.
    pub interval_s: u32,
    /// The web page that takes this code, relative to the server's
    /// address (for a QR code on the phone).
    pub approve_path: String,
}

/// `POST /api/v1/pairings/poll`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollRequest {
    pub poll: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingState {
    /// Not answered yet: poll again after `interval_s`.
    Waiting,
    /// Approved: `token` is in this answer, once.
    Approved,
    /// The person refused.
    Refused,
    /// Expired, already used, or never issued: ask for a new code.
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollAnswer {
    pub state: PairingState,
    /// The device's bearer token, only with `Approved` and only once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub me: Option<Me>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: i64,
    pub name: String,
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: i64,
    pub name: String,
}

/// `GET /api/v1/me`: who this token is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Me {
    pub account: Account,
    pub device: Device,
    /// The server's version (`CARGO_PKG_VERSION`).
    #[serde(default)]
    pub server_version: String,
}

/// A pairing code as typed: letters upper-cased, spaces and dashes
/// dropped. None when it cannot be a code (wrong length or characters).
pub fn normalize_code(typed: &str) -> Option<String> {
    let c: String = typed.chars().filter(|c| !c.is_whitespace() && *c != '-').collect::<String>().to_ascii_uppercase();
    (c.len() == CODE_LEN && c.bytes().all(|b| CODE_ALPHABET.contains(&b))).then_some(c)
}

/// Pairing codes: no 0/O, 1/I/L look-alikes. 31^8, about 40 bits; codes
/// last minutes and entering them is throttled.
pub const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
pub const CODE_LEN: usize = 8;

/// `ABCDEFGH` as shown: `ABCD-EFGH`.
pub fn show_code(code: &str) -> String {
    if code.len() == CODE_LEN { format!("{}-{}", &code[..4], &code[4..]) } else { code.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        assert_eq!(normalize_code(" abcd-efgh ").as_deref(), Some("ABCDEFGH"));
        assert_eq!(normalize_code("ab cd ef gh").as_deref(), Some("ABCDEFGH"));
        assert_eq!(normalize_code("ABCD-EFG"), None, "short");
        assert_eq!(normalize_code("ABCD-EFG0"), None, "0 is not in the alphabet");
        assert_eq!(normalize_code("ABCD-EFGI"), None, "nor I");
        assert_eq!(normalize_code("ÄBCD-EFGH"), None);
        assert_eq!(show_code("ABCDEFGH"), "ABCD-EFGH");
    }

    #[test]
    fn unknown_fields_are_ignored_and_new_ones_default() {
        let a: PollAnswer = serde_json::from_str(r#"{"state":"waiting","later":1}"#).unwrap();
        assert_eq!(a, PollAnswer { state: PairingState::Waiting, token: None, me: None });
        let m: Me = serde_json::from_str(
            r#"{"account":{"id":1,"name":"kim","display_name":"Kim"},"device":{"id":2,"name":"P"}}"#,
        )
        .unwrap();
        assert_eq!(m.server_version, "");
        assert_eq!(serde_json::to_string(&PairingState::Expired).unwrap(), r#""expired""#);
    }
}
