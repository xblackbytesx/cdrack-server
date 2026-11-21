//! Reading one audio file: container, identity, raw tag bags and stream
//! facts. Read-only: files are opened for reading and nothing else
//! (decision 4).
//!
//! lofty is used one way only (decision 23): the format types with
//! `implicit_conversions(false)`, never the generic `Tag` API, so the bags
//! hold what the file says.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt as _;
use std::path::Path;

use cdrack_core::genres;
use cdrack_core::identity::{self, Container, Identity, Source};
use cdrack_core::stream::{self, StreamInfo};
use cdrack_core::tags::{Entry, Picture, TagBag, TagFormat};
use lofty::config::{ParseOptions, ParsingMode};
use lofty::file::AudioFile as _;
use lofty::flac::FlacFile;
use lofty::id3::v2::{Frame, Id3v2Tag, Id3v2Version};
use lofty::mp4::{AtomData, AtomIdent, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::ogg::{OggPictureStorage as _, OpusFile, VorbisFile};
use lofty::tag::{Accessor as _, ItemValue};

/// Extensions the scanner looks at; the container itself is sniffed from
/// the bytes.
pub const AUDIO_EXTENSIONS: &[&str] = &["flac", "mp3", "m4a", "mp4", "aac", "ogg", "oga", "opus"];

pub fn is_audio(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| AUDIO_EXTENSIONS.iter().any(|e| e.eq_ignore_ascii_case(ext)))
}

/// A file as random-access bytes for core.
pub struct FileSource {
    file: File,
    size: u64,
}

impl FileSource {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        Ok(Self { file, size })
    }
}

impl Source for FileSource {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_exact_at(&mut self, pos: u64, buf: &mut [u8]) -> io::Result<()> {
        self.file.read_exact_at(buf, pos)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stream {
    pub codec: String,
    pub sample_rate: Option<u32>,
    pub channels: Option<u8>,
    pub bits_per_sample: Option<u8>,
    pub bitrate_kbps: Option<u32>,
    pub duration_ms: Option<u64>,
    pub total_samples: Option<u64>,
    pub encoder_delay: Option<u32>,
    pub encoder_padding: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct Probe {
    pub container: Container,
    pub identity: Identity,
    /// In priority order: ID3v2, then the format's own tag, APE, ID3v1.
    pub bags: Vec<TagBag>,
    pub stream: Stream,
}

/// Why a file could not be read. The message names the kind of failure,
/// never file contents.
#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("io: {0}")]
    Io(#[from] io::Error),
    #[error("tags: {0}")]
    Tags(#[from] lofty::error::FileParseError),
    #[error("not a supported audio file")]
    Unsupported,
}

impl ProbeError {
    /// A short, content-free label for reports and counters.
    pub fn kind(&self) -> &'static str {
        match self {
            ProbeError::Io(_) => "io error",
            ProbeError::Tags(_) => "unreadable tags or stream",
            ProbeError::Unsupported => "unsupported container",
        }
    }
}

fn options() -> ParseOptions {
    // Strict about nothing being rewritten; relaxed about damage, so a
    // slightly broken tag still yields what can be read.
    ParseOptions::new().implicit_conversions(false).parsing_mode(ParsingMode::BestAttempt).read_cover_art(true)
}

/// Read a file: identity, tags and stream facts.
pub fn probe(path: &Path) -> Result<Probe, ProbeError> {
    probe_from(FileSource::open(path)?, || File::open(path))
}

/// The same from bytes in memory: a write is checked before it reaches the
/// library (decision 35).
pub fn probe_bytes(bytes: &[u8]) -> Result<Probe, ProbeError> {
    probe_from(bytes, || Ok(io::Cursor::new(bytes)))
}

fn probe_from<S: Source, R: io::Read + io::Seek>(
    mut src: S,
    open: impl Fn() -> io::Result<R>,
) -> Result<Probe, ProbeError> {
    let (container, identity) = identity::identify(&mut src)?;
    let mut file = open()?;
    let (bags, stream) = match container {
        Container::Flac => {
            let f = FlacFile::read_from(&mut file, options())?;
            let mut bags = Vec::new();
            if let Some(t) = f.id3v2() {
                bags.push(id3v2_bag(t));
            }
            let mut v = TagBag::new(TagFormat::Vorbis);
            if let Some(vc) = f.vorbis_comments() {
                v.entries = vc.items().map(|(k, val)| entry(k, val)).collect();
            }
            v.pictures = f.pictures().iter().map(|(p, _)| picture(p)).collect();
            bags.push(v);
            let p = f.properties();
            let exact = stream::flac(&mut src)?.unwrap_or_default();
            let s = Stream {
                codec: "flac".into(),
                sample_rate: Some(p.sample_rate()),
                channels: Some(p.channels()),
                bits_per_sample: Some(p.bit_depth()),
                bitrate_kbps: Some(p.audio_bitrate()),
                ..from_exact(exact, p.duration())
            };
            (bags, s)
        }
        Container::Mpeg => {
            let f = MpegFile::read_from(&mut file, options())?;
            let mut bags = Vec::new();
            if let Some(t) = f.id3v2() {
                bags.push(id3v2_bag(t));
            }
            if let Some(t) = f.ape() {
                let mut b = TagBag::new(TagFormat::Ape);
                for item in t {
                    let value = match item.value() {
                        ItemValue::Text(s) | ItemValue::Locator(s) => s.clone(),
                        ItemValue::Binary(_) => String::new(),
                    };
                    b.entries.push(entry(item.key(), &value));
                }
                bags.push(b);
            }
            if let Some(t) = f.id3v1() {
                let mut b = TagBag::new(TagFormat::Id3v1);
                let mut add = |k: &str, v: Option<String>| {
                    if let Some(v) = v {
                        b.entries.push(entry(k, &v));
                    }
                };
                add("TITLE", t.title.clone());
                add("ARTIST", t.artist.clone());
                add("ALBUM", t.album.clone());
                add("YEAR", t.year.map(|y| y.to_string()));
                add("COMMENT", t.comment.clone());
                add("TRACKNUMBER", t.track_number.map(|n| n.to_string()));
                // A byte into the ID3v1 list; 255 and unknown numbers mean none.
                add("GENRE", t.genre.and_then(|g| genres::id3v1(g.into())).map(str::to_string));
                bags.push(b);
            }
            let p = f.properties();
            let exact = stream::mpeg(&mut src)?.unwrap_or_default();
            let s = Stream {
                codec: "mp3".into(),
                sample_rate: Some(p.sample_rate()),
                channels: Some(p.channels()),
                bitrate_kbps: Some(p.audio_bitrate()),
                ..from_exact(exact, p.duration())
            };
            (bags, s)
        }
        Container::Ogg => {
            if let Ok(f) = OpusFile::read_from(&mut file, options()) {
                let p = f.properties();
                let s = Stream {
                    codec: "opus".into(),
                    sample_rate: Some(48_000),
                    channels: Some(p.channels()),
                    bitrate_kbps: Some(p.audio_bitrate()),
                    duration_ms: Some(p.duration().as_millis() as u64),
                    ..Stream::default()
                };
                (vec![vorbis_bag(f.vorbis_comments())], s)
            } else {
                let mut file = open()?;
                let f = VorbisFile::read_from(&mut file, options())?;
                let p = f.properties();
                let s = Stream {
                    codec: "vorbis".into(),
                    sample_rate: Some(p.sample_rate()),
                    channels: Some(p.channels()),
                    bitrate_kbps: Some(p.audio_bitrate()),
                    duration_ms: Some(p.duration().as_millis() as u64),
                    ..Stream::default()
                };
                (vec![vorbis_bag(f.vorbis_comments())], s)
            }
        }
        Container::Mp4 => {
            let f = Mp4File::read_from(&mut file, options())?;
            let mut b = TagBag::new(TagFormat::Mp4);
            if let Some(ilst) = f.ilst() {
                // Track and disc numbers are binary pairs; lofty decodes them.
                for (key, n, total) in
                    [("trkn", ilst.track(), ilst.track_total()), ("disk", ilst.disk(), ilst.disk_total())]
                {
                    match (n, total) {
                        (Some(n), Some(t)) if t > 0 => b.entries.push(entry(key, &format!("{n}/{t}"))),
                        (Some(n), _) => b.entries.push(entry(key, &n.to_string())),
                        _ => {}
                    }
                }
                for atom in ilst {
                    let key = match atom.ident() {
                        AtomIdent::Fourcc(c) => c.iter().map(|&x| char::from(x)).collect::<String>(),
                        AtomIdent::Freeform { mean, name } => format!("----:{mean}:{name}"),
                    };
                    for d in atom.data() {
                        match d {
                            AtomData::UTF8(s) | AtomData::UTF16(s) => b.entries.push(entry(&key, s)),
                            AtomData::Picture(p) => b.pictures.push(picture(p)),
                            AtomData::SignedInteger(n) => b.entries.push(entry(&key, &n.to_string())),
                            AtomData::UnsignedInteger(n) => b.entries.push(entry(&key, &n.to_string())),
                            AtomData::Bool(v) => b.entries.push(entry(&key, if *v { "1" } else { "0" })),
                            AtomData::Unknown { .. } if key == "trkn" || key == "disk" => {}
                            AtomData::Unknown { .. } => b.entries.push(entry(&key, "")),
                        }
                    }
                }
            }
            let p = f.properties();
            let s = Stream {
                codec: p.codec().map(|c| format!("{c:?}").to_ascii_lowercase()).unwrap_or_else(|| "mp4".into()),
                sample_rate: p.sample_rate(),
                channels: p.channels(),
                bits_per_sample: p.bit_depth(),
                bitrate_kbps: p.audio_bitrate(),
                duration_ms: Some(p.duration().as_millis() as u64),
                ..Stream::default()
            };
            (vec![b], s)
        }
        Container::Unknown => return Err(ProbeError::Unsupported),
    };
    // Postgres stores the bags as jsonb, which refuses NUL characters.
    let bags = bags.into_iter().map(TagBag::without_nuls).collect();
    Ok(Probe { container, identity, bags, stream })
}

/// Duration from the exact count when the file states one, else lofty's
/// estimate.
fn from_exact(e: StreamInfo, estimate: std::time::Duration) -> Stream {
    Stream {
        duration_ms: e.duration_ms().or(Some(estimate.as_millis() as u64)),
        total_samples: e.total_samples,
        encoder_delay: e.encoder_delay,
        encoder_padding: e.encoder_padding,
        ..Stream::default()
    }
}

fn entry(key: &str, value: &str) -> Entry {
    Entry { key: key.to_string(), value: value.to_string() }
}

fn picture(p: &lofty::picture::Picture) -> Picture {
    Picture {
        kind: p.pic_type().as_u8(),
        mime: p.mime_type().map(|m| m.as_str().to_string()).unwrap_or_default(),
        len: p.data().len(),
    }
}

fn vorbis_bag(vc: &lofty::ogg::tag::VorbisComments) -> TagBag {
    let mut b = TagBag::new(TagFormat::Vorbis);
    b.entries = vc.items().map(|(k, v)| entry(k, v)).collect();
    b.pictures = vc.pictures().iter().map(|(p, _)| picture(p)).collect();
    b
}

fn lang(l: &[u8; 3]) -> String {
    String::from_utf8_lossy(l).into_owned()
}

/// ID3v2 frames by the key conventions in `cdrack_core::tags`.
fn id3v2_bag(tag: &Id3v2Tag) -> TagBag {
    let minor = match tag.original_version() {
        Id3v2Version::V2 => 2,
        Id3v2Version::V3 => 3,
        Id3v2Version::V4 => 4,
    };
    let mut b = TagBag::new(TagFormat::Id3v2(minor));
    for frame in tag {
        let id = frame.id_str().to_string();
        let e = match frame {
            Frame::Text(f) => entry(&id, &f.value),
            Frame::UserText(f) => entry(&format!("TXXX:{}", f.description), &f.content),
            Frame::Comment(f) => entry(&format!("COMM:{}:{}", lang(&f.language), f.description), &f.content),
            Frame::UnsynchronizedText(f) => entry(&format!("USLT:{}:{}", lang(&f.language), f.description), &f.content),
            Frame::Url(f) => entry(&id, f.url()),
            Frame::UserUrl(f) => entry(&format!("WXXX:{}", f.description), &f.content),
            Frame::UniqueFileIdentifier(f) => {
                entry(&format!("UFID:{}", f.owner), &String::from_utf8_lossy(&f.identifier))
            }
            Frame::Timestamp(f) => entry(&id, &f.timestamp.to_string()),
            Frame::KeyValue(f) => {
                let v: Vec<String> = f.key_value_pairs.iter().map(|(k, v)| format!("{k}: {v}")).collect();
                entry(&id, &v.join("\0"))
            }
            Frame::Picture(f) => {
                b.pictures.push(picture(&f.picture));
                continue;
            }
            _ => entry(&id, ""),
        };
        b.entries.push(e);
    }
    b
}

/// The bytes of the embedded picture to use as a cover: the front cover
/// (type 3) if there is one, else the first picture.
pub fn embedded_picture(path: &Path) -> Result<Option<Vec<u8>>, ProbeError> {
    let mut src = FileSource::open(path)?;
    let container = identity::sniff(&mut src)?;
    let mut file = File::open(path)?;
    let pics: Vec<lofty::picture::Picture> = match container {
        Container::Flac => {
            let f = FlacFile::read_from(&mut file, options())?;
            let mut v: Vec<_> = f.pictures().iter().map(|(p, _)| p.clone()).collect();
            if let Some(t) = f.id3v2() {
                v.extend(id3_pictures(t));
            }
            v
        }
        Container::Mpeg => {
            let f = MpegFile::read_from(&mut file, options())?;
            f.id3v2().map(id3_pictures).unwrap_or_default()
        }
        Container::Ogg => match OpusFile::read_from(&mut file, options()) {
            Ok(f) => f.vorbis_comments().pictures().iter().map(|(p, _)| p.clone()).collect(),
            Err(_) => {
                let mut file = File::open(path)?;
                let f = VorbisFile::read_from(&mut file, options())?;
                f.vorbis_comments().pictures().iter().map(|(p, _)| p.clone()).collect()
            }
        },
        Container::Mp4 => {
            let f = Mp4File::read_from(&mut file, options())?;
            f.ilst().and_then(|i| i.pictures().map(|p| p.cloned().collect())).unwrap_or_default()
        }
        Container::Unknown => return Err(ProbeError::Unsupported),
    };
    let front = pics.iter().position(|p| p.pic_type().as_u8() == 3).unwrap_or(0);
    Ok(pics.get(front).map(|p| p.data().to_vec()))
}

fn id3_pictures(t: &Id3v2Tag) -> Vec<lofty::picture::Picture> {
    t.into_iter()
        .filter_map(|f| match f {
            Frame::Picture(p) => Some(p.picture.clone().into_owned()),
            _ => None,
        })
        .collect()
}
