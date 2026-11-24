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
    /// The account's ReplayGain setting on the web (`off`, `track`,
    /// `album`, `auto`): the phone's own setting starts from it
    /// (decision 58).
    #[serde(default)]
    pub replay_gain: String,
}

/// `GET /api/v1/lyrics/{track}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lyrics {
    /// `owner`, `embedded`, `sidecar`, `lrclib`; none without lyrics.
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub synced: bool,
    #[serde(default)]
    pub lines: Vec<LyricLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricLine {
    /// Start in milliseconds (synced lyrics only).
    #[serde(default)]
    pub ms: Option<u32>,
    pub text: String,
}

/// `GET /api/v1/sync?cursor=`: one page of catalog changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncPage {
    /// Send it back for the next page or the next sync. Opaque.
    pub cursor: String,
    /// Another page is waiting: ask again at once.
    pub more: bool,
    /// The libraries the account may read now. Anything of a library not
    /// listed (albums, tracks, downloads) goes from the phone.
    pub libraries: Vec<Library>,
    pub changes: Vec<Change>,
    /// Every playlist the account sees, on every page.
    #[serde(default)]
    pub playlists: Vec<PlaylistSummary>,
    /// Changes when a like is added or removed: then `GET /api/v1/likes`.
    #[serde(default)]
    pub likes_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Library {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Album,
    Track,
}

/// An album or track that changed: its whole current payload, or gone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub kind: Kind,
    pub id: i64,
    pub library: i64,
    #[serde(default)]
    pub gone: bool,
    /// `Album` or `Track` as JSON (kept as a value so a field added later
    /// reaches the phone's store unchanged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

/// An album as the phone stores it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Album {
    pub id: i64,
    pub library: i64,
    pub title: Option<String>,
    /// The credit as shown ("Various Artists" included).
    pub artist: Option<String>,
    #[serde(default)]
    pub artists: Vec<ArtistRef>,
    #[serde(default)]
    pub compilation: bool,
    pub year: Option<i32>,
    #[serde(default)]
    pub disc_total: i32,
    #[serde(default)]
    pub discs: Vec<Disc>,
    /// Cover hash: `GET /api/v1/art/{cover}/{256|512|1024}`.
    pub cover: Option<String>,
    /// `#rrggbb` (decision 17).
    pub accent: Option<String>,
    pub added_ms: i64,
    #[serde(default)]
    pub sort_title: String,
    #[serde(default)]
    pub sort_artist: String,
    #[serde(default)]
    pub track_count: i64,
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default)]
    pub formats: Vec<String>,
    #[serde(default)]
    pub genres: Vec<String>,
    pub mb_release: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtistRef {
    pub id: i64,
    pub name: String,
    pub sort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disc {
    pub number: i32,
    pub subtitle: Option<String>,
}

/// A track as the phone stores it: effective tags (the owner's edits
/// applied), stream facts, effective ReplayGain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: i64,
    pub library: i64,
    pub album_id: Option<i64>,
    pub album_disc: Option<i32>,
    pub album_position: Option<i32>,
    pub title: Option<String>,
    pub artist: Option<String>,
    #[serde(default)]
    pub artists: Vec<ArtistRef>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track_number: Option<i32>,
    pub track_total: Option<i32>,
    pub disc_number: Option<i32>,
    pub disc_total: Option<i32>,
    pub disc_subtitle: Option<String>,
    pub date: Option<String>,
    pub year: Option<i32>,
    pub original_year: Option<i32>,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default)]
    pub compilation: bool,
    pub sort_title: Option<String>,
    pub sort_artist: Option<String>,
    pub sort_album: Option<String>,
    pub mb_recording: Option<String>,
    pub codec: Option<String>,
    pub container: Option<String>,
    pub sample_rate: Option<i32>,
    pub channels: Option<i32>,
    pub bits_per_sample: Option<i32>,
    pub bitrate_kbps: Option<i32>,
    pub duration_ms: Option<i64>,
    /// Exact playable samples per channel, when the file states them.
    pub samples: Option<i64>,
    /// The original file's size in bytes.
    pub size: i64,
    /// The audio's identity (decision 5): unchanged by retags, so a
    /// downloaded file with the same value still holds the same music.
    pub audio_id: String,
    /// The file is gone; the track stays (history, playlists).
    #[serde(default)]
    pub missing: bool,
    pub rg_track_gain: Option<f32>,
    pub rg_track_peak: Option<f32>,
    pub rg_album_gain: Option<f32>,
    pub rg_album_peak: Option<f32>,
}

/// A playlist in the sync's list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistSummary {
    pub id: i64,
    pub name: String,
    pub description: Option<String>,
    pub owner: Account,
    /// `manual` or `smart`.
    pub kind: String,
    /// `private`, `friends` or `everyone`.
    pub scope: String,
    pub collaborative: bool,
    pub mine: bool,
    /// May add, remove and reorder songs.
    pub editable: bool,
    /// Songs this account sees (manual playlists; smart ones fill when
    /// fetched).
    pub entries: i64,
    /// Changes when anything shown of it changes: then fetch it.
    pub version: String,
}

/// `GET /api/v1/playlists/{id}`: the songs in order. `entry` names a
/// place in a manual playlist (a song may appear twice); for a smart
/// playlist it is the track id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistEntries {
    pub id: i64,
    pub entries: Vec<PlaylistEntry>,
    /// Songs of libraries this account cannot read (decision 46).
    #[serde(default)]
    pub hidden: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistEntry {
    pub entry: i64,
    pub track: i64,
    /// Who added it (collaborative playlists).
    pub added_by: Option<String>,
}

/// `GET /api/v1/likes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Likes {
    pub tracks: Vec<i64>,
    pub albums: Vec<i64>,
}

/// `POST /api/v1/likes`: one of `track` and `album`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Like {
    #[serde(default)]
    pub track: Option<i64>,
    #[serde(default)]
    pub album: Option<i64>,
    pub liked: bool,
}

/// `POST /api/v1/playlists/{id}/rename`: the owner only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenamePlaylist {
    pub name: String,
    /// Empty or absent: none.
    #[serde(default)]
    pub description: Option<String>,
}

/// `GET /api/v1/recent`: the albums played last, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recent {
    pub albums: Vec<i64>,
}

/// `GET /api/v1/search?q=`: ids, best first; the phone shows them from
/// its store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResults {
    pub artists: Vec<i64>,
    pub albums: Vec<i64>,
    pub tracks: Vec<i64>,
}

/// One listen (decision 44), as the web player reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listen {
    /// The phone's UUID for it: sent twice, kept once.
    pub id: String,
    pub track: i64,
    /// Milliseconds since 1970.
    pub started_at: i64,
    pub played_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listens {
    /// Up to 500.
    pub listens: Vec<Listen>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListensAnswer {
    pub accepted: usize,
    pub duplicates: usize,
    /// Kept nowhere: do not send again.
    pub refused: Vec<Refused>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refused {
    pub id: String,
    pub reason: String,
}

/// `GET /api/v1/tracks/{id}/file/{quality}`: a complete file, ready to
/// download from `GET /api/v1/tracks/{id}/stream/{quality}` (ranges, so a
/// download resumes). Check the length and hash before keeping it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileInfo {
    /// `original`, `opus` or `mp3`.
    pub quality: String,
    pub content_type: String,
    pub bytes: u64,
    /// Lowercase hex.
    pub sha256: String,
    /// Ogg Opus only: exact samples at 48 kHz, and the end padding past
    /// them that Media3 leaves in (hand it to the player, decision 57).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opus_samples: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opus_padding: Option<u64>,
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
        assert_eq!((m.server_version.as_str(), m.replay_gain.as_str()), ("", ""));
        assert_eq!(serde_json::to_string(&PairingState::Expired).unwrap(), r#""expired""#);
    }
}
