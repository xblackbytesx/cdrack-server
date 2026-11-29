//! cdrack-ffi: the Android app's window into `cdrack-client` (decision 62).
//!
//! One `CdrackClient` per paired server; network calls are `suspend` in
//! Kotlin (run on tokio here), store reads are plain calls. Pairing comes
//! first, as free functions (no token yet). Records copy the client's
//! types so the wire format stays in `cdrack-core` alone.
//!
//! On Android, call `nl.cdrack.ffi.Tls.init(context)` once before any
//! network call (`kotlin/nl/cdrack/ffi/Tls.kt`): the platform verifier
//! then trusts Android's certificate store, user-added CAs included.

use std::sync::Arc;

use cdrack_client as client;
use cdrack_client::browse::AlbumSort;
use cdrack_client::downloads::{Step, Target};

uniffi::setup_scaffolding!();

/// Flat: Kotlin gets the text as the exception message (variants with a
/// `message` field clash with `Throwable.message`). The variant says what
/// the app does: re-pair, go offline, show the reason.
#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum CdrackError {
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    Offline(String),
    #[error("{0}")]
    Server(String),
    #[error("{0}")]
    Check(String),
    #[error("{0}")]
    Storage(String),
}

impl From<client::ClientError> for CdrackError {
    fn from(e: client::ClientError) -> Self {
        let text = e.to_string();
        match e {
            client::ClientError::Unauthorized => CdrackError::Unauthorized(text),
            client::ClientError::Offline(_) => CdrackError::Offline(text),
            client::ClientError::Server { .. } => CdrackError::Server(text),
            client::ClientError::Check(_) => CdrackError::Check(text),
            client::ClientError::Storage(_) => CdrackError::Storage(text),
        }
    }
}

type Result<T> = std::result::Result<T, CdrackError>;

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Me {
    pub account_id: i64,
    pub account_name: String,
    pub display_name: String,
    pub device_id: i64,
    pub device_name: String,
    pub server_version: String,
    /// The account's ReplayGain setting on the web (decision 58).
    pub replay_gain: String,
    /// The person turned the greeting on home off (phase 6 step 0).
    pub hide_greeting: bool,
}

impl From<cdrack_core::api::Me> for Me {
    fn from(m: cdrack_core::api::Me) -> Self {
        Me {
            account_id: m.account.id,
            account_name: m.account.name,
            display_name: m.account.display_name,
            device_id: m.device.id,
            device_name: m.device.name,
            server_version: m.server_version,
            replay_gain: m.replay_gain,
            hide_greeting: m.hide_greeting,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PairingStarted {
    pub code: String,
    pub poll: String,
    pub expires_in_s: u32,
    pub interval_s: u32,
    /// Relative to the server address, for a QR code.
    pub approve_path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum PairingState {
    Waiting,
    Approved,
    Refused,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PollAnswer {
    pub state: PairingState,
    /// Only with `Approved`, once: keep it encrypted (Android Keystore).
    pub token: Option<String>,
    pub me: Option<Me>,
}

/// Trust exactly these root certificates (DER), from the phone's trust
/// store (`AndroidCAStore`), for every client made afterwards; call once
/// at start, before any network call. Returns how many were kept.
#[uniffi::export]
pub fn set_trust_roots(certs: Vec<Vec<u8>>) -> u32 {
    client::tls::set_roots(certs) as u32
}

/// Ask `server` for a pairing code to show.
#[uniffi::export(async_runtime = "tokio")]
pub async fn start_pairing(server: String, device_name: String) -> Result<PairingStarted> {
    let s = client::pairing::start(&server, &device_name).await?;
    Ok(PairingStarted {
        code: s.code,
        poll: s.poll,
        expires_in_s: s.expires_in_s,
        interval_s: s.interval_s,
        approve_path: s.approve_path,
    })
}

/// One poll for the answer.
#[uniffi::export(async_runtime = "tokio")]
pub async fn poll_pairing(server: String, poll: String) -> Result<PollAnswer> {
    use cdrack_core::api::PairingState as S;
    let a = client::pairing::poll(&server, &poll).await?;
    Ok(PollAnswer {
        state: match a.state {
            S::Waiting => PairingState::Waiting,
            S::Approved => PairingState::Approved,
            S::Refused => PairingState::Refused,
            S::Expired => PairingState::Expired,
        },
        token: a.token,
        me: a.me.map(Me::from),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SyncReport {
    pub pages: u32,
    pub albums: u32,
    pub tracks: u32,
    pub removed: u32,
    pub libraries_dropped: u32,
    pub playlists_fetched: u32,
    pub likes_fetched: bool,
    pub files_deleted: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ListensSent {
    pub accepted: u32,
    pub duplicates: u32,
    pub refused: u32,
    pub left: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AlbumItem {
    pub id: i64,
    pub library: i64,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub year: Option<i32>,
    pub cover: Option<String>,
    pub accent: Option<String>,
    pub track_count: i64,
    pub duration_ms: i64,
}

impl From<client::browse::AlbumItem> for AlbumItem {
    fn from(a: client::browse::AlbumItem) -> Self {
        AlbumItem {
            id: a.id,
            library: a.library,
            title: a.title,
            artist: a.artist,
            year: a.year,
            cover: a.cover,
            accent: a.accent,
            track_count: a.track_count,
            duration_ms: a.duration_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TrackItem {
    pub id: i64,
    pub album_id: Option<i64>,
    pub disc: Option<i32>,
    pub position: Option<i32>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub duration_ms: Option<i64>,
    pub missing: bool,
    pub liked: bool,
    pub downloaded: bool,
}

impl From<client::browse::TrackItem> for TrackItem {
    fn from(t: client::browse::TrackItem) -> Self {
        TrackItem {
            id: t.id,
            album_id: t.album_id,
            disc: t.disc,
            position: t.position,
            title: t.title,
            artist: t.artist,
            duration_ms: t.duration_ms,
            missing: t.missing,
            liked: t.liked,
            downloaded: t.downloaded,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct Counts {
    pub albums: i64,
    pub tracks: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ArtistItem {
    pub id: i64,
    pub name: String,
    pub albums: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ArtistRef {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Disc {
    pub number: i32,
    pub subtitle: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AlbumDetail {
    pub id: i64,
    pub library: i64,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub artists: Vec<ArtistRef>,
    pub compilation: bool,
    pub year: Option<i32>,
    pub discs: Vec<Disc>,
    pub cover: Option<String>,
    pub accent: Option<String>,
    pub genres: Vec<String>,
    pub formats: Vec<String>,
    pub track_count: i64,
    pub duration_ms: i64,
}

/// What the player needs of a track (decisions 57 and 58).
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct TrackDetail {
    pub id: i64,
    pub album_id: Option<i64>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track_number: Option<i32>,
    pub disc_number: Option<i32>,
    pub year: Option<i32>,
    pub genres: Vec<String>,
    pub duration_ms: Option<i64>,
    pub samples: Option<i64>,
    pub sample_rate: Option<i32>,
    pub bits_per_sample: Option<i32>,
    pub codec: Option<String>,
    pub missing: bool,
    pub rg_track_gain: Option<f32>,
    pub rg_track_peak: Option<f32>,
    pub rg_album_gain: Option<f32>,
    pub rg_album_peak: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Playlist {
    pub id: i64,
    pub name: String,
    pub description: Option<String>,
    pub owner_name: String,
    pub owner_display_name: String,
    /// `manual` or `smart`.
    pub kind: String,
    pub scope: String,
    pub collaborative: bool,
    pub mine: bool,
    pub editable: bool,
    pub entries: i64,
}

impl From<cdrack_core::api::PlaylistSummary> for Playlist {
    fn from(p: cdrack_core::api::PlaylistSummary) -> Self {
        Playlist {
            id: p.id,
            name: p.name,
            description: p.description,
            owner_name: p.owner.name,
            owner_display_name: p.owner.display_name,
            kind: p.kind,
            scope: p.scope,
            collaborative: p.collaborative,
            mine: p.mine,
            editable: p.editable,
            entries: p.entries,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PlaylistRow {
    /// Names this place for a move or a removal.
    pub entry: i64,
    pub added_by: Option<String>,
    pub track: TrackItem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Sort {
    Added,
    Title,
    Artist,
    Year,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Keep {
    Album { id: i64 },
    Playlist { id: i64 },
    Liked,
}

impl From<Keep> for Target {
    fn from(k: Keep) -> Self {
        match k {
            Keep::Album { id } => Target::Album(id),
            Keep::Playlist { id } => Target::Playlist(id),
            Keep::Liked => Target::Liked,
        }
    }
}

impl From<Target> for Keep {
    fn from(t: Target) -> Self {
        match t {
            Target::Album(id) => Keep::Album { id },
            Target::Playlist(id) => Keep::Playlist { id },
            Target::Liked => Keep::Liked,
        }
    }
}

/// One kept album, playlist or liked songs, and how far it is.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TargetStatus {
    pub target: Keep,
    pub name: Option<String>,
    pub quality: String,
    pub wanted: u32,
    pub done: u32,
    pub failed: u32,
    pub done_bytes: u64,
    pub missing_bytes: u64,
}

/// A file that gave up after its attempts.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DownloadFailure {
    pub track: i64,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub quality: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Plan {
    pub wanted: u32,
    pub done: u32,
    pub failed: u32,
    pub done_bytes: u64,
    pub missing_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Storage {
    pub files: u32,
    pub bytes: u64,
    pub cap: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum DownloadStep {
    Idle,
    Done { track: i64, bytes: u64 },
    Failed { track: i64, reason: String },
    CapReached { track: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LocalFile {
    pub path: String,
    pub quality: String,
    pub content_type: String,
    /// Ogg Opus: hand the padding to the player (decision 57).
    pub opus_samples: Option<u64>,
    pub opus_padding: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LyricLine {
    pub ms: Option<u32>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Lyrics {
    pub source: Option<String>,
    pub synced: bool,
    pub lines: Vec<LyricLine>,
    /// The account may ask LRCLIB about this song now (decision 89).
    pub can_look_up: bool,
}

impl From<cdrack_core::api::Lyrics> for Lyrics {
    fn from(l: cdrack_core::api::Lyrics) -> Self {
        Lyrics {
            source: l.source,
            synced: l.synced,
            lines: l.lines.into_iter().map(|x| LyricLine { ms: x.ms, text: x.text }).collect(),
            can_look_up: l.can_look_up,
        }
    }
}

/// Home's recommendations (decision 97).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Recommendations {
    pub shelves: Vec<RecommendedShelf>,
    pub outside: Vec<OutsideArtist>,
}

/// "Because you play X": albums the store has.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RecommendedShelf {
    pub because: String,
    pub albums: Vec<AlbumItem>,
}

/// An artist outside the person's libraries; never playable.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct OutsideArtist {
    pub name: String,
    pub comment: Option<String>,
    pub because: Vec<String>,
    /// Its page at MusicBrainz.
    pub link: String,
}

/// A lookup's answer: the song's lyrics now and one sentence on it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LyricsLookup {
    pub lyrics: Lyrics,
    pub message: String,
}

/// What now playing links to (app decision A28).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TrackCredits {
    pub album_id: Option<i64>,
    pub artists: Vec<ArtistRef>,
}

// Wrapped (phase 5 step 4): `cdrack_core::api`'s Wrapped as records
// (decisions 74 to 80). The flat ones by this macro, field for field.
macro_rules! mirror {
    ($name:ident { $($field:ident : $ty:ty),* $(,)? }) => {
        #[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
        pub struct $name {
            $(pub $field: $ty),*
        }
        impl From<cdrack_core::api::$name> for $name {
            fn from(x: cdrack_core::api::$name) -> Self {
                Self { $($field: x.$field),* }
            }
        }
    };
}

mirror!(WrappedTotals { listens: i64, ms: i64, days: i64, artists: i64, songs: i64, albums: i64 });
mirror!(WrappedArtist { name: String, plays: i64, ms: i64, top_song: Option<String> });
mirror!(WrappedSong { title: String, artist: Option<String>, track_id: Option<i64>, plays: i64, ms: i64 });
mirror!(WrappedAlbum {
    title: String,
    artist: Option<String>,
    album_id: Option<i64>,
    cover: Option<String>,
    plays: i64,
    ms: i64,
});
mirror!(WrappedGenre { name: String, ms: i64 });
mirror!(WrappedDay { date: String, plays: i64, ms: i64 });
mirror!(WrappedStreak { days: i64, from: String, to: String });
mirror!(WrappedRepeat { title: String, artist: Option<String>, track_id: Option<i64>, date: String, plays: i64 });
mirror!(WrappedSource { source: String, plays: i64, ms: i64 });
mirror!(WrappedCompare { ms: i64, listens: i64, new_artists: i64 });
mirror!(WrappedShared { name: String, ms: i64 });
mirror!(WrappedTwin { name: String, overlap: i64, artists: Vec<String> });
mirror!(WrappedYears { years: Vec<i32>, announce: Option<i32> });

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct WrappedNew {
    pub count: i64,
    pub top: Vec<WrappedArtist>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct WrappedFrontToBack {
    pub times: i64,
    pub albums: i64,
    pub top: Option<WrappedAlbum>,
    pub top_times: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct WrappedTogether {
    pub friends: Vec<String>,
    pub ms: i64,
    pub shared_artist: Option<WrappedShared>,
    pub twin: Option<WrappedTwin>,
}

/// A person's year (the contract's fields; see `docs/api-v1.md`).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Wrapped {
    pub year: i32,
    pub owner: String,
    pub complete: bool,
    pub through: String,
    pub totals: WrappedTotals,
    pub top_artists: Vec<WrappedArtist>,
    pub top_songs: Vec<WrappedSong>,
    pub top_albums: Vec<WrappedAlbum>,
    pub genres: Vec<WrappedGenre>,
    pub new_artists: WrappedNew,
    pub hours: Vec<i64>,
    pub pattern: String,
    pub biggest_day: Option<WrappedDay>,
    pub streak: Option<WrappedStreak>,
    pub on_repeat: Option<WrappedRepeat>,
    pub front_to_back: WrappedFrontToBack,
    pub sources: Vec<WrappedSource>,
    pub last_year: Option<WrappedCompare>,
    pub accents: Vec<String>,
    pub together: Option<WrappedTogether>,
}

fn all<A, B: From<A>>(v: Vec<A>) -> Vec<B> {
    v.into_iter().map(Into::into).collect()
}

impl From<cdrack_core::api::Wrapped> for Wrapped {
    fn from(w: cdrack_core::api::Wrapped) -> Self {
        Wrapped {
            year: w.year,
            owner: w.owner,
            complete: w.complete,
            through: w.through,
            totals: w.totals.into(),
            top_artists: all(w.top_artists),
            top_songs: all(w.top_songs),
            top_albums: all(w.top_albums),
            genres: all(w.genres),
            new_artists: WrappedNew { count: w.new_artists.count, top: all(w.new_artists.top) },
            hours: w.hours,
            pattern: w.pattern,
            biggest_day: w.biggest_day.map(Into::into),
            streak: w.streak.map(Into::into),
            on_repeat: w.on_repeat.map(Into::into),
            front_to_back: WrappedFrontToBack {
                times: w.front_to_back.times,
                albums: w.front_to_back.albums,
                top: w.front_to_back.top.map(Into::into),
                top_times: w.front_to_back.top_times,
            },
            sources: all(w.sources),
            last_year: w.last_year.map(Into::into),
            accents: w.accents,
            together: w.together.map(|t| WrappedTogether {
                friends: t.friends,
                ms: t.ms,
                shared_artist: t.shared_artist.map(Into::into),
                twin: t.twin.map(Into::into),
            }),
        }
    }
}

/// A year's Wrapped, or the note to show instead (`kind`: `not_enough`
/// or `not_yet`).
// A UniFFI variant carries its record by value (no Box across the
// boundary); one answer per request, so the size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum WrappedAnswer {
    Ready { wrapped: Wrapped },
    Note { kind: String, message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FileInfo {
    pub quality: String,
    pub content_type: String,
    pub bytes: u64,
    pub sha256: String,
    pub opus_samples: Option<u64>,
    pub opus_padding: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct Hits {
    pub artists: Vec<i64>,
    pub albums: Vec<i64>,
    pub tracks: Vec<i64>,
}

impl From<client::browse::Hits> for Hits {
    fn from(h: client::browse::Hits) -> Self {
        Hits { artists: h.artists, albums: h.albums, tracks: h.tracks }
    }
}

#[derive(uniffi::Object)]
pub struct CdrackClient {
    inner: client::Client,
}

#[uniffi::export(async_runtime = "tokio")]
impl CdrackClient {
    /// Open the store for a paired server. `database`: the SQLite file;
    /// `files`: where downloads go (app-private).
    #[uniffi::constructor]
    pub fn open(server: String, token: String, database: String, files: String) -> Result<Arc<Self>> {
        let inner =
            client::Client::open(client::Config { server, token, database: database.into(), files: files.into() })?;
        Ok(Arc::new(CdrackClient { inner }))
    }

    pub async fn me(&self) -> Result<Me> {
        Ok(self.inner.me().await?.into())
    }

    pub async fn unpair(&self) -> Result<()> {
        Ok(self.inner.unpair().await?)
    }

    pub async fn sync(&self) -> Result<SyncReport> {
        let r = self.inner.sync().await?;
        Ok(SyncReport {
            pages: r.pages,
            albums: r.albums,
            tracks: r.tracks,
            removed: r.removed,
            libraries_dropped: r.libraries_dropped,
            playlists_fetched: r.playlists_fetched,
            likes_fetched: r.likes_fetched,
            files_deleted: r.files_deleted,
        })
    }

    pub async fn fetch_playlist(&self, id: i64) -> Result<()> {
        Ok(self.inner.fetch_playlist(id).await?)
    }

    /// Queue a listen if it counts (decision 44); true when queued.
    pub fn record_listen(&self, track: i64, started_at_ms: i64, played_ms: i64) -> Result<bool> {
        Ok(self.inner.record_listen(track, started_at_ms, played_ms)?)
    }

    pub fn queued_listens(&self) -> Result<u32> {
        Ok(self.inner.queued_listens()?)
    }

    pub async fn send_listens(&self) -> Result<ListensSent> {
        let s = self.inner.send_listens().await?;
        Ok(ListensSent { accepted: s.accepted, duplicates: s.duplicates, refused: s.refused, left: s.left })
    }

    pub async fn now_playing(&self, track: i64) -> Result<()> {
        Ok(self.inner.now_playing(track).await?)
    }

    pub async fn set_liked(&self, track: Option<i64>, album: Option<i64>, liked: bool) -> Result<()> {
        Ok(self.inner.set_liked(track, album, liked).await?)
    }

    /// Albums and songs in the store (progress while a sync fills it).
    pub fn counts(&self) -> Result<Counts> {
        let c = self.inner.counts()?;
        Ok(Counts { albums: c.albums, tracks: c.tracks })
    }

    pub fn albums(&self, sort: Sort, offset: u32, limit: u32) -> Result<Vec<AlbumItem>> {
        let sort = match sort {
            Sort::Added => AlbumSort::Added,
            Sort::Title => AlbumSort::Title,
            Sort::Artist => AlbumSort::Artist,
            Sort::Year => AlbumSort::Year,
        };
        Ok(self.inner.albums(sort, offset, limit)?.into_iter().map(Into::into).collect())
    }

    pub fn album(&self, id: i64) -> Result<Option<AlbumDetail>> {
        Ok(self.inner.album(id)?.map(|a| AlbumDetail {
            id: a.id,
            library: a.library,
            title: a.title,
            artist: a.artist,
            artists: a.artists.into_iter().map(|r| ArtistRef { id: r.id, name: r.name }).collect(),
            compilation: a.compilation,
            year: a.year,
            discs: a.discs.into_iter().map(|d| Disc { number: d.number, subtitle: d.subtitle }).collect(),
            cover: a.cover,
            accent: a.accent,
            genres: a.genres,
            formats: a.formats,
            track_count: a.track_count,
            duration_ms: a.duration_ms,
        }))
    }

    pub fn album_tracks(&self, id: i64) -> Result<Vec<TrackItem>> {
        Ok(self.inner.album_tracks(id)?.into_iter().map(Into::into).collect())
    }

    pub fn track(&self, id: i64) -> Result<Option<TrackDetail>> {
        Ok(self.inner.track(id)?.map(|t| TrackDetail {
            id: t.id,
            album_id: t.album_id,
            title: t.title,
            artist: t.artist,
            album: t.album,
            album_artist: t.album_artist,
            track_number: t.track_number,
            disc_number: t.disc_number,
            year: t.year,
            genres: t.genres,
            duration_ms: t.duration_ms,
            samples: t.samples,
            sample_rate: t.sample_rate,
            bits_per_sample: t.bits_per_sample,
            codec: t.codec,
            missing: t.missing,
            rg_track_gain: t.rg_track_gain,
            rg_track_peak: t.rg_track_peak,
            rg_album_gain: t.rg_album_gain,
            rg_album_peak: t.rg_album_peak,
        }))
    }

    pub fn tracks(&self, ids: Vec<i64>) -> Result<Vec<TrackItem>> {
        Ok(self.inner.tracks(&ids)?.into_iter().map(Into::into).collect())
    }

    pub fn artists(&self, offset: u32, limit: u32) -> Result<Vec<ArtistItem>> {
        Ok(self
            .inner
            .artists(offset, limit)?
            .into_iter()
            .map(|a| ArtistItem { id: a.id, name: a.name, albums: a.albums })
            .collect())
    }

    pub fn artist_albums(&self, id: i64) -> Result<Vec<AlbumItem>> {
        Ok(self.inner.artist_albums(id)?.into_iter().map(Into::into).collect())
    }

    pub fn playlists(&self) -> Result<Vec<Playlist>> {
        Ok(self.inner.playlists()?.into_iter().map(Into::into).collect())
    }

    pub fn playlist(&self, id: i64) -> Result<Option<Playlist>> {
        Ok(self.inner.playlist(id)?.map(Into::into))
    }

    /// A playlist's places, with the entries to edit them by.
    pub fn playlist_rows(&self, id: i64) -> Result<Vec<PlaylistRow>> {
        Ok(self
            .inner
            .playlist_rows(id)?
            .into_iter()
            .map(|r| PlaylistRow { entry: r.entry, added_by: r.added_by, track: r.track.into() })
            .collect())
    }

    pub fn albums_by_id(&self, ids: Vec<i64>) -> Result<Vec<AlbumItem>> {
        Ok(self.inner.albums_by_id(&ids)?.into_iter().map(Into::into).collect())
    }

    pub fn artists_by_id(&self, ids: Vec<i64>) -> Result<Vec<ArtistItem>> {
        Ok(self
            .inner
            .artists_by_id(&ids)?
            .into_iter()
            .map(|a| ArtistItem { id: a.id, name: a.name, albums: a.albums })
            .collect())
    }

    pub fn artist_appearances(&self, id: i64) -> Result<Vec<TrackItem>> {
        Ok(self.inner.artist_appearances(id)?.into_iter().map(Into::into).collect())
    }

    pub async fn create_playlist(&self, name: String) -> Result<i64> {
        Ok(self.inner.create_playlist(&name).await?)
    }

    pub async fn rename_playlist(&self, id: i64, name: String, description: Option<String>) -> Result<()> {
        Ok(self.inner.rename_playlist(id, &name, description.as_deref()).await?)
    }

    pub async fn delete_playlist(&self, id: i64) -> Result<()> {
        Ok(self.inner.delete_playlist(id).await?)
    }

    pub async fn add_to_playlist(&self, id: i64, tracks: Vec<i64>) -> Result<u32> {
        Ok(self.inner.add_to_playlist(id, &tracks).await?)
    }

    pub async fn remove_entry(&self, id: i64, entry: i64) -> Result<()> {
        Ok(self.inner.remove_entry(id, entry).await?)
    }

    pub async fn move_entry(&self, id: i64, entry: i64, to: i64) -> Result<()> {
        Ok(self.inner.move_entry(id, entry, to).await?)
    }

    pub fn recent_albums(&self) -> Result<Vec<AlbumItem>> {
        Ok(self.inner.recent_albums()?.into_iter().map(Into::into).collect())
    }

    pub async fn refresh_recent(&self) -> Result<()> {
        Ok(self.inner.refresh_recent().await?)
    }

    /// Home's recommendations as last fetched (decision 97).
    pub fn recommendations(&self) -> Result<Recommendations> {
        let (shelves, outside) = self.inner.recommendations()?;
        Ok(Recommendations {
            shelves: shelves
                .into_iter()
                .map(|(because, albums)| RecommendedShelf {
                    because,
                    albums: albums.into_iter().map(Into::into).collect(),
                })
                .collect(),
            outside: outside
                .into_iter()
                .map(|o| OutsideArtist { name: o.name, comment: o.comment, because: o.because, link: o.link })
                .collect(),
        })
    }

    pub async fn refresh_recommendations(&self) -> Result<()> {
        Ok(self.inner.refresh_recommendations().await?)
    }

    pub fn playlist_tracks(&self, id: i64) -> Result<Vec<TrackItem>> {
        Ok(self.inner.playlist_tracks(id)?.into_iter().map(Into::into).collect())
    }

    pub fn liked_tracks(&self) -> Result<Vec<TrackItem>> {
        Ok(self.inner.liked_tracks()?.into_iter().map(Into::into).collect())
    }

    pub fn liked_albums(&self) -> Result<Vec<AlbumItem>> {
        Ok(self.inner.liked_albums()?.into_iter().map(Into::into).collect())
    }

    pub fn search_local(&self, query: String, limit: u32) -> Result<Hits> {
        Ok(self.inner.search_local(&query, limit)?.into())
    }

    pub async fn lyrics(&self, track: i64) -> Result<Lyrics> {
        Ok(self.inner.lyrics(track).await?.into())
    }

    /// Ask LRCLIB about a song now (decision 89).
    pub async fn lookup_lyrics(&self, track: i64) -> Result<LyricsLookup> {
        let l = self.inner.lookup_lyrics(track).await?;
        Ok(LyricsLookup { lyrics: l.lyrics.into(), message: l.message })
    }

    /// The facts of a complete file; waits for a transcode (decision 63).
    pub async fn file_info(&self, track: i64, quality: String) -> Result<FileInfo> {
        let f = self.inner.file_info(track, &quality).await?;
        Ok(FileInfo {
            quality: f.quality,
            content_type: f.content_type,
            bytes: f.bytes,
            sha256: f.sha256,
            opus_samples: f.opus_samples,
            opus_padding: f.opus_padding,
        })
    }

    /// The playing song's album and artists, from the store.
    pub fn credits(&self, track: i64) -> Result<Option<TrackCredits>> {
        Ok(self.inner.credits(track)?.map(|c| TrackCredits {
            album_id: c.album_id,
            artists: c.artists.into_iter().map(|(id, name)| ArtistRef { id, name }).collect(),
        }))
    }

    /// The years with a Wrapped open, and the one home announces now.
    pub async fn wrapped_years(&self) -> Result<WrappedYears> {
        Ok(self.inner.wrapped_years().await?.into())
    }

    pub async fn wrapped(&self, year: i32) -> Result<WrappedAnswer> {
        Ok(match self.inner.wrapped(year).await? {
            client::wrapped::WrappedAnswer::Ready(w) => WrappedAnswer::Ready { wrapped: (*w).into() },
            client::wrapped::WrappedAnswer::Note { kind, message } => WrappedAnswer::Note { kind, message },
        })
    }

    /// The summary image written to `path` (for the share sheet).
    pub async fn wrapped_image(&self, year: i32, path: String) -> Result<()> {
        Ok(self.inner.wrapped_image(year, std::path::Path::new(&path)).await?)
    }

    /// "Save as playlist": the playlist's id, the store synced after.
    pub async fn save_wrapped_playlist(&self, year: i32) -> Result<i64> {
        Ok(self.inner.save_wrapped_playlist(year).await?)
    }

    pub async fn search_online(&self, query: String) -> Result<Hits> {
        Ok(self.inner.search_online(&query).await?.into())
    }

    /// Keep an album, a playlist or the liked songs on the phone at
    /// `quality` (`original`, `opus`, `mp3`).
    pub fn keep(&self, target: Keep, quality: String) -> Result<()> {
        Ok(self.inner.keep(target.into(), &quality)?)
    }

    /// Stop keeping it; returns the files deleted.
    pub fn forget(&self, target: Keep) -> Result<u32> {
        Ok(self.inner.forget(target.into())?)
    }

    pub fn kept(&self, target: Keep) -> Result<Option<String>> {
        Ok(self.inner.kept(target.into())?)
    }

    pub fn plan(&self) -> Result<Plan> {
        let p = self.inner.plan()?;
        Ok(Plan {
            wanted: p.wanted,
            done: p.done,
            failed: p.failed,
            done_bytes: p.done_bytes,
            missing_bytes: p.missing_bytes,
        })
    }

    pub fn storage(&self) -> Result<Storage> {
        let s = self.inner.storage()?;
        Ok(Storage { files: s.files, bytes: s.bytes, cap: s.cap })
    }

    pub fn set_cap(&self, bytes: u64) -> Result<()> {
        Ok(self.inner.set_cap(bytes)?)
    }

    /// Each kept target with its own progress.
    pub fn targets(&self) -> Result<Vec<TargetStatus>> {
        Ok(self
            .inner
            .targets()?
            .into_iter()
            .map(|t| TargetStatus {
                target: t.target.into(),
                name: t.name,
                quality: t.quality,
                wanted: t.wanted,
                done: t.done,
                failed: t.failed,
                done_bytes: t.done_bytes,
                missing_bytes: t.missing_bytes,
            })
            .collect())
    }

    pub fn failures(&self) -> Result<Vec<DownloadFailure>> {
        Ok(self
            .inner
            .failures()?
            .into_iter()
            .map(|f| DownloadFailure {
                track: f.track,
                title: f.title,
                artist: f.artist,
                quality: f.quality,
                error: f.error,
            })
            .collect())
    }

    /// Keep nothing; returns the files deleted.
    pub fn forget_all(&self) -> Result<u32> {
        Ok(self.inner.forget_all()?)
    }

    /// Offline mode: lists show only what is on the phone.
    pub fn set_downloaded_only(&self, on: bool) {
        self.inner.set_downloaded_only(on)
    }

    pub fn retry_failed(&self) -> Result<()> {
        Ok(self.inner.retry_failed()?)
    }

    /// One file; call until `Idle` (WorkManager, decision 62).
    pub async fn download_next(&self) -> Result<DownloadStep> {
        Ok(match self.inner.download_next().await? {
            Step::Idle => DownloadStep::Idle,
            Step::Done { track, bytes } => DownloadStep::Done { track, bytes },
            Step::Failed { track, reason } => DownloadStep::Failed { track, reason },
            Step::CapReached { track } => DownloadStep::CapReached { track },
        })
    }

    pub fn local_file(&self, track: i64) -> Result<Option<LocalFile>> {
        Ok(self.inner.local_file(track)?.map(|f| LocalFile {
            path: f.path,
            quality: f.quality,
            content_type: f.content_type,
            opus_samples: f.opus_samples,
            opus_padding: f.opus_padding,
        }))
    }

    /// The stream URL for Media3 (with the token as a bearer header).
    pub fn stream_url(&self, track: i64, quality: String) -> String {
        self.inner.stream_url(track, &quality)
    }

    /// A cover thumbnail's URL (256, 512 or 1024).
    pub fn art_url(&self, cover: String, size: u32) -> String {
        self.inner.art_url(&cover, size)
    }
}

/// `nl.cdrack.ffi.Tls.init(context)`: hands the app's context to the
/// platform verifier once (`kotlin/nl/cdrack/ffi/Tls.kt`).
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_nl_cdrack_ffi_Tls_init<'caller>(
    mut unowned_env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    context: jni::objects::JObject<'caller>,
) {
    unowned_env
        .with_env(|env| -> jni::errors::Result<()> { rustls_platform_verifier::android::init_with_env(env, context) })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}
