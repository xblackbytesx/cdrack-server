//! Audio identity and the scanner's ladder (decision 5, measured in S1,
//! decision 22).
//!
//! - FLAC: the STREAMINFO MD5 of the decoded samples. Survives retags,
//!   renames, moves and re-encodes at another compression level.
//! - FLAC with a zeroed MD5, MP3 and other MPEG audio: SHA-256 over the
//!   bytes between the leading tags (ID3v2, any number, footer included, and
//!   FLAC metadata blocks) and the trailing tags (ID3v1, APEv1/v2,
//!   Lyrics3v2, in any order). Survives retags.
//! - Ogg and MP4 keep their tags inside the stream, so a retag changes
//!   their bytes. Until a rule for them is measured they get a whole-file
//!   hash, marked as not stable across retags.
//!
//! Core does no IO: callers hand in a `Source` (a file in the server, a
//! byte slice in tests).

use std::fmt;
use std::io;
use std::str::FromStr;

use sha2::{Digest, Sha256};

/// Random access to a file's bytes.
pub trait Source {
    fn size(&self) -> u64;
    /// Fill `buf` from `pos`; an error when the source ends first.
    fn read_exact_at(&mut self, pos: u64, buf: &mut [u8]) -> io::Result<()>;
}

impl Source for &[u8] {
    fn size(&self) -> u64 {
        self.len() as u64
    }

    fn read_exact_at(&mut self, pos: u64, buf: &mut [u8]) -> io::Result<()> {
        let start = usize::try_from(pos).map_err(|_| io::ErrorKind::UnexpectedEof)?;
        let end = start.checked_add(buf.len()).filter(|e| *e <= self.len()).ok_or(io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(&self[start..end]);
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Identity {
    /// `flac-md5:<hex>`
    FlacMd5([u8; 16]),
    /// `audio-sha256:<hex>`: the payload between the tags.
    AudioSha256([u8; 32]),
    /// `file-sha256:<hex>`: Ogg, MP4 and anything unrecognized; a retag
    /// changes it.
    FileSha256([u8; 32]),
}

impl Identity {
    /// Whether a retag keeps this identity.
    pub fn survives_retag(&self) -> bool {
        !matches!(self, Identity::FileSha256(_))
    }
}

impl fmt::Display for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (prefix, bytes): (&str, &[u8]) = match self {
            Identity::FlacMd5(b) => ("flac-md5", b),
            Identity::AudioSha256(b) => ("audio-sha256", b),
            Identity::FileSha256(b) => ("file-sha256", b),
        };
        f.write_str(prefix)?;
        f.write_str(":")?;
        for b in bytes {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not an audio identity: {0:?}")]
pub struct BadIdentity(String);

impl FromStr for Identity {
    type Err = BadIdentity;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || BadIdentity(s.to_string());
        let (prefix, hex) = s.split_once(':').ok_or_else(bad)?;
        fn decode<const N: usize>(hex: &str) -> Option<[u8; N]> {
            if hex.len() != N * 2 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return None;
            }
            let mut out = [0u8; N];
            for (i, o) in out.iter_mut().enumerate() {
                *o = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
            }
            Some(out)
        }
        match prefix {
            "flac-md5" => decode(hex).map(Identity::FlacMd5),
            "audio-sha256" => decode(hex).map(Identity::AudioSha256),
            "file-sha256" => decode(hex).map(Identity::FileSha256),
            _ => None,
        }
        .ok_or_else(bad)
    }
}

/// What the bytes say a file is (never the extension).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    Flac,
    /// MPEG audio frames (MP3) or ADTS.
    Mpeg,
    Ogg,
    Mp4,
    Unknown,
}

fn syncsafe(b: &[u8]) -> u64 {
    b.iter().fold(0u64, |acc, x| (acc << 7) | u64::from(x & 0x7f))
}

/// Read up to `buf.len()` bytes at `pos`; false when the source is shorter.
fn try_read<S: Source>(src: &mut S, pos: u64, buf: &mut [u8]) -> io::Result<bool> {
    if pos.checked_add(buf.len() as u64).is_none_or(|end| end > src.size()) {
        return Ok(false);
    }
    src.read_exact_at(pos, buf)?;
    Ok(true)
}

/// Past any number of leading ID3v2 tags.
fn skip_id3v2<S: Source>(src: &mut S, mut pos: u64) -> io::Result<u64> {
    let mut h = [0u8; 10];
    while try_read(src, pos, &mut h)? && &h[..3] == b"ID3" {
        let footer = if h[5] & 0x10 != 0 { 10 } else { 0 };
        pos += 10 + syncsafe(&h[6..10]) + footer;
    }
    Ok(pos.min(src.size()))
}

/// End of the audio: strip ID3v1, APEv1/v2 and Lyrics3v2 tails, in any
/// order, never past `start`.
fn payload_end<S: Source>(src: &mut S, start: u64) -> io::Result<u64> {
    let mut end = src.size();
    loop {
        if end >= start + 128 {
            let mut b = [0u8; 3];
            src.read_exact_at(end - 128, &mut b)?;
            if &b == b"TAG" {
                end -= 128;
                continue;
            }
        }
        if end >= start + 32 {
            let mut b = [0u8; 32];
            src.read_exact_at(end - 32, &mut b)?;
            if &b[..8] == b"APETAGEX" {
                let size = u64::from(u32::from_le_bytes([b[12], b[13], b[14], b[15]]));
                let flags = u32::from_le_bytes([b[20], b[21], b[22], b[23]]);
                let header = if flags & 0x8000_0000 != 0 { 32 } else { 0 };
                end = end.saturating_sub(size + header).max(start);
                continue;
            }
        }
        if end >= start + 15 {
            let mut b = [0u8; 15];
            src.read_exact_at(end - 15, &mut b)?;
            if &b[6..] == b"LYRICS200"
                && let Some(size) = std::str::from_utf8(&b[..6]).ok().and_then(|s| s.parse::<u64>().ok())
            {
                end = end.saturating_sub(size + 15).max(start);
                continue;
            }
        }
        return Ok(end);
    }
}

fn sha256_range<S: Source>(src: &mut S, start: u64, end: u64) -> io::Result<[u8; 32]> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; (end - start).min(1 << 20) as usize];
    let mut pos = start;
    while pos < end {
        let want = (end - pos).min(buf.len() as u64) as usize;
        src.read_exact_at(pos, &mut buf[..want])?;
        h.update(&buf[..want]);
        pos += want as u64;
    }
    Ok(h.finalize().into())
}

/// The container, from the first bytes after any ID3v2 tags; reads only
/// the headers.
pub fn sniff<S: Source>(src: &mut S) -> io::Result<Container> {
    let pos = skip_id3v2(src, 0)?;
    let mut m = [0u8; 8];
    let have4 = try_read(src, pos, &mut m[..4])?;
    Ok(if have4 && &m[..4] == b"fLaC" {
        Container::Flac
    } else if have4 && m[0] == 0xFF && m[1] & 0xE0 == 0xE0 {
        Container::Mpeg
    } else if have4 && &m[..4] == b"OggS" {
        Container::Ogg
    } else if try_read(src, pos, &mut m)? && &m[4..8] == b"ftyp" {
        Container::Mp4
    } else if crate::stream::mpeg_resync(src, pos)?.is_some() {
        Container::Mpeg
    } else {
        Container::Unknown
    })
}

/// Sniff the container and compute the identity. Reads only the headers
/// for a FLAC with an MD5; the whole payload otherwise.
pub fn identify<S: Source>(src: &mut S) -> io::Result<(Container, Identity)> {
    let mut pos = skip_id3v2(src, 0)?;
    let mut magic = [0u8; 8];
    let have = try_read(src, pos, &mut magic[..4])?;
    if have && &magic[..4] == b"fLaC" {
        pos += 4;
        let mut md5 = None;
        loop {
            let mut h = [0u8; 4];
            if !try_read(src, pos, &mut h)? {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "truncated FLAC metadata"));
            }
            let last = h[0] & 0x80 != 0;
            let len = u64::from(u32::from_be_bytes([0, h[1], h[2], h[3]]));
            if h[0] & 0x7f == 0 && len >= 34 {
                let mut si = [0u8; 34];
                src.read_exact_at(pos + 4, &mut si)?;
                md5 = Some(<[u8; 16]>::try_from(&si[18..34]).expect("16 bytes"));
            }
            pos += 4 + len;
            if last {
                break;
            }
        }
        if let Some(m) = md5.filter(|m| *m != [0u8; 16]) {
            return Ok((Container::Flac, Identity::FlacMd5(m)));
        }
        let end = payload_end(src, pos.min(src.size()))?;
        return Ok((Container::Flac, Identity::AudioSha256(sha256_range(src, pos.min(end), end)?)));
    }
    let container = if have && magic[0] == 0xFF && magic[1] & 0xE0 == 0xE0 {
        Container::Mpeg
    } else if have && &magic[..4] == b"OggS" {
        Container::Ogg
    } else if try_read(src, pos, &mut magic)? && &magic[4..8] == b"ftyp" {
        Container::Mp4
    } else if let Some(frame) = crate::stream::mpeg_resync(src, pos)? {
        // Junk or padding after the tags: the audio starts at the first
        // confirmed frame. Files that sync at once keep the identity above.
        pos = frame;
        Container::Mpeg
    } else {
        Container::Unknown
    };
    if container == Container::Mpeg {
        let end = payload_end(src, pos)?;
        return Ok((container, Identity::AudioSha256(sha256_range(src, pos, end)?)));
    }
    Ok((container, Identity::FileSha256(sha256_range(src, 0, src.size())?)))
}

// ---------------------------------------------------------------------------
// The ladder.

/// A track the catalog already has, in one library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    pub path: String,
    pub size: u64,
    /// Any resolution, as long as the scanner is consistent.
    pub mtime: i64,
    pub identity: Identity,
    pub missing: bool,
}

/// A file the scan found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub path: String,
    pub size: u64,
    pub mtime: i64,
    /// Required for every index `needs_identity` returns.
    pub identity: Option<Identity>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Same path, size and mtime: nothing read.
    Unchanged,
    /// Same path and audio, the file changed: read the tags again.
    Retagged,
    /// Same audio at a new path: the track keeps its id, edits, playlists
    /// and listens.
    Moved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Present {
    pub known: usize,
    pub found: usize,
    pub change: Change,
    /// The track was missing and is back.
    pub was_missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct New {
    pub found: usize,
    /// Present tracks with the same audio at another path: information for
    /// the owner, never merged (decision 5).
    pub same_audio_as: Vec<usize>,
}

/// What a scan means for the catalog. Indices point into the `known` and
/// `found` slices.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub present: Vec<Present>,
    pub new: Vec<New>,
    /// Tracks whose file is gone: mark missing, never delete.
    pub missing: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("found file {0} needs its identity computed first")]
pub struct IdentityNeeded(pub usize);

fn untouched(k: &Known, f: &Found) -> bool {
    !k.missing && k.size == f.size && k.mtime == f.mtime
}

/// The found files that must be identified: all but those whose path, size
/// and mtime match a present track (the cheap rescan of decision 20).
pub fn needs_identity(known: &[Known], found: &[Found]) -> Vec<usize> {
    let by_path = index_paths(known);
    found
        .iter()
        .enumerate()
        .filter(|(_, f)| !by_path.get(f.path.as_str()).is_some_and(|ks| ks.iter().any(|&k| untouched(&known[k], f))))
        .map(|(i, _)| i)
        .collect()
}

fn index_paths(known: &[Known]) -> std::collections::HashMap<&str, Vec<usize>> {
    let mut m: std::collections::HashMap<&str, Vec<usize>> = std::collections::HashMap::new();
    for (i, k) in known.iter().enumerate() {
        m.entry(k.path.as_str()).or_default().push(i);
    }
    m
}

fn parent(p: &str) -> &str {
    p.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn file_name(p: &str) -> &str {
    p.rsplit_once('/').map(|(_, n)| n).unwrap_or(p)
}

/// Decide, for one library, what every found file and every known track
/// is now:
/// 1. same path, size and mtime: unchanged;
/// 2. same path and identity: retagged (or back from missing);
/// 3. same identity as a track whose path is gone or now holds other
///    audio: moved (pairs prefer the same file name, then the same
///    folder);
/// 4. anything else found is new; anything known and unclaimed is missing.
pub fn reconcile(known: &[Known], found: &[Found]) -> Result<Plan, IdentityNeeded> {
    let by_path = index_paths(known);
    let mut claimed = vec![false; known.len()];
    let mut plan = Plan::default();
    let mut unclaimed: Vec<usize> = Vec::new();

    for (fi, f) in found.iter().enumerate() {
        let at_path = by_path.get(f.path.as_str()).map(Vec::as_slice).unwrap_or(&[]);
        if let Some(&k) = at_path.iter().find(|&&k| !claimed[k] && untouched(&known[k], f)) {
            claimed[k] = true;
            plan.present.push(Present { known: k, found: fi, change: Change::Unchanged, was_missing: false });
            continue;
        }
        let id = f.identity.ok_or(IdentityNeeded(fi))?;
        // Prefer a present track at this path over a missing one.
        let mut same = at_path.iter().copied().filter(|&k| !claimed[k] && known[k].identity == id).collect::<Vec<_>>();
        same.sort_by_key(|&k| known[k].missing);
        if let Some(&k) = same.first() {
            claimed[k] = true;
            let kk = &known[k];
            let change = if kk.size == f.size && kk.mtime == f.mtime { Change::Unchanged } else { Change::Retagged };
            plan.present.push(Present { known: k, found: fi, change, was_missing: kk.missing });
            continue;
        }
        unclaimed.push(fi);
    }

    // Moves: unclaimed files against unclaimed tracks with the same audio.
    let mut orphans: std::collections::HashMap<Identity, Vec<usize>> = std::collections::HashMap::new();
    for (k, kk) in known.iter().enumerate() {
        if !claimed[k] {
            orphans.entry(kk.identity).or_default().push(k);
        }
    }
    let mut still_new: Vec<usize> = Vec::new();
    let mut pairs: Vec<(u8, usize, usize)> = Vec::new();
    for &fi in &unclaimed {
        let f = &found[fi];
        let id = f.identity.expect("checked above");
        for &k in orphans.get(&id).map(Vec::as_slice).unwrap_or(&[]) {
            let kp = known[k].path.as_str();
            let score = 2 * u8::from(file_name(kp) == file_name(&f.path)) + u8::from(parent(kp) == parent(&f.path));
            pairs.push((score, fi, k));
        }
    }
    // Best score first; ties by path order so the result is deterministic.
    pairs.sort_by(|a, b| {
        b.0.cmp(&a.0).then(found[a.1].path.cmp(&found[b.1].path)).then(known[a.2].path.cmp(&known[b.2].path))
    });
    let mut moved_found = vec![false; found.len()];
    for (_, fi, k) in pairs {
        if moved_found[fi] || claimed[k] {
            continue;
        }
        moved_found[fi] = true;
        claimed[k] = true;
        plan.present.push(Present { known: k, found: fi, change: Change::Moved, was_missing: known[k].missing });
    }
    for &fi in &unclaimed {
        if !moved_found[fi] {
            still_new.push(fi);
        }
    }

    // Same audio as a present track: two tracks, flagged.
    let mut present_by_id: std::collections::HashMap<Identity, Vec<usize>> = std::collections::HashMap::new();
    for p in &plan.present {
        present_by_id.entry(known[p.known].identity).or_default().push(p.known);
    }
    for fi in still_new {
        let id = found[fi].identity.expect("checked above");
        let mut same_audio_as = present_by_id.get(&id).cloned().unwrap_or_default();
        same_audio_as.sort_unstable();
        plan.new.push(New { found: fi, same_audio_as });
    }

    plan.missing = (0..known.len()).filter(|&k| !claimed[k] && !known[k].missing).collect();
    plan.present.sort_by_key(|p| p.found);
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- synthetic files (S1 checked the same rules on real encoder output)

    fn id3v2(minor: u8, body: usize, footer: bool) -> Vec<u8> {
        let mut t = vec![b'I', b'D', b'3', minor, 0, if footer { 0x10 } else { 0 }];
        let n = body as u32;
        t.extend([(n >> 21) as u8 & 0x7f, (n >> 14) as u8 & 0x7f, (n >> 7) as u8 & 0x7f, n as u8 & 0x7f]);
        t.extend(std::iter::repeat_n(0x41, body));
        if footer {
            t.extend(b"3DI");
            t.extend([minor, 0, 0x10, 0, 0, 0, 0]);
        }
        t
    }

    fn frames(seed: u8, n: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(n);
        let mut x = u32::from(seed) | 1;
        for i in 0..n {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            v.push(if i % 417 == 0 { 0xFF } else { x as u8 });
        }
        v[1] = 0xFB;
        v
    }

    fn flac(md5: [u8; 16], comment: &str, padding: usize, audio: &[u8]) -> Vec<u8> {
        let mut v = b"fLaC".to_vec();
        let mut si = vec![0u8; 34];
        si[18..34].copy_from_slice(&md5);
        v.extend([0, 0, 0, 34]);
        v.extend(si);
        let c = comment.as_bytes();
        v.extend([4, 0, (c.len() >> 8) as u8, c.len() as u8]);
        v.extend(c);
        v.extend([0x81, 0, (padding >> 8) as u8, padding as u8]);
        v.extend(std::iter::repeat_n(0, padding));
        v.extend(audio);
        v
    }

    fn id3v1() -> Vec<u8> {
        let mut t = b"TAG".to_vec();
        t.resize(128, b' ');
        t
    }

    fn ape(with_header: bool) -> Vec<u8> {
        let items = b"\x05\x00\x00\x00\x00\x00\x00\x00Title\x00Hello";
        let size = (items.len() + 32) as u32;
        let block = |flags: u32| {
            let mut b = b"APETAGEX".to_vec();
            b.extend(2000u32.to_le_bytes());
            b.extend(size.to_le_bytes());
            b.extend(1u32.to_le_bytes());
            b.extend(flags.to_le_bytes());
            b.extend([0u8; 8]);
            b
        };
        let mut t = Vec::new();
        if with_header {
            t.extend(block(0xA000_0000));
        }
        t.extend(items);
        t.extend(block(if with_header { 0x8000_0000 } else { 0 }));
        t
    }

    fn lyrics3() -> Vec<u8> {
        let mut b = b"LYRICSBEGININD0000210LYR00005hello".to_vec();
        let n = b.len();
        b.extend(format!("{n:06}LYRICS200").as_bytes());
        b
    }

    fn id(bytes: &[u8]) -> (Container, Identity) {
        identify(&mut &bytes[..]).unwrap()
    }

    #[test]
    fn flac_md5_survives_retag_and_leading_id3() {
        let md5 = [7u8; 16];
        let a = frames(1, 5000);
        let base = id(&flac(md5, "TITLE=x", 100, &a));
        assert_eq!(base, (Container::Flac, Identity::FlacMd5(md5)));
        assert_eq!(id(&flac(md5, "TITLE=a much longer title", 4000, &frames(2, 900))), base, "only the MD5 counts");
        let mut with_id3 = id3v2(3, 50, false);
        with_id3.extend(flac(md5, "", 0, &a));
        assert_eq!(id(&with_id3), base);
    }

    #[test]
    fn zeroed_flac_md5_falls_back_to_the_frames() {
        let a = frames(1, 5000);
        let (c, base) = id(&flac([0; 16], "TITLE=x", 100, &a));
        assert_eq!(c, Container::Flac);
        assert!(matches!(base, Identity::AudioSha256(_)));
        let mut tailed = flac([0; 16], "TITLE=other", 9000, &a);
        tailed.extend(id3v1());
        assert_eq!(id(&tailed).1, base);
        assert_ne!(id(&flac([0; 16], "", 0, &frames(3, 5000))).1, base);
    }

    #[test]
    fn mp3_payload_survives_every_tag_change() {
        let a = frames(9, 20_000);
        let (c, base) = id(&a);
        assert_eq!(c, Container::Mpeg);
        let variants: Vec<Vec<u8>> = vec![
            [id3v2(3, 300, false), a.clone()].concat(),
            [id3v2(4, 4096, true), a.clone()].concat(),
            [id3v2(4, 10, false), id3v2(3, 20, false), a.clone()].concat(),
            [a.clone(), id3v1()].concat(),
            [a.clone(), ape(true)].concat(),
            [a.clone(), ape(false), id3v1()].concat(),
            [a.clone(), lyrics3(), id3v1()].concat(),
            [id3v2(3, 1, false), a.clone(), ape(true), lyrics3(), id3v1()].concat(),
        ];
        for (i, v) in variants.iter().enumerate() {
            assert_eq!(id(v).1, base, "variant {i}");
        }
        let mut changed = a.clone();
        changed[10_000] ^= 1;
        assert_ne!(id(&changed).1, base, "one audio byte changes the identity");
    }

    /// Layer III frames with real headers (MPEG-1, 128 kbps, 44.1 kHz: 417
    /// bytes each), so a resync can confirm one frame by the next.
    fn real_frames(n: usize) -> Vec<u8> {
        // Bodies without 0xFF, so the only syncs are the real headers.
        let body: Vec<u8> = frames(7, 413).into_iter().map(|b| b & 0x7F).collect();
        (0..n).flat_map(|_| [&[0xFF, 0xFB, 0x90, 0x00][..], &body[..]].concat()).collect()
    }

    #[test]
    fn mp3_with_junk_after_the_tags_is_found_with_the_same_identity() {
        let a = real_frames(30);
        let (c, base) = id(&a);
        assert_eq!(c, Container::Mpeg);
        let variants: Vec<Vec<u8>> = vec![
            // Padding a tagger left outside the declared tag size.
            [id3v2(3, 300, false), vec![0; 1500], a.clone()].concat(),
            // Stray bytes, one of them a lone frame sync.
            [id3v2(4, 20, false), b"junk\xFF\xFBjunk".to_vec(), a.clone()].concat(),
            [vec![0; 9], a.clone(), id3v1()].concat(),
        ];
        for (i, v) in variants.iter().enumerate() {
            assert_eq!(sniff(&mut &v[..]).unwrap(), Container::Mpeg, "variant {i}");
            assert_eq!(id(v), (Container::Mpeg, base), "variant {i}");
        }
        // No confirmed frame within 64 KB stays unsupported.
        assert_eq!(id(&[id3v2(3, 10, false), vec![0; 70_000], a.clone()].concat()).0, Container::Unknown);
        assert_eq!(id(&[0u8; 5000]).0, Container::Unknown);
    }

    #[test]
    fn ogg_and_mp4_hash_the_whole_file() {
        let mut ogg = b"OggS".to_vec();
        ogg.extend(frames(4, 100));
        let (c, i) = id(&ogg);
        assert_eq!(c, Container::Ogg);
        assert!(!i.survives_retag());
        let mut mp4 = vec![0, 0, 0, 24];
        mp4.extend(b"ftypM4A ");
        mp4.extend(frames(5, 100));
        assert_eq!(id(&mp4).0, Container::Mp4);
        assert_eq!(id(b"hello").0, Container::Unknown);
        assert_eq!(id(b"").0, Container::Unknown);
        for bytes in [&ogg[..], &mp4[..], b"hello", b"", &frames(1, 10)[..]] {
            assert_eq!(sniff(&mut &bytes[..]).unwrap(), id(bytes).0);
        }
    }

    #[test]
    fn truncated_and_hostile_inputs_do_not_panic() {
        assert!(identify(&mut &b"fLaC\x00\x00"[..]).is_err());
        // An ID3v2 size pointing past the end.
        let mut v = id3v2(4, 0, false);
        v[6..10].copy_from_slice(&[0x7f; 4]);
        assert_eq!(id(&v).0, Container::Unknown);
        // An APE footer claiming more bytes than the file has.
        let mut a = frames(1, 100);
        let mut tail = ape(false);
        tail[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        a.extend(tail);
        assert!(matches!(id(&a).1, Identity::AudioSha256(_)));
        // A FLAC whose last block runs past the end: no MD5, empty payload.
        let mut f = flac([0; 16], "", 0, &[]);
        f[4 + 4 + 34 + 4 + 1] = 0x7f;
        let _ = identify(&mut &f[..]);
    }

    #[test]
    fn hashing_in_chunks_equals_hashing_at_once() {
        let a = frames(6, (1 << 20) * 2 + 12_345);
        let mut tagged = id3v2(4, 77, false);
        tagged.extend(&a);
        tagged.extend(id3v1());
        assert_eq!(id(&tagged).1, Identity::AudioSha256(Sha256::digest(&a).into()));
    }

    #[test]
    fn the_ladder_accounts_for_everything() {
        // Random libraries and rescans: every found file is present or new
        // exactly once, no track is claimed twice, and a present track that
        // is not claimed goes missing (nothing is silently dropped).
        let mut x: u32 = 0x9e37_79b9;
        let mut rnd = |n: u32| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x % n
        };
        for _ in 0..2000 {
            let known: Vec<Known> = (0..rnd(6))
                .map(|i| Known {
                    path: format!("d{}/{}.flac", rnd(2), i),
                    size: 100,
                    mtime: 1,
                    identity: ident(rnd(4) as u8),
                    missing: rnd(4) == 0,
                })
                .collect();
            let mut found: Vec<Found> = Vec::new();
            for _ in 0..rnd(7) {
                let path = format!("d{}/{}.flac", rnd(3), rnd(7));
                if found.iter().any(|f| f.path == path) {
                    continue;
                }
                let mtime = 1 + i64::from(rnd(2));
                // An untouched file (same path, size and mtime as a present
                // track) has that track's audio; the ladder relies on it.
                let identity = known
                    .iter()
                    .find(|k| !k.missing && k.path == path && k.mtime == mtime)
                    .map_or_else(|| ident(rnd(4) as u8), |k| k.identity);
                found.push(Found { path, size: 100, mtime, identity: Some(identity) });
            }
            let plan = reconcile(&known, &found).unwrap();
            let mut seen_found = vec![0; found.len()];
            let mut seen_known = vec![0; known.len()];
            for p in &plan.present {
                seen_found[p.found] += 1;
                seen_known[p.known] += 1;
                assert_eq!(known[p.known].identity, found[p.found].identity.unwrap(), "{known:?} {found:?}");
                assert_eq!(p.was_missing, known[p.known].missing);
            }
            for n in &plan.new {
                seen_found[n.found] += 1;
            }
            for &m in &plan.missing {
                seen_known[m] += 1;
                assert!(!known[m].missing);
            }
            assert!(seen_found.iter().all(|&c| c == 1), "{known:?} {found:?} {plan:?}");
            assert!(seen_known.iter().all(|&c| c <= 1), "{known:?} {found:?} {plan:?}");
            for (k, kk) in known.iter().enumerate() {
                assert!(kk.missing || seen_known[k] == 1, "present track {k} vanished: {plan:?}");
            }
        }
    }

    #[test]
    fn identity_strings_round_trip() {
        for i in [Identity::FlacMd5([0xab; 16]), Identity::AudioSha256([1; 32]), Identity::FileSha256([0xff; 32])] {
            assert_eq!(i.to_string().parse::<Identity>(), Ok(i));
        }
        assert_eq!(Identity::FlacMd5([0xab; 16]).to_string(), format!("flac-md5:{}", "ab".repeat(16)));
        assert!("flac-md5:AB".parse::<Identity>().is_err());
        assert!("sha1:00".parse::<Identity>().is_err());
        assert!("nonsense".parse::<Identity>().is_err());
    }

    // ---- the ladder

    fn ident(n: u8) -> Identity {
        Identity::FlacMd5([n; 16])
    }

    fn known(path: &str, n: u8) -> Known {
        Known { path: path.into(), size: 100, mtime: 1, identity: ident(n), missing: false }
    }

    fn found(path: &str, n: u8) -> Found {
        Found { path: path.into(), size: 100, mtime: 1, identity: Some(ident(n)) }
    }

    fn touched(mut f: Found) -> Found {
        f.mtime = 2;
        f
    }

    fn p(known: usize, found: usize, change: Change) -> Present {
        Present { known, found, change, was_missing: false }
    }

    #[test]
    fn unchanged_files_need_no_hashing() {
        let k = [known("a/1.flac", 1), known("a/2.flac", 2)];
        let f = [
            Found { identity: None, ..found("a/1.flac", 1) },
            touched(found("a/2.flac", 2)),
            Found { identity: None, ..found("a/3.flac", 3) },
        ];
        assert_eq!(needs_identity(&k, &f), [1, 2]);
        assert_eq!(reconcile(&k, &f), Err(IdentityNeeded(2)), "a file the ladder must identify");
    }

    #[test]
    fn retag_move_new_and_missing() {
        let k = [known("a/1.flac", 1), known("a/2.flac", 2), known("a/3.flac", 3), known("a/4.flac", 4)];
        let f = [found("a/1.flac", 1), touched(found("a/2.flac", 2)), found("b/3.flac", 3), found("a/5.flac", 5)];
        let plan = reconcile(&k, &f).unwrap();
        assert_eq!(plan.present, [p(0, 0, Change::Unchanged), p(1, 1, Change::Retagged), p(2, 2, Change::Moved)]);
        assert_eq!(plan.new, [New { found: 3, same_audio_as: vec![] }]);
        assert_eq!(plan.missing, [3]);
    }

    #[test]
    fn same_audio_at_two_existing_paths_is_two_tracks() {
        let k = [known("album/07.flac", 1)];
        let f = [found("album/07.flac", 1), found("compilation/03.flac", 1)];
        let plan = reconcile(&k, &f).unwrap();
        assert_eq!(plan.present, [p(0, 0, Change::Unchanged)]);
        assert_eq!(plan.new, [New { found: 1, same_audio_as: vec![0] }]);
        assert!(plan.missing.is_empty());
    }

    #[test]
    fn a_missing_track_comes_back_at_its_path_or_elsewhere() {
        let k = [Known { missing: true, ..known("a/1.flac", 1) }, Known { missing: true, ..known("a/2.flac", 2) }];
        let f = [found("a/1.flac", 1), found("z/2.flac", 2)];
        let plan = reconcile(&k, &f).unwrap();
        assert_eq!(
            plan.present,
            [
                Present { known: 0, found: 0, change: Change::Unchanged, was_missing: true },
                Present { known: 1, found: 1, change: Change::Moved, was_missing: true },
            ]
        );
        assert!(plan.missing.is_empty(), "already missing tracks are not reported again");
        let plan = reconcile(&k, &[]).unwrap();
        assert!(plan.missing.is_empty());
    }

    #[test]
    fn a_path_with_new_audio_is_a_new_track_and_the_old_one_goes_missing() {
        let k = [known("a/1.flac", 1)];
        let f = [touched(found("a/1.flac", 9))];
        let plan = reconcile(&k, &f).unwrap();
        assert!(plan.present.is_empty());
        assert_eq!(plan.new, [New { found: 0, same_audio_as: vec![] }]);
        assert_eq!(plan.missing, [0]);
    }

    #[test]
    fn swapped_files_follow_their_audio() {
        let k = [known("a/1.flac", 1), known("a/2.flac", 2)];
        let f = [touched(found("a/1.flac", 2)), touched(found("a/2.flac", 1))];
        let plan = reconcile(&k, &f).unwrap();
        assert_eq!(plan.present, [p(1, 0, Change::Moved), p(0, 1, Change::Moved)]);
        assert!(plan.new.is_empty() && plan.missing.is_empty());
    }

    #[test]
    fn duplicate_moves_pair_by_name_then_folder() {
        // Two copies of the same audio both moved: each follows its name.
        let k = [known("old/x/one.flac", 1), known("old/y/two.flac", 1)];
        let f = [found("new/two.flac", 1), found("new/one.flac", 1)];
        let plan = reconcile(&k, &f).unwrap();
        assert_eq!(plan.present, [p(1, 0, Change::Moved), p(0, 1, Change::Moved)]);
        // Three files, two tracks: the third is new and flagged.
        let f = [found("new/one.flac", 1), found("new/two.flac", 1), found("new/three.flac", 1)];
        let plan = reconcile(&k, &f).unwrap();
        assert_eq!(plan.present.len(), 2);
        assert_eq!(plan.new, [New { found: 2, same_audio_as: vec![0, 1] }]);
    }

    #[test]
    fn a_present_track_wins_its_path_over_a_missing_one() {
        let k = [Known { missing: true, ..known("a/1.flac", 1) }, Known { mtime: 5, ..known("a/1.flac", 1) }];
        let f = [touched(found("a/1.flac", 1))];
        let plan = reconcile(&k, &f).unwrap();
        assert_eq!(plan.present, [p(1, 0, Change::Retagged)]);
        assert!(plan.missing.is_empty());
    }
}
