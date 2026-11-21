//! Synthetic, tagged audio files for the scanner tests: real FLAC (flacenc)
//! and real MP3 (LAME), with tags written by hand as bytes (Vorbis comment
//! blocks, an ID3v2.4 tag), so the tests do not depend on a tag writer.
#![allow(dead_code)]

pub const RATE: u32 = 44_100;

/// Stereo 16-bit samples, interleaved; `seed` makes different audio.
pub fn pcm(seed: u32, frames: usize) -> Vec<i32> {
    let mut out = Vec::with_capacity(frames * 2);
    let f = 220.0 + f64::from(seed) * 31.0;
    for i in 0..frames {
        let s = ((i as f64 / f64::from(RATE)) * f * std::f64::consts::TAU).sin() * 8000.0;
        out.push(s as i32);
        out.push((s * 0.6) as i32);
    }
    out
}

/// A stereo sweep from 200 Hz to 4 kHz: unlike a steady tone it lines up
/// with itself at exactly one offset, so a shifted decode shows.
pub fn sweep(frames: usize) -> Vec<i32> {
    let t_total = frames as f64 / f64::from(RATE);
    let mut out = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = i as f64 / f64::from(RATE);
        let phase = std::f64::consts::TAU * (200.0 * t + 3800.0 / (2.0 * t_total) * t * t);
        let s = (phase.sin() * 9000.0) as i32;
        out.push(s);
        out.push(s / 2);
    }
    out
}

fn flac_stream(samples: &[i32]) -> Vec<u8> {
    use flacenc::component::BitRepr;
    use flacenc::error::Verify;
    let cfg = flacenc::config::Encoder::default().into_verified().expect("config");
    let src = flacenc::source::MemSource::from_samples(samples, 2, 16, RATE as usize);
    let stream = flacenc::encode_with_fixed_block_size(&cfg, src, 4096).expect("encode");
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream.write(&mut sink).expect("write");
    sink.as_slice().to_vec()
}

fn block(kind: u8, body: &[u8]) -> Vec<u8> {
    let n = body.len();
    let mut b = vec![kind, (n >> 16) as u8, (n >> 8) as u8, n as u8];
    b.extend(body);
    b
}

/// A FLAC file with these Vorbis comments and, optionally, an embedded
/// front cover.
pub fn flac(seed: u32, frames: usize, comments: &[(&str, &str)], picture: Option<&[u8]>) -> Vec<u8> {
    flac_from(&pcm(seed, frames), comments, picture)
}

/// A FLAC file of these interleaved stereo samples.
pub fn flac_from(samples: &[i32], comments: &[(&str, &str)], picture: Option<&[u8]>) -> Vec<u8> {
    let raw = flac_stream(samples);
    assert_eq!(&raw[..4], b"fLaC");
    // Keep STREAMINFO, drop whatever else the encoder wrote, add ours.
    let mut pos = 4;
    let mut streaminfo = None;
    loop {
        let last = raw[pos] & 0x80 != 0;
        let kind = raw[pos] & 0x7f;
        let len = usize::from(raw[pos + 1]) << 16 | usize::from(raw[pos + 2]) << 8 | usize::from(raw[pos + 3]);
        if kind == 0 {
            let mut si = raw[pos + 4..pos + 4 + len].to_vec();
            // flacenc counts the short last block in the minimum block
            // size; the format excludes it (libFLAC writes min = max), and
            // symphonia refuses the stream otherwise.
            if si[0..2] < si[2..4] {
                let max = [si[2], si[3]];
                si[0..2].copy_from_slice(&max);
            }
            streaminfo = Some(si);
        }
        pos += 4 + len;
        if last {
            break;
        }
    }
    let mut vc = Vec::new();
    let vendor = b"cdrack tests";
    vc.extend((vendor.len() as u32).to_le_bytes());
    vc.extend(vendor);
    vc.extend((comments.len() as u32).to_le_bytes());
    for (k, v) in comments {
        let c = format!("{k}={v}");
        vc.extend((c.len() as u32).to_le_bytes());
        vc.extend(c.as_bytes());
    }
    let mut blocks = vec![block(0, &streaminfo.expect("streaminfo")), block(4, &vc)];
    if let Some(p) = picture {
        let mut b = Vec::new();
        b.extend(3u32.to_be_bytes());
        let mime = b"image/jpeg";
        b.extend((mime.len() as u32).to_be_bytes());
        b.extend(mime);
        b.extend(0u32.to_be_bytes());
        b.extend([0u8; 16]);
        b.extend((p.len() as u32).to_be_bytes());
        b.extend(p);
        blocks.push(block(6, &b));
    }
    let n = blocks.len();
    blocks[n - 1][0] |= 0x80;
    let mut out = b"fLaC".to_vec();
    for b in blocks {
        out.extend(b);
    }
    out.extend(&raw[pos..]);
    out
}

/// MP3 audio with a LAME header (no tags yet) and how many samples it holds.
pub fn mp3_audio(seed: u32, frames: usize) -> Vec<u8> {
    mp3_from(&pcm(seed, frames))
}

/// MP3 (LAME, 320 kbps, with its gapless header) of these interleaved
/// stereo samples.
pub fn mp3_from(samples: &[i32]) -> Vec<u8> {
    let frames = samples.len() / 2;
    use mp3lame_encoder::{Bitrate, Builder, FlushGap, InterleavedPcm, Quality};
    let mut enc = Builder::new()
        .expect("lame")
        .with_num_channels(2)
        .unwrap()
        .with_sample_rate(RATE)
        .unwrap()
        .with_brate(Bitrate::Kbps320)
        .unwrap()
        .with_quality(Quality::Best)
        .unwrap()
        .with_to_write_vbr_tag(true)
        .unwrap()
        .build()
        .unwrap();
    let pcm16: Vec<i16> = samples.iter().map(|s| *s as i16).collect();
    // LAME treats a zero-capacity buffer as unlimited: always reserve.
    let mut out = Vec::with_capacity(mp3lame_encoder::max_required_buffer_size(frames) + 7200);
    enc.encode_to_vec(InterleavedPcm(&pcm16), &mut out).unwrap();
    out.reserve(7200);
    enc.flush_to_vec::<FlushGap>(&mut out).unwrap();
    let mut tag = Vec::with_capacity(enc.lame_tag_size());
    enc.lame_tag_encode_to_vec(&mut tag).expect("lame tag");
    // The encoder left room for the tag frame at the start; fill it.
    out[..tag.len()].copy_from_slice(&tag);
    out
}

fn syncsafe(n: usize) -> [u8; 4] {
    [(n >> 21) as u8 & 0x7f, (n >> 14) as u8 & 0x7f, (n >> 7) as u8 & 0x7f, n as u8 & 0x7f]
}

/// An ID3v2.4 tag with UTF-8 text frames and, optionally, a front cover.
pub fn id3v24(frames: &[(&str, &str)], picture: Option<&[u8]>) -> Vec<u8> {
    let mut body = Vec::new();
    let mut frame = |id: &str, payload: Vec<u8>| {
        body.extend(id.as_bytes());
        body.extend(syncsafe(payload.len()));
        body.extend([0, 0]);
        body.extend(payload);
    };
    for (id, text) in frames {
        let mut p = vec![3u8];
        p.extend(text.as_bytes());
        frame(id, p);
    }
    if let Some(pic) = picture {
        let mut p = vec![3u8];
        p.extend(b"image/jpeg\0");
        p.push(3);
        p.push(0);
        p.extend(pic);
        frame("APIC", p);
    }
    let mut tag = b"ID3\x04\x00\x00".to_vec();
    tag.extend(syncsafe(body.len()));
    tag.extend(body);
    tag
}

/// A solid-color JPEG.
pub fn jpeg(rgb: [u8; 3]) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(64, 48, image::Rgb(rgb));
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90).encode_image(&img).unwrap();
    out
}
