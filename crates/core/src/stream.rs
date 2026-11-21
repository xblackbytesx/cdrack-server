//! Exact stream facts from the bytes (decision 22: lengths come from
//! STREAMINFO and the LAME header, not from a tag library's estimate).
//!
//! - FLAC: sample rate, channels, bit depth and the total sample count
//!   from STREAMINFO.
//! - MP3: the first frame header, then a Xing/Info header with the LAME
//!   extension: frame count, encoder delay and padding. The playable
//!   length is `frames * samples_per_frame - delay - padding`, the same
//!   arithmetic FFmpeg uses for gapless playback. Without that header the
//!   count is unknown (the caller estimates the duration).

use std::io;

use crate::identity::Source;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StreamInfo {
    pub sample_rate: u32,
    pub channels: u8,
    pub bits_per_sample: Option<u8>,
    /// Playable samples per channel, when the file states them.
    pub total_samples: Option<u64>,
    /// MP3 encoder delay and padding from the LAME header.
    pub encoder_delay: Option<u32>,
    pub encoder_padding: Option<u32>,
}

impl StreamInfo {
    pub fn duration_ms(&self) -> Option<u64> {
        let n = self.total_samples?;
        (self.sample_rate > 0).then(|| n * 1000 / u64::from(self.sample_rate))
    }
}

fn syncsafe(b: &[u8]) -> u64 {
    b.iter().fold(0u64, |acc, x| (acc << 7) | u64::from(x & 0x7f))
}

fn read<S: Source>(src: &mut S, pos: u64, buf: &mut [u8]) -> io::Result<bool> {
    if pos.checked_add(buf.len() as u64).is_none_or(|e| e > src.size()) {
        return Ok(false);
    }
    src.read_exact_at(pos, buf)?;
    Ok(true)
}

fn skip_id3v2<S: Source>(src: &mut S) -> io::Result<u64> {
    let mut pos = 0;
    let mut h = [0u8; 10];
    while read(src, pos, &mut h)? && &h[..3] == b"ID3" {
        pos += 10 + syncsafe(&h[6..10]) + if h[5] & 0x10 != 0 { 10 } else { 0 };
    }
    Ok(pos)
}

/// STREAMINFO of a FLAC file; None when it is not one.
pub fn flac<S: Source>(src: &mut S) -> io::Result<Option<StreamInfo>> {
    let pos = skip_id3v2(src)?;
    let mut head = [0u8; 8 + 34];
    if !read(src, pos, &mut head)? || &head[..4] != b"fLaC" || head[4] & 0x7f != 0 {
        return Ok(None);
    }
    let b = &head[8..];
    let sample_rate = (u32::from(b[10]) << 12) | (u32::from(b[11]) << 4) | (u32::from(b[12]) >> 4);
    let channels = ((b[12] >> 1) & 0x07) + 1;
    let bits = (((b[12] & 1) << 4) | (b[13] >> 4)) + 1;
    let total = (u64::from(b[13] & 0x0f) << 32) | u64::from(u32::from_be_bytes([b[14], b[15], b[16], b[17]]));
    Ok(Some(StreamInfo {
        sample_rate,
        channels,
        bits_per_sample: Some(bits),
        total_samples: (total > 0).then_some(total),
        encoder_delay: None,
        encoder_padding: None,
    }))
}

struct FrameHeader {
    mpeg1: bool,
    sample_rate: u32,
    mono: bool,
    len: u64,
}

const BITRATES_V1_L3: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
const BITRATES_V2_L3: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

/// A Layer III frame header; None for anything else.
fn frame_header(h: [u8; 4]) -> Option<FrameHeader> {
    if h[0] != 0xFF || h[1] & 0xE0 != 0xE0 {
        return None;
    }
    let version = (h[1] >> 3) & 3; // 3 = MPEG1, 2 = MPEG2, 0 = MPEG2.5
    let layer = (h[1] >> 1) & 3; // 1 = Layer III
    let bitrate_idx = (h[2] >> 4) as usize;
    let rate_idx = ((h[2] >> 2) & 3) as usize;
    if version == 1 || layer != 1 || bitrate_idx == 0 || bitrate_idx == 15 || rate_idx == 3 {
        return None;
    }
    let mpeg1 = version == 3;
    let base = [44_100, 48_000, 32_000][rate_idx];
    let sample_rate = match version {
        3 => base,
        2 => base / 2,
        _ => base / 4,
    };
    let kbps = if mpeg1 { BITRATES_V1_L3[bitrate_idx] } else { BITRATES_V2_L3[bitrate_idx] };
    let padding = u64::from((h[2] >> 1) & 1);
    let len = u64::from(if mpeg1 { 144_000 } else { 72_000 } * kbps / sample_rate) + padding;
    Some(FrameHeader { mpeg1, sample_rate, mono: h[3] >> 6 == 3, len })
}

/// The first Layer III frame at or after `start`, confirmed by the one after
/// it, within 64 KB: taggers leave padding or junk between the ID3v2 tag and
/// the audio, and players skip it the same way.
fn first_frame<S: Source>(src: &mut S, start: u64) -> io::Result<Option<(u64, FrameHeader)>> {
    let mut pos = start;
    let limit = start + 64 * 1024;
    loop {
        let mut h = [0u8; 4];
        if pos > limit || !read(src, pos, &mut h)? {
            return Ok(None);
        }
        if let Some(fh) = frame_header(h) {
            let mut next = [0u8; 4];
            if !read(src, pos + fh.len, &mut next)? || frame_header(next).is_some() {
                return Ok(Some((pos, fh)));
            }
        }
        pos += 1;
    }
}

/// Where the MP3 audio starts when something other than a frame follows the
/// tags at `start`; None when no confirmed frame is near.
pub fn mpeg_resync<S: Source>(src: &mut S, start: u64) -> io::Result<Option<u64>> {
    Ok(first_frame(src, start)?.map(|(pos, _)| pos))
}

/// Stream facts of an MP3; None when no Layer III frame is found near the
/// start.
pub fn mpeg<S: Source>(src: &mut S) -> io::Result<Option<StreamInfo>> {
    let start = skip_id3v2(src)?;
    let Some((pos, header)) = first_frame(src, start)? else {
        return Ok(None);
    };
    let spf: u64 = if header.mpeg1 { 1152 } else { 576 };
    let side = match (header.mpeg1, header.mono) {
        (true, false) => 32,
        (true, true) | (false, false) => 17,
        (false, true) => 9,
    };
    let mut info = StreamInfo {
        sample_rate: header.sample_rate,
        channels: if header.mono { 1 } else { 2 },
        ..StreamInfo::default()
    };
    let xing = pos + 4 + side;
    let mut tag = [0u8; 8];
    if !read(src, xing, &mut tag)? || !(&tag[..4] == b"Xing" || &tag[..4] == b"Info") {
        return Ok(Some(info));
    }
    let flags = u32::from_be_bytes([tag[4], tag[5], tag[6], tag[7]]);
    let mut at = xing + 8;
    let mut frames = None;
    if flags & 1 != 0 {
        let mut b = [0u8; 4];
        if read(src, at, &mut b)? {
            frames = Some(u64::from(u32::from_be_bytes(b)));
        }
        at += 4;
    }
    for (bit, len) in [(2, 4), (4, 100), (8, 4)] {
        if flags & bit != 0 {
            at += len;
        }
    }
    // LAME extension: encoder (9), revision (1), lowpass (1), peak (4),
    // two gains (4), flags (1), bitrate (1), delay and padding (3).
    let mut ext = [0u8; 24];
    let lame = read(src, at, &mut ext)? && ext[..4].iter().all(|b| b.is_ascii_alphanumeric());
    if lame {
        let delay = (u32::from(ext[21]) << 4) | (u32::from(ext[22]) >> 4);
        let padding = (u32::from(ext[22] & 0x0f) << 8) | u32::from(ext[23]);
        info.encoder_delay = Some(delay);
        info.encoder_padding = Some(padding);
        if let Some(f) = frames {
            info.total_samples = (f * spf).checked_sub(u64::from(delay) + u64::from(padding)).filter(|n| *n > 0);
        }
    } else if let Some(f) = frames {
        info.total_samples = Some(f * spf).filter(|n| *n > 0);
    }
    Ok(Some(info))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn streaminfo(rate: u32, channels: u8, bits: u8, total: u64) -> Vec<u8> {
        let mut si = vec![0u8; 34];
        si[10] = (rate >> 12) as u8;
        si[11] = (rate >> 4) as u8;
        si[12] = ((rate & 0x0f) as u8) << 4 | ((channels - 1) << 1) | ((bits - 1) >> 4);
        si[13] = ((bits - 1) & 0x0f) << 4 | ((total >> 32) as u8 & 0x0f);
        si[14..18].copy_from_slice(&(total as u32).to_be_bytes());
        let mut v = b"fLaC".to_vec();
        v.extend([0x80, 0, 0, 34]);
        v.extend(si);
        v
    }

    #[test]
    fn flac_streaminfo() {
        let f = streaminfo(44_100, 2, 16, 132_301);
        let i = flac(&mut &f[..]).unwrap().unwrap();
        assert_eq!((i.sample_rate, i.channels, i.bits_per_sample), (44_100, 2, Some(16)));
        assert_eq!(i.total_samples, Some(132_301));
        assert_eq!(i.duration_ms(), Some(3000));
        let hi = streaminfo(192_000, 6, 24, (1 << 33) + 5);
        let i = flac(&mut &hi[..]).unwrap().unwrap();
        assert_eq!(
            (i.sample_rate, i.channels, i.bits_per_sample, i.total_samples),
            (192_000, 6, Some(24), Some((1 << 33) + 5))
        );
        assert_eq!(flac(&mut &streaminfo(44_100, 2, 16, 0)[..]).unwrap().unwrap().total_samples, None);
        assert_eq!(flac(&mut &b"nope"[..]).unwrap(), None);
    }

    /// One MPEG1 Layer III stereo 128 kbps 44.1 kHz frame (417 bytes),
    /// optionally carrying a Xing/Info header with a LAME extension.
    fn frame(info: Option<(u32, u32, u32)>) -> Vec<u8> {
        let mut f = vec![0xFF, 0xFB, 0x90, 0x00];
        f.resize(417, 0);
        if let Some((frames, delay, padding)) = info {
            let x = 4 + 32;
            f[x..x + 4].copy_from_slice(b"Info");
            f[x + 4..x + 8].copy_from_slice(&1u32.to_be_bytes());
            f[x + 8..x + 12].copy_from_slice(&frames.to_be_bytes());
            let l = x + 12;
            f[l..l + 9].copy_from_slice(b"LAME3.100");
            f[l + 21] = (delay >> 4) as u8;
            f[l + 22] = ((delay & 0x0f) << 4) as u8 | (padding >> 8) as u8;
            f[l + 23] = padding as u8;
        }
        f
    }

    #[test]
    fn mp3_with_lame_header_is_exact() {
        let mut file = vec![0u8; 3]; // junk before the first frame
        file.extend(frame(Some((117, 576, 1188))));
        for _ in 0..3 {
            file.extend(frame(None));
        }
        let i = mpeg(&mut &file[..]).unwrap().unwrap();
        assert_eq!((i.sample_rate, i.channels), (44_100, 2));
        assert_eq!((i.encoder_delay, i.encoder_padding), (Some(576), Some(1188)));
        assert_eq!(i.total_samples, Some(117 * 1152 - 576 - 1188));
    }

    #[test]
    fn mp3_without_xing_has_no_count() {
        let file: Vec<u8> = [frame(None), frame(None)].concat();
        let i = mpeg(&mut &file[..]).unwrap().unwrap();
        assert_eq!(i.total_samples, None);
        assert_eq!(mpeg(&mut &b"no frames here"[..]).unwrap(), None);
        // A lone sync word followed by garbage is not a frame.
        let mut junk = vec![0xFF, 0xFB, 0x90, 0x00];
        junk.resize(417, 0x11);
        junk.extend([0x22; 8]);
        assert_eq!(mpeg(&mut &junk[..]).unwrap(), None);
    }
}
