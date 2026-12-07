//! Writing tags into a library file (decisions 8, 23 and 35): the file is
//! read into memory, only its own tag is edited (Vorbis comments in a
//! FLAC, ID3v2 in an MP3), the new bytes are checked against the original,
//! and only then written to a hidden file in the same folder and renamed
//! over the original. Blocking: run it off the async threads.
//!
//! The checks, before anything reaches the disk:
//! - the audio is byte-identical (FLAC: every frame after the metadata;
//!   MP3: everything after the ID3v2 tag, so APE and ID3v1 tails too), and
//!   a FLAC's leading ID3v2 tag is put back verbatim;
//! - read back the way the catalog reads it, every field is what the write
//!   intended and every other field (and MusicBrainz ids, ReplayGain,
//!   lyrics) is as before;
//! - every tag entry outside the written fields' keys is unchanged and in
//!   order, every other tag block is unchanged, pictures other than the
//!   front cover are unchanged.

use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{self, Cursor, Write as _};
use std::path::{Path, PathBuf};

use cdrack_core::identity::Container;
use cdrack_core::model::Track;
use cdrack_core::overlay::{Field, Value, value_of};
use cdrack_core::tags::{TagBag, TagFormat};
use cdrack_core::tagwrite::{self, Plan, Target};
use lofty::TextEncoding;
use lofty::config::{ParseOptions, ParsingMode, WriteOptions};
use lofty::file::AudioFile as _;
use lofty::flac::FlacFile;
use lofty::id3::v2::{ExtendedTextFrame, Frame, FrameId, Id3v2Tag, TextInformationFrame};
use lofty::mpeg::MpegFile;
use lofty::ogg::OggPictureStorage as _;
use lofty::ogg::tag::VorbisComments;
use lofty::picture::{Picture, PictureInformation, PictureType};
use lofty::tag::TagExt as _;
use sha2::{Digest, Sha256};

use crate::probe;

/// Files are edited in memory; larger ones are refused (decision 35).
pub const MAX_FILE: u64 = 1 << 30;

#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error("only FLAC and MP3 files are written")]
    Unsupported,
    #[error("the file is larger than 1 GiB")]
    TooLarge,
    #[error("{0}")]
    Refused(String),
    #[error("the file changed on disk since the last scan; scan the library, then write again")]
    Changed,
    #[error("the check after editing failed, so nothing was written: {0}")]
    Verify(String),
    #[error("the file could not be read: {0}")]
    Read(String),
    #[error("the tag could not be written: {0}")]
    Lofty(String),
    #[error("disk: {0}")]
    Io(#[from] io::Error),
}

type Result<T> = std::result::Result<T, WriteError>;

fn options() -> ParseOptions {
    ParseOptions::new().implicit_conversions(false).parsing_mode(ParsingMode::BestAttempt).read_cover_art(true)
}

fn lofty_err(e: impl std::fmt::Display) -> WriteError {
    WriteError::Lofty(e.to_string())
}

/// The length of a leading ID3v2 tag (header, body, footer), or 0.
pub fn id3_len(b: &[u8]) -> usize {
    if b.len() < 10 || &b[..3] != b"ID3" {
        return 0;
    }
    let size = b[6..10].iter().fold(0usize, |acc, x| (acc << 7) | (*x as usize & 0x7f));
    let footer = if b[5] & 0x10 != 0 { 10 } else { 0 };
    (10 + size + footer).min(b.len())
}

/// Where a FLAC's audio frames start (after a leading ID3v2 tag, `fLaC`
/// and every metadata block).
pub fn flac_audio_offset(b: &[u8]) -> Option<usize> {
    let mut pos = id3_len(b);
    if b.get(pos..pos + 4)? != b"fLaC" {
        return None;
    }
    pos += 4;
    loop {
        let h = b.get(pos..pos + 4)?;
        let len = ((h[1] as usize) << 16) | ((h[2] as usize) << 8) | h[3] as usize;
        pos += 4 + len;
        if pos > b.len() {
            return None;
        }
        if h[0] & 0x80 != 0 {
            return Some(pos);
        }
    }
}

/// The region a write may change, from the start of the file: FLAC up to
/// the audio frames, MP3 its leading ID3v2 tag (0 when it has none).
pub fn head_len(container: Container, b: &[u8]) -> Option<usize> {
    match container {
        Container::Flac => flac_audio_offset(b),
        Container::Mpeg => Some(id3_len(b)),
        _ => None,
    }
}

pub fn sha256(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

/// The file's own tag, where writes go.
pub fn target(container: Container, bags: &[TagBag]) -> Result<Target> {
    match container {
        Container::Flac => Ok(Target::Vorbis),
        Container::Mpeg => Ok(Target::Id3v2(
            bags.iter()
                .find_map(|b| match b.format {
                    TagFormat::Id3v2(v) => Some(v),
                    _ => None,
                })
                .unwrap_or(4),
        )),
        _ => Err(WriteError::Unsupported),
    }
}

/// A checked edit of one file, not yet on disk.
pub struct Prepared {
    pub container: Container,
    pub new: Vec<u8>,
    pub tags_before: Vec<TagBag>,
    pub head_before: Vec<u8>,
    pub head_after_sha256: String,
    /// Bytes after the audio the write removed (a cleanup's MP3 tails).
    pub tail_before: Vec<u8>,
    /// How long the tail after the audio is in the new file.
    pub tail_after_len: usize,
}

/// Edit a file's bytes: the overlay's fields (`None`: cleared) and, for a
/// cover, the uploaded image. Checked as the module says; any doubt is an
/// error and nothing is returned to write.
pub fn prepare(original: &[u8], writes: &[(Field, Option<Value>)], cover: Option<&[u8]>) -> Result<Prepared> {
    let before = probe::probe_bytes(original).map_err(|e| WriteError::Read(e.to_string()))?;
    let target = target(before.container, &before.bags)?;
    let track = Track::from_tags(&before.bags);
    let (plan, refused) = tagwrite::plan(target, &track, writes);
    if !refused.is_empty() {
        let why: Vec<String> =
            refused.iter().map(|r| format!("{}: {}", cdrack_core::editor::label(r.field), r.reason)).collect();
        return Err(WriteError::Refused(why.join("; ")));
    }
    if plan.cover.is_some() && cover.is_none() {
        return Err(WriteError::Refused("the uploaded cover is gone".into()));
    }
    let new = match before.container {
        Container::Flac => edit_flac(original, &plan, cover)?,
        Container::Mpeg => edit_mpeg(original, &plan, target, cover)?,
        _ => return Err(WriteError::Unsupported),
    };
    let fields: Vec<Field> = writes.iter().map(|(f, _)| *f).collect();
    verify(&before, original, &new, target, writes, &fields, &plan, cover)?;
    let head_before = &original[..head_len(before.container, original).ok_or(WriteError::Unsupported)?];
    let head_after =
        &new[..head_len(before.container, &new).ok_or_else(|| WriteError::Verify("no tag region".into()))?];
    let tail = tail_len(before.container, &new);
    Ok(Prepared {
        container: before.container,
        head_after_sha256: sha256(head_after),
        head_before: head_before.to_vec(),
        tags_before: before.bags,
        new,
        tail_before: Vec::new(),
        tail_after_len: tail,
    })
}

/// Where an MP3's trailing tags start: an APE tag (found by its footer,
/// right before an ID3v1 tag or at the end) and an ID3v1 tag (the last 128
/// bytes, `TAG`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tails {
    pub ape: Option<usize>,
    pub id3v1: Option<usize>,
}

pub fn mp3_tails(b: &[u8]) -> Tails {
    let mut end = b.len();
    let id3v1 = (end >= 128 && &b[end - 128..end - 125] == b"TAG").then(|| end - 128);
    if let Some(s) = id3v1 {
        end = s;
    }
    let ape = (end >= 32 && &b[end - 32..end - 24] == b"APETAGEX")
        .then(|| {
            let size = u32::from_le_bytes(b[end - 20..end - 16].try_into().expect("4 bytes")) as usize;
            let flags = u32::from_le_bytes(b[end - 12..end - 8].try_into().expect("4 bytes"));
            let header = if flags & 0x8000_0000 != 0 { 32 } else { 0 };
            end.checked_sub(size + header).filter(|s| *s >= id3_len(b))
        })
        .flatten();
    Tails { ape, id3v1 }
}

/// How many bytes follow the audio (MP3 trailing tags; none for FLAC).
fn tail_len(container: Container, b: &[u8]) -> usize {
    match container {
        Container::Mpeg => {
            let t = mp3_tails(b);
            b.len() - t.ape.or(t.id3v1).unwrap_or(b.len())
        }
        _ => 0,
    }
}

/// Clean a file's leftover tags (decision 41 follow-up): copy `copies` into
/// the own tag (checked as any write), then remove the leftovers (a FLAC's
/// leading ID3v2 tag; an MP3's ID3v1 tag and, with `remove_ape`, its APE
/// tag). Checked again: the same audio, the leftovers gone, the own tag as
/// after the copies, and every field reading as before (or as copied).
pub fn prepare_cleanup(original: &[u8], copies: &[(Field, Value)], remove_ape: bool) -> Result<Prepared> {
    let before = probe::probe_bytes(original).map_err(|e| WriteError::Read(e.to_string()))?;
    let c = before.container;
    let writes: Vec<(Field, Option<Value>)> = copies.iter().map(|(f, v)| (*f, Some(v.clone()))).collect();
    let step = if writes.is_empty() { None } else { Some(prepare(original, &writes, None)?) };
    let edited: &[u8] = step.as_ref().map_or(original, |p| &p.new);
    let has = |f: fn(&TagFormat) -> bool| before.bags.iter().any(|b| f(&b.format));
    let cleaned: Vec<u8> = match c {
        Container::Flac => {
            if !has(|f| f.is_id3v2()) {
                return Err(WriteError::Refused("no leftover tag to remove".into()));
            }
            edited[id3_len(edited)..].to_vec()
        }
        Container::Mpeg => {
            let t = mp3_tails(edited);
            let (ape, v1) = (has(|f| *f == TagFormat::Ape), has(|f| *f == TagFormat::Id3v1));
            if (ape && t.ape.is_none()) || (v1 && t.id3v1.is_none()) {
                return Err(WriteError::Refused(
                    "a trailing tag sits where CDRack does not remove it (Lyrics3?); left as it is".into(),
                ));
            }
            let cut = match (remove_ape, t.ape, t.id3v1) {
                (true, Some(a), _) => a,
                (_, _, Some(v)) => v,
                _ => return Err(WriteError::Refused("no leftover tag to remove".into())),
            };
            edited[..cut].to_vec()
        }
        _ => return Err(WriteError::Unsupported),
    };

    // Check: same audio; the removed blocks gone; everything else as after
    // the copies; every field reading as intended.
    let fail = |m: &str| Err(WriteError::Verify(m.to_string()));
    let mid = probe::probe_bytes(edited).map_err(|e| WriteError::Verify(e.to_string()))?;
    let after = probe::probe_bytes(&cleaned).map_err(|e| WriteError::Verify(e.to_string()))?;
    if after.identity != before.identity {
        return fail("the audio identity changed");
    }
    let removed = |f: &TagFormat| match c {
        Container::Flac => f.is_id3v2(),
        _ => *f == TagFormat::Id3v1 || (remove_ape && *f == TagFormat::Ape),
    };
    let kept: Vec<&TagBag> = mid.bags.iter().filter(|b| !removed(&b.format)).collect();
    if after.bags.iter().collect::<Vec<_>>() != kept {
        return fail("a tag that stays changed, or a leftover is still there");
    }
    let want = tagwrite::expected(&Track::from_tags(&before.bags), &writes);
    let now = Track::from_tags(&after.bags);
    for f in Field::ALL {
        if f != Field::Cover && value_of(&now, f) != value_of(&want, f) {
            return Err(WriteError::Verify(format!(
                "{} would read {:?} instead of {:?}",
                cdrack_core::editor::label(f),
                value_of(&now, f),
                value_of(&want, f)
            )));
        }
    }
    let head_before = original[..head_len(c, original).ok_or(WriteError::Unsupported)?].to_vec();
    let head_after = &cleaned[..head_len(c, &cleaned).ok_or_else(|| WriteError::Verify("no tag region".into()))?];
    let tail_before = original[original.len() - tail_len(c, original)..].to_vec();
    Ok(Prepared {
        container: c,
        head_after_sha256: sha256(head_after),
        head_before,
        tags_before: before.bags,
        tail_after_len: tail_len(c, &cleaned),
        new: cleaned,
        tail_before,
    })
}

fn front_cover(bytes: &[u8]) -> Result<Picture> {
    let p = Picture::from_reader(&mut &bytes[..]).map_err(lofty_err)?;
    Ok(Picture::unchecked(bytes.to_vec())
        .pic_type(PictureType::CoverFront)
        .mime_type(
            p.mime_type()
                .cloned()
                .ok_or_else(|| WriteError::Refused("the cover is not an image type a tag can hold".into()))?,
        )
        .build())
}

fn edit_flac(original: &[u8], plan: &Plan, cover: Option<&[u8]>) -> Result<Vec<u8>> {
    // lofty will not save a FLAC that starts with an ID3v2 tag; it is set
    // aside and put back byte for byte (decision 35).
    let lead = id3_len(original);
    let rest = &original[lead..];
    let mut f = FlacFile::read_from(&mut Cursor::new(rest), options()).map_err(lofty_err)?;
    let old = f.vorbis_comments().cloned().unwrap_or_default();
    // Rebuilt in order: lofty's remove() reorders the other comments.
    let dropped = |k: &str| plan.drop.iter().any(|d| d.eq_ignore_ascii_case(k));
    let mut vc = VorbisComments::default();
    vc.set_vendor(old.vendor().to_string());
    let mut placed = false;
    let place = |vc: &mut VorbisComments| {
        for (k, values) in &plan.set {
            for v in values {
                vc.push(k.clone(), v.clone());
            }
        }
    };
    for (k, v) in old.items() {
        if dropped(k) {
            if !placed {
                place(&mut vc);
                placed = true;
            }
            continue;
        }
        vc.push(k.to_string(), v.to_string());
    }
    if !placed {
        place(&mut vc);
    }
    // lofty leaves out comments with an empty value (`COMMENT=`); when the
    // file has one, the block is written again from this list (decision 100).
    let keep = vc.items().any(|(_, v)| v.is_empty()).then(|| vc.clone());
    f.set_vorbis_comments(vc);
    if plan.cover.is_some() || plan.drop_cover {
        f.remove_picture_type(PictureType::CoverFront);
    }
    if let (Some(_), Some(bytes)) = (&plan.cover, cover) {
        let pic = front_cover(bytes)?;
        let info = PictureInformation::from_picture(&pic).map_err(lofty_err)?;
        f.insert_picture(pic, Some(info)).map_err(lofty_err)?;
    }
    let mut out = Cursor::new(rest.to_vec());
    f.save_to(&mut out, WriteOptions::default()).map_err(lofty_err)?;
    let mut saved = out.into_inner();
    if let Some(vc) = keep {
        saved = put_vorbis_block(&saved, &vc)?;
    }
    let mut bytes = original[..lead].to_vec();
    bytes.extend(saved);
    Ok(bytes)
}

/// The FLAC (from `fLaC`) with its VORBIS_COMMENT block holding exactly
/// `vc`: vendor and every entry in order, empty values too. A file without
/// the block gets it after STREAMINFO. Everything else stays as it is.
fn put_vorbis_block(flac: &[u8], vc: &VorbisComments) -> Result<Vec<u8>> {
    let bad = || WriteError::Verify("the FLAC metadata does not parse".into());
    if flac.get(..4) != Some(b"fLaC") {
        return Err(bad());
    }
    let mut body = Vec::new();
    let vendor = vc.vendor().as_bytes();
    body.extend((vendor.len() as u32).to_le_bytes());
    body.extend(vendor);
    let items: Vec<(&str, &str)> = vc.items().collect();
    body.extend((items.len() as u32).to_le_bytes());
    for (k, v) in items {
        let c = format!("{k}={v}");
        body.extend((c.len() as u32).to_le_bytes());
        body.extend(c.as_bytes());
    }
    if body.len() >= 1 << 24 {
        return Err(WriteError::Verify("the comments are too large for one block".into()));
    }
    // The metadata blocks, as (type, body).
    let mut blocks: Vec<(u8, &[u8])> = Vec::new();
    let mut i = 4;
    loop {
        let h = *flac.get(i).ok_or_else(bad)?;
        let n = u32::from_be_bytes([0, *flac.get(i + 1).ok_or_else(bad)?, flac[i + 2], flac[i + 3]]) as usize;
        let b = flac.get(i + 4..i + 4 + n).ok_or_else(bad)?;
        blocks.push((h & 0x7f, b));
        i += 4 + n;
        if h & 0x80 != 0 {
            break;
        }
    }
    let mut placed = false;
    let mut out_blocks: Vec<(u8, &[u8])> = Vec::with_capacity(blocks.len() + 1);
    for (t, b) in blocks {
        if t == 4 {
            if !placed {
                out_blocks.push((4, body.as_slice()));
                placed = true;
            }
            continue;
        }
        out_blocks.push((t, b));
        if t == 0 && !placed {
            out_blocks.push((4, body.as_slice()));
            placed = true;
        }
    }
    let mut out = b"fLaC".to_vec();
    let last = out_blocks.len() - 1;
    for (k, (t, b)) in out_blocks.iter().enumerate() {
        out.push(*t | if k == last { 0x80 } else { 0 });
        out.extend(&(b.len() as u32).to_be_bytes()[1..]);
        out.extend(*b);
    }
    out.extend(&flac[i..]);
    Ok(out)
}

/// A frame's key as the probe names it.
fn frame_key(f: &Frame<'_>) -> String {
    match f {
        Frame::UserText(t) => format!("TXXX:{}", t.description),
        f => f.id_str().to_string(),
    }
}

fn edit_mpeg(original: &[u8], plan: &Plan, target: Target, cover: Option<&[u8]>) -> Result<Vec<u8>> {
    let f = MpegFile::read_from(&mut Cursor::new(original), options()).map_err(lofty_err)?;
    let mut tag: Id3v2Tag = f.id3v2().cloned().unwrap_or_default();
    let v23 = target == Target::Id3v2(3);
    let enc = if v23 { TextEncoding::UTF16 } else { TextEncoding::UTF8 };
    tag.retain(|fr| !plan.drop.iter().any(|d| *d == frame_key(fr)));
    for (k, values) in &plan.set {
        // ID3v2.4 separates several values with NUL; 2.3 plans hold one.
        let value = values.join("\0");
        let frame = match k.strip_prefix("TXXX:") {
            Some(desc) => Frame::UserText(ExtendedTextFrame::new(enc, desc.to_string(), value)),
            None => Frame::Text(TextInformationFrame::new(
                FrameId::new(Cow::Owned(k.clone())).map_err(lofty_err)?,
                enc,
                value,
            )),
        };
        tag.insert(frame);
    }
    if plan.cover.is_some() || plan.drop_cover {
        tag.remove_picture_type(PictureType::CoverFront);
    }
    if let (Some(_), Some(bytes)) = (&plan.cover, cover) {
        tag.insert_picture(front_cover(bytes)?);
    }
    let mut out = Cursor::new(original.to_vec());
    let mut opts = WriteOptions::default();
    opts.use_id3v23(v23);
    tag.save_to(&mut out, opts).map_err(lofty_err)?;
    Ok(out.into_inner())
}

fn own(bags: &[TagBag], target: Target) -> Option<&TagBag> {
    bags.iter().find(|b| match target {
        Target::Vorbis => b.format == TagFormat::Vorbis,
        Target::Id3v2(_) => b.format.is_id3v2(),
    })
}

#[allow(clippy::too_many_arguments)]
fn verify(
    before: &probe::Probe,
    original: &[u8],
    new: &[u8],
    target: Target,
    writes: &[(Field, Option<Value>)],
    fields: &[Field],
    plan: &Plan,
    cover: Option<&[u8]>,
) -> Result<()> {
    let fail = |m: String| Err(WriteError::Verify(m));
    let after = probe::probe_bytes(new).map_err(|e| WriteError::Verify(format!("the new file does not read: {e}")))?;
    if after.container != before.container || after.identity != before.identity {
        return fail("the audio identity changed".into());
    }
    let c = before.container;
    let (hb, ha) = (head_len(c, original), head_len(c, new));
    let (Some(hb), Some(ha)) = (hb, ha) else { return fail("the tag region could not be found".into()) };
    if original[hb..] != new[ha..] {
        return fail("bytes after the tag changed (audio, or an APE or ID3v1 tail)".into());
    }
    if c == Container::Flac {
        let (lb, la) = (id3_len(original), id3_len(new));
        if original[..lb] != new[..la] {
            return fail("the leading ID3v2 tag changed".into());
        }
    }

    // Read back as the catalog reads it.
    let was = Track::from_tags(&before.bags);
    let now = Track::from_tags(&after.bags);
    let want = tagwrite::expected(&was, writes);
    for f in Field::ALL {
        if f == Field::Cover {
            continue;
        }
        let (got, exp) = (value_of(&now, f), value_of(&want, f));
        if got != exp {
            return fail(format!(
                "{} reads {:?}, expected {:?}{}",
                cdrack_core::editor::label(f),
                got,
                exp,
                if exp.is_none() { " (a leftover tag may hold it: clean up leftover tags first)" } else { "" }
            ));
        }
    }
    // MusicBrainz ids: only the written artist id fields may change
    // (decision 92); `want` is the file's ids with those laid over.
    if now.mbid != want.mbid || now.replay_gain != was.replay_gain || now.lyrics != was.lyrics {
        return fail("MusicBrainz ids, ReplayGain or lyrics changed".into());
    }

    // Raw: outside the written keys, the own tag is unchanged and in order;
    // the other tag blocks are unchanged.
    let intended = tagwrite::intended_keys(target, fields);
    let mine = |k: &str| match target {
        Target::Vorbis => intended.iter().any(|i| i.eq_ignore_ascii_case(k)),
        Target::Id3v2(_) => intended.iter().any(|i| i == k),
    };
    let (ob, oa) = (own(&before.bags, target), own(&after.bags, target));
    let rest = |b: Option<&TagBag>| -> Vec<(String, String)> {
        b.map(|b| b.entries.iter().filter(|e| !mine(&e.key)).map(|e| (e.key.clone(), e.value.clone())).collect())
            .unwrap_or_default()
    };
    if rest(ob) != rest(oa) {
        return fail("a tag entry outside the written fields changed".into());
    }
    let others = |bags: &[TagBag]| -> Vec<TagBag> {
        bags.iter().filter(|b| own(std::slice::from_ref(*b), target).is_none()).cloned().collect()
    };
    if others(&before.bags) != others(&after.bags) {
        return fail("another tag block changed".into());
    }

    // Pictures: all but the front cover unchanged; the front cover as planned.
    let pics = |b: Option<&TagBag>| b.map(|b| b.pictures.clone()).unwrap_or_default();
    let (pb, pa) = (pics(ob), pics(oa));
    let not_front = |v: &[cdrack_core::tags::Picture]| v.iter().filter(|p| p.kind != 3).cloned().collect::<Vec<_>>();
    if plan.cover.is_none() && !plan.drop_cover {
        if pb != pa {
            return fail("the pictures changed".into());
        }
    } else {
        if not_front(&pb) != not_front(&pa) {
            return fail("a picture other than the front cover changed".into());
        }
        let fronts: Vec<_> = pa.iter().filter(|p| p.kind == 3).collect();
        let ok = match cover {
            Some(bytes) if plan.cover.is_some() => fronts.len() == 1 && fronts[0].len == bytes.len(),
            _ => fronts.is_empty(),
        };
        if !ok {
            return fail("the front cover is not what was written".into());
        }
    }
    Ok(())
}

/// Read a file whole, refusing one that changed since the scan or is too
/// large.
pub fn read_checked(path: &Path, size: u64, mtime_ns: i64) -> Result<Vec<u8>> {
    let meta = fs::metadata(path)?;
    if meta.len() > MAX_FILE {
        return Err(WriteError::TooLarge);
    }
    if meta.len() != size || crate::walk::mtime_ns(&meta) != mtime_ns {
        return Err(WriteError::Changed);
    }
    let bytes = fs::read(path)?;
    if bytes.len() as u64 != size {
        return Err(WriteError::Changed);
    }
    Ok(bytes)
}

/// The hidden temporary file a write to `path` uses (the walker skips
/// hidden entries).
pub fn temp_path(path: &Path) -> PathBuf {
    let dir = path.parent().unwrap_or(Path::new("."));
    dir.join(format!(".cdrack-write-{}", uuid::Uuid::new_v4().simple()))
}

/// Put `bytes` in place of `path` atomically: a hidden file in the same
/// folder, synced, given the original's permission bits, renamed over the
/// original, the folder synced; then read back and compared. Returns the
/// new size and mtime.
pub fn replace(path: &Path, temp: &Path, bytes: &[u8]) -> Result<(u64, i64)> {
    let perms = fs::metadata(path)?.permissions();
    let result = (|| -> Result<()> {
        let mut f = File::options().write(true).create_new(true).open(temp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::set_permissions(temp, perms)?;
        fs::rename(temp, path)?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(temp);
        return Err(e);
    }
    if let Some(dir) = path.parent() {
        File::open(dir)?.sync_all()?;
    }
    let back = fs::read(path)?;
    if back != bytes {
        return Err(WriteError::Verify("what landed on disk differs from what was written".into()));
    }
    let meta = fs::metadata(path)?;
    Ok((meta.len(), crate::walk::mtime_ns(&meta)))
}

/// The file as it was: the journaled tag region, the current audio, and
/// the journaled tail (bytes a cleanup removed; empty for an ordinary
/// write, whose tail stays). Refused when the file is not what the write
/// left.
pub fn undo_bytes(
    container: Container,
    current: &[u8],
    head_before: &[u8],
    head_after_sha256: &str,
    tail_before: &[u8],
    tail_after_len: usize,
) -> Result<Vec<u8>> {
    let h = head_len(container, current).ok_or(WriteError::Changed)?;
    if sha256(&current[..h]) != head_after_sha256 || current.len() < h + tail_after_len {
        return Err(WriteError::Changed);
    }
    let mut out = head_before.to_vec();
    if tail_before.is_empty() {
        out.extend_from_slice(&current[h..]);
    } else {
        out.extend_from_slice(&current[h..current.len() - tail_after_len]);
        out.extend_from_slice(tail_before);
    }
    Ok(out)
}

/// Check an undo before it is written: the same identity, and the tags as
/// they were before the write.
pub fn verify_undo(current: &[u8], restored: &[u8], tags_before: &[TagBag]) -> Result<()> {
    let now = probe::probe_bytes(current).map_err(|e| WriteError::Read(e.to_string()))?;
    let back = probe::probe_bytes(restored)
        .map_err(|e| WriteError::Verify(format!("the restored file does not read: {e}")))?;
    if back.identity != now.identity {
        return Err(WriteError::Verify("the audio identity would change".into()));
    }
    if back.bags != tags_before {
        return Err(WriteError::Verify("the restored tags differ from the journal".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id3_lengths() {
        let mut b = b"ID3\x04\x00\x00\x00\x00\x01\x00".to_vec();
        b.extend(vec![0u8; 128]);
        b.extend(b"rest");
        assert_eq!(id3_len(&b), 138);
        assert_eq!(id3_len(b"fLaC"), 0);
    }
}
