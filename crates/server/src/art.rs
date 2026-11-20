//! Cover art: thumbnails in the cache dir and the accent color (decisions
//! 4 and 17). Covers are content-addressed by the SHA-256 of the source
//! image, so the same picture on many tracks or albums is stored once.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use cdrack_core::accent;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ImageReader, Limits};
use sha2::{Digest, Sha256};

/// Longest edge of each thumbnail: grid, album page, now playing.
pub const SIZES: [u32; 3] = [256, 512, 1024];

/// Source images larger than this are refused (a broken or hostile file).
pub const MAX_SOURCE_BYTES: usize = 50 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cover {
    pub hash: String,
    pub width: u32,
    pub height: u32,
    pub accent: String,
}

pub fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// `<cache>/art/<first two hex>/<hash>-<size>.jpg`
pub fn thumb_path(cache_dir: &Path, hash: &str, size: u32) -> PathBuf {
    cache_dir.join("art").join(&hash[..2]).join(format!("{hash}-{size}.jpg"))
}

/// Decode a cover, write its thumbnails (unless they exist) and compute
/// its accent.
pub fn make(cache_dir: &Path, bytes: &[u8]) -> Result<Cover> {
    anyhow::ensure!(bytes.len() <= MAX_SOURCE_BYTES, "cover image larger than {MAX_SOURCE_BYTES} bytes");
    let hash = hash(bytes);
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().context("reading cover")?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(12_000);
    limits.max_image_height = Some(12_000);
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().context("decoding cover")?;
    let (width, height) = (img.width(), img.height());

    for size in SIZES {
        let path = thumb_path(cache_dir, &hash, size);
        if path.exists() {
            continue;
        }
        let thumb = if width.max(height) > size { img.resize(size, size, FilterType::Lanczos3) } else { img.clone() };
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 85).encode_image(&thumb.to_rgb8()).context("encoding thumbnail")?;
        std::fs::create_dir_all(path.parent().expect("art dir"))?;
        // Write then rename: a reader never sees half a thumbnail.
        let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
        std::fs::write(&tmp, &out)?;
        std::fs::rename(&tmp, &path)?;
    }

    let small = img.resize(64, 64, FilterType::Triangle).to_rgb8();
    let pixels: Vec<[u8; 3]> = small.pixels().map(|p| p.0).collect();
    let accent = accent::accent(&pixels).map(accent::Rgb::hex).context("empty cover")?;
    Ok(Cover { hash, width, height, accent })
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn jpeg(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb(rgb));
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 90).encode_image(&img).unwrap();
        out
    }

    #[test]
    fn thumbnails_and_accent() {
        let dir = std::env::temp_dir().join(format!("cdrack-art-{}", uuid::Uuid::new_v4().simple()));
        let bytes = jpeg(800, 600, [200, 30, 40]);
        let c = make(&dir, &bytes).unwrap();
        assert_eq!((c.width, c.height), (800, 600));
        assert!(c.accent.starts_with('#') && c.accent.len() == 7);
        for size in SIZES {
            let t = image::open(thumb_path(&dir, &c.hash, size)).unwrap();
            assert_eq!(t.width().max(t.height()), size.min(800), "never upscaled");
        }
        // Same bytes: same hash, nothing rewritten.
        assert_eq!(make(&dir, &bytes).unwrap(), c);
        assert!(make(&dir, b"not an image").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
