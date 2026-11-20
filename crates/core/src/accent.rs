//! Accent colors from cover art (decision 17), computed once on the server
//! so the web and Android tint identically.
//!
//! The accent is the most prominent colorful color of the cover: colors are
//! bucketed, each bucket scores by how much of the cover it covers and how
//! saturated it is, near-black and near-white count little. The result is
//! then darkened until white text on it reaches 4.5:1 contrast (WCAG AA),
//! so a hero or player tinted with it always keeps its text readable.

/// An sRGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }

    /// WCAG relative luminance.
    pub fn luminance(self) -> f64 {
        let ch = |c: u8| {
            let c = f64::from(c) / 255.0;
            if c <= 0.039_28 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * ch(self.0) + 0.7152 * ch(self.1) + 0.0722 * ch(self.2)
    }

    /// WCAG contrast ratio between two colors.
    pub fn contrast(self, other: Rgb) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    fn hsl(self) -> (f64, f64, f64) {
        let (r, g, b) = (f64::from(self.0) / 255.0, f64::from(self.1) / 255.0, f64::from(self.2) / 255.0);
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let l = (max + min) / 2.0;
        if max == min {
            return (0.0, 0.0, l);
        }
        let d = max - min;
        let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
        let h = if max == r {
            (g - b) / d + if g < b { 6.0 } else { 0.0 }
        } else if max == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
        (h / 6.0, s, l)
    }

    fn from_hsl(h: f64, s: f64, l: f64) -> Rgb {
        if s == 0.0 {
            let v = (l * 255.0).round() as u8;
            return Rgb(v, v, v);
        }
        let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
        let p = 2.0 * l - q;
        let f = |mut t: f64| {
            if t < 0.0 {
                t += 1.0;
            }
            if t > 1.0 {
                t -= 1.0;
            }
            let v = if t < 1.0 / 6.0 {
                p + (q - p) * 6.0 * t
            } else if t < 0.5 {
                q
            } else if t < 2.0 / 3.0 {
                p + (q - p) * (2.0 / 3.0 - t) * 6.0
            } else {
                p
            };
            (v * 255.0).round().clamp(0.0, 255.0) as u8
        };
        Rgb(f(h + 1.0 / 3.0), f(h), f(h - 1.0 / 3.0))
    }
}

/// The color white text sits on in the UI; the accent must keep 4.5:1
/// against it.
const TEXT: Rgb = Rgb(255, 255, 255);
const MIN_CONTRAST: f64 = 4.5;

/// The accent of a cover, from its pixels (RGB triples; the caller
/// downsizes to a few thousand pixels first). None for an empty image.
pub fn accent(pixels: &[[u8; 3]]) -> Option<Rgb> {
    if pixels.is_empty() {
        return None;
    }
    // 4 bits per channel: 4096 buckets, each with its pixel sum.
    let mut buckets = vec![(0u32, [0u64; 3]); 4096];
    for p in pixels {
        let i = (usize::from(p[0] >> 4) << 8) | (usize::from(p[1] >> 4) << 4) | usize::from(p[2] >> 4);
        buckets[i].0 += 1;
        for (sum, v) in buckets[i].1.iter_mut().zip(p) {
            *sum += u64::from(*v);
        }
    }
    let mean = |(n, sum): &(u32, [u64; 3])| {
        let n = u64::from(*n);
        Rgb((sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8)
    };
    let best = buckets
        .iter()
        .filter(|b| b.0 > 0)
        .map(|b| {
            let c = mean(b);
            let (_, s, l) = c.hsl();
            let extreme = if !(0.08..=0.92).contains(&l) { 0.05 } else { 1.0 };
            (f64::from(b.0) * (0.2 + s).powi(2) * extreme, c)
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, c)| c)?;
    Some(readable(best))
}

/// Darken (keeping hue and saturation) until white text reaches the
/// minimum contrast.
pub fn readable(c: Rgb) -> Rgb {
    let (h, s, mut l) = c.hsl();
    let mut out = c;
    while out.contrast(TEXT) < MIN_CONTRAST && l > 0.0 {
        l = (l - 0.02).max(0.0);
        out = Rgb::from_hsl(h, s, l);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(c: [u8; 3], n: usize) -> Vec<[u8; 3]> {
        vec![c; n]
    }

    #[test]
    fn contrast_math() {
        assert!((Rgb(0, 0, 0).contrast(Rgb(255, 255, 255)) - 21.0).abs() < 0.01);
        assert_eq!(Rgb(255, 0, 128).hex(), "#ff0080");
        for c in [Rgb(200, 40, 40), Rgb(10, 200, 90), Rgb(128, 128, 128), Rgb(250, 250, 30)] {
            let (h, s, l) = c.hsl();
            let back = Rgb::from_hsl(h, s, l);
            assert!((i16::from(back.0) - i16::from(c.0)).abs() <= 1, "{c:?} {back:?}");
        }
    }

    #[test]
    fn a_red_cover_gives_a_readable_red() {
        let a = accent(&fill([230, 30, 30], 1000)).unwrap();
        assert!(a.0 > a.1 * 3 && a.0 > a.2 * 3, "{a:?}");
        assert!(a.contrast(TEXT) >= MIN_CONTRAST);
    }

    #[test]
    fn a_small_colorful_logo_beats_a_white_background() {
        let mut px = fill([250, 250, 250], 900);
        px.extend(fill([20, 60, 220], 100));
        let a = accent(&px).unwrap();
        assert!(a.2 > a.0 && a.2 > a.1, "{a:?}");
    }

    #[test]
    fn the_larger_of_two_colors_wins_when_equally_vivid() {
        let mut px = fill([200, 30, 30], 300);
        px.extend(fill([30, 30, 200], 700));
        let a = accent(&px).unwrap();
        assert!(a.2 > a.0, "{a:?}");
    }

    #[test]
    fn grey_and_light_covers_still_get_a_readable_accent() {
        for c in [[128, 128, 128], [255, 255, 255], [0, 0, 0], [250, 240, 60]] {
            let a = accent(&fill(c, 50)).unwrap();
            assert!(a.contrast(TEXT) >= MIN_CONTRAST, "{c:?} -> {a:?}");
        }
        assert_eq!(accent(&[]), None);
    }
}
