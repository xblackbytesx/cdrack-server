//! Measuring loudness for ReplayGain 2.0 (decisions 10 and 36): symphonia
//! decodes, ebur128 measures integrated loudness (EBU R128 gating) and the
//! true peak. Gain is -18 LUFS minus the loudness; the album's loudness
//! comes from all its tracks' measurements together (decision 21: every
//! disc). Blocking: run it on a low-priority thread.

use std::fs::File;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use ebur128::{EbuR128, Mode};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

/// What the stored values were measured with; a different one means
/// measure again.
pub const ALGORITHM: &str = "ebur128-0.1.11 true-peak ref-18";

/// ReplayGain 2.0's reference loudness.
pub const REFERENCE_LUFS: f64 = -18.0;

/// One track's measurement, kept for the album's.
pub struct Measured {
    state: EbuR128,
    /// Integrated loudness (LUFS); minus infinity for silence.
    pub loudness: f64,
    /// True peak, linear (1.0 = full scale), the loudest channel.
    pub peak: f64,
}

/// Decode a file and measure it.
pub fn measure(path: &Path) -> Result<Measured> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| anyhow!("not a format the measurer reads: {e}"))?;
    let track = format.default_track(TrackType::Audio).context("no audio track")?;
    let params = track.codec_params.as_ref().and_then(|p| p.audio()).context("no audio parameters")?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|e| anyhow!("no decoder for this codec: {e}"))?;
    let track_id = track.id;

    let mut state: Option<EbuR128> = None;
    let mut samples: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            // A truncated tail ends the stream; what came before counts.
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => bail!("reading: {e}"),
        };
        if packet.track_id != track_id {
            continue;
        }
        let buf = match decoder.decode(&packet) {
            Ok(b) => b,
            // A damaged frame is skipped, as players do.
            Err(SymError::DecodeError(_)) => continue,
            Err(e) => bail!("decoding: {e}"),
        };
        let spec = buf.spec();
        let (channels, rate) = (spec.channels().count() as u32, spec.rate());
        let st = match &mut state {
            Some(s) => s,
            None => state.insert(
                EbuR128::new(channels, rate, Mode::I | Mode::TRUE_PEAK | Mode::HISTOGRAM)
                    .map_err(|e| anyhow!("measuring: {e:?}"))?,
            ),
        };
        if st.channels() != channels || st.rate() != rate {
            bail!("the stream changes its channels or sample rate");
        }
        samples.resize(buf.samples_interleaved(), 0.0);
        buf.copy_to_slice_interleaved(&mut samples);
        st.add_frames_f32(&samples).map_err(|e| anyhow!("measuring: {e:?}"))?;
    }
    let state = state.context("no audio decoded")?;
    let loudness = state.loudness_global().map_err(|e| anyhow!("measuring: {e:?}"))?;
    let mut peak = 0.0f64;
    for c in 0..state.channels() {
        peak = peak.max(state.true_peak(c).map_err(|e| anyhow!("measuring: {e:?}"))?);
    }
    Ok(Measured { state, loudness, peak })
}

/// The same through ffmpeg, for a file symphonia cannot read: decoded to
/// 32-bit float at the file's own rate and channels, read from a pipe.
/// Arguments as the transcoder passes them: no shell, `file:` input, a
/// file-only protocol list.
pub fn measure_ffmpeg(ffmpeg: &str, path: &Path, rate: u32, channels: u32) -> Result<Measured> {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    anyhow::ensure!(rate > 0 && (1..=32).contains(&channels), "no sample rate or channel count known");
    let mut child = Command::new(ffmpeg)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-protocol_whitelist", "file,pipe", "-i"])
        .arg(format!("file:{}", path.display()))
        .args(["-map", "0:a:0", "-ac", &channels.to_string(), "-ar", &rate.to_string(), "-f", "f32le", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("running {ffmpeg}"))?;
    let mut out = child.stdout.take().context("ffmpeg output")?;
    let mut state = EbuR128::new(channels, rate, Mode::I | Mode::TRUE_PEAK | Mode::HISTOGRAM)
        .map_err(|e| anyhow!("measuring: {e:?}"))?;
    let frame = 4 * channels as usize;
    let mut buf = vec![0u8; frame * 4096];
    let mut have = 0usize;
    let mut samples: Vec<f32> = Vec::new();
    loop {
        let n = out.read(&mut buf[have..])?;
        if n == 0 {
            break;
        }
        have += n;
        let whole = have / frame * frame;
        samples.clear();
        samples.extend(buf[..whole].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
        state.add_frames_f32(&samples).map_err(|e| anyhow!("measuring: {e:?}"))?;
        buf.copy_within(whole..have, 0);
        have -= whole;
    }
    let status = child.wait()?;
    anyhow::ensure!(status.success(), "ffmpeg could not decode it either");
    let loudness = state.loudness_global().map_err(|e| anyhow!("measuring: {e:?}"))?;
    let mut peak = 0.0f64;
    for c in 0..channels {
        peak = peak.max(state.true_peak(c).map_err(|e| anyhow!("measuring: {e:?}"))?);
    }
    Ok(Measured { state, loudness, peak })
}

/// Gain for a loudness: none for silence (nothing to bring up to level).
pub fn gain(loudness: f64) -> Option<f64> {
    loudness.is_finite().then_some(REFERENCE_LUFS - loudness)
}

/// The album's loudness over every measured track, and its peak.
pub fn album(tracks: &[&Measured]) -> Result<(f64, f64)> {
    let loudness = EbuR128::loudness_global_multiple(tracks.iter().map(|m| &m.state))
        .map_err(|e| anyhow!("measuring the album: {e:?}"))?;
    let peak = tracks.iter().map(|m| m.peak).fold(0.0, f64::max);
    Ok((loudness, peak))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gains() {
        assert_eq!(gain(-23.0), Some(5.0));
        assert_eq!(gain(-9.5), Some(-8.5));
        assert_eq!(gain(f64::NEG_INFINITY), None);
    }
}
