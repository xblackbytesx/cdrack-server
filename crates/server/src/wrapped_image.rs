//! Wrapped's summary as an image you share yourself (decision 79): the
//! summary card drawn as SVG here and rasterized with resvg, with the
//! fonts embedded (DejaVu Sans, `assets/fonts`, its license beside it; no
//! system fonts, so every server draws it the same). Only the person's own
//! figures, never Together's. Nothing is published: the person downloads
//! it or shares it from the phone.

use std::sync::{Arc, LazyLock};

use cdrack_core::api;
use resvg::{tiny_skia, usvg};

use crate::stats::hours;

pub const WIDTH: u32 = 1080;
pub const HEIGHT: u32 = 1350;

const REGULAR: &[u8] = include_bytes!("../assets/fonts/DejaVuSans.ttf");
const BOLD: &[u8] = include_bytes!("../assets/fonts/DejaVuSans-Bold.ttf");
const FAMILY: &str = "DejaVu Sans";

/// The canvas the accent fades into, and the two text colors on it.
const CANVAS: [u8; 3] = [0x0c, 0x0c, 0x0f];
const TEXT: [u8; 3] = [0xf5, 0xf5, 0xf7];
const MUTED: [u8; 3] = [0xb4, 0xb5, 0xbf];
/// When no album has an accent: the brand coral.
const BRAND: [u8; 3] = [0xe8, 0x60, 0x3c];

static FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut db = usvg::fontdb::Database::new();
    db.load_font_data(REGULAR.to_vec());
    db.load_font_data(BOLD.to_vec());
    db.set_sans_serif_family(FAMILY);
    Arc::new(db)
});

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Control characters are not allowed in XML.
            c if (c as u32) < 0x20 => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// At most `n` characters, the last an ellipsis when cut.
fn fit(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(n - 1).collect::<String>().trim_end().to_string();
        out.push('…');
        out
    }
}

fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn parse_hex(s: &str) -> Option<[u8; 3]> {
    let s = s.strip_prefix('#')?;
    if s.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(s, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

/// WCAG relative luminance.
fn luminance(c: [u8; 3]) -> f64 {
    let ch = |v: u8| {
        let v = v as f64 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * ch(c[0]) + 0.7152 * ch(c[1]) + 0.0722 * ch(c[2])
}

pub fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn mix(a: [u8; 3], b: [u8; 3], t: f64) -> [u8; 3] {
    let m = |x: u8, y: u8| (x as f64 * t + y as f64 * (1.0 - t)).round() as u8;
    [m(a[0], b[0]), m(a[1], b[1]), m(a[2], b[2])]
}

/// The top of the background: the accent mixed into the canvas, as much
/// as keeps both text colors at 4.5:1 or better (the gradient only gets
/// darker below it).
pub fn top_color(accent: Option<&str>) -> [u8; 3] {
    let accent = accent.and_then(parse_hex).unwrap_or(BRAND);
    let mut t: f64 = 0.55;
    loop {
        let c = mix(accent, CANVAS, t);
        if t <= 0.0 || (contrast(TEXT, c) >= 4.5 && contrast(MUTED, c) >= 4.5) {
            return c;
        }
        t -= 0.05;
    }
}

/// The summary card as SVG.
pub fn summary_svg(w: &api::Wrapped) -> String {
    let top = top_color(w.accents.first().map(String::as_str));
    let minutes = crate::stats::thousands(w.totals.ms / 60_000);
    let mut s = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{HEIGHT}" viewBox="0 0 {WIDTH} {HEIGHT}">
<defs><linearGradient id="bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="{top}"/><stop offset="0.75" stop-color="{canvas}"/></linearGradient></defs>
<rect width="{WIDTH}" height="{HEIGHT}" fill="url(#bg)"/>
<g font-family="{FAMILY}">
<text x="80" y="130" font-size="32" font-weight="bold" letter-spacing="5" fill="{muted}">WRAPPED {year}</text>
<text x="80" y="215" font-size="64" font-weight="bold" fill="{text}">{owner}</text>
<text x="72" y="425" font-size="200" font-weight="bold" fill="{text}">{minutes}</text>
<text x="80" y="510" font-size="42" fill="{muted}">minutes of music</text>
"#,
        top = hex(top),
        canvas = hex(CANVAS),
        muted = hex(MUTED),
        text = hex(TEXT),
        year = w.year,
        owner = escape(&fit(&format!("{}'s {}", w.owner, w.year), 26)),
    );
    // Two columns: top artists and top songs.
    for (x, title, names) in [
        (80, "Top artists", w.top_artists.iter().map(|a| a.name.clone()).collect::<Vec<_>>()),
        (570, "Top songs", w.top_songs.iter().map(|t| t.title.clone()).collect::<Vec<_>>()),
    ] {
        if names.is_empty() {
            continue;
        }
        s.push_str(&format!(
            r#"<text x="{x}" y="610" font-size="30" font-weight="bold" fill="{}">{title}</text>"#,
            hex(MUTED)
        ));
        for (i, name) in names.iter().take(5).enumerate() {
            let y = 675 + i as i32 * 62;
            s.push_str(&format!(
                r#"<text x="{x}" y="{y}" font-size="34" fill="{}">{}</text><text x="{}" y="{y}" font-size="34" font-weight="bold" fill="{}">{}</text>"#,
                hex(MUTED),
                i + 1,
                x + 40,
                hex(TEXT),
                escape(&fit(name, 20)),
            ));
        }
    }
    let mut facts = vec![
        format!("{} listens", crate::stats::thousands(w.totals.listens)),
        format!("{} days", crate::stats::thousands(w.totals.days)),
        hours(w.totals.ms),
    ];
    if let Some(g) = w.genres.first() {
        facts.push(fit(&g.name, 18));
    }
    s.push_str(&format!(
        r#"<text x="80" y="1075" font-size="34" fill="{}">{}</text>"#,
        hex(MUTED),
        escape(&facts.join("  ·  "))
    ));
    s.push_str(&format!(
        r#"<text x="80" y="1260" font-size="38" font-weight="bold" fill="{}">CDRack</text></g></svg>"#,
        hex(TEXT)
    ));
    s
}

/// The summary card as a PNG of [`WIDTH`] by [`HEIGHT`].
pub fn summary_png(w: &api::Wrapped) -> Result<Vec<u8>, String> {
    let svg = summary_svg(w);
    let opt = usvg::Options { fontdb: FONTS.clone(), font_family: FAMILY.to_string(), ..Default::default() };
    let tree = usvg::Tree::from_str(&svg, &opt).map_err(|e| e.to_string())?;
    let mut pixmap = tiny_skia::Pixmap::new(WIDTH, HEIGHT).ok_or("no pixmap")?;
    resvg::render(&tree, tiny_skia::Transform::identity(), &mut pixmap.as_mut());
    pixmap.encode_png().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_escaped_and_cut_to_fit() {
        assert_eq!(escape("Tom & Jerry <live> \"x\""), "Tom &amp; Jerry &lt;live&gt; &quot;x&quot;");
        assert_eq!(fit("Short", 20), "Short");
        assert_eq!(fit("A very long song title indeed", 12), "A very long…");
        assert_eq!(fit("Ünïcödé çhàrs ārē cōuntēd", 7), "Ünïcöd…");
    }

    #[test]
    fn the_background_keeps_the_text_readable() {
        // A bright yellow, a white, a mid gray, a dark blue, none at all.
        for accent in [Some("#ffee00"), Some("#ffffff"), Some("#808080"), Some("#102040"), None, Some("nonsense")] {
            let c = top_color(accent);
            assert!(contrast(TEXT, c) >= 4.5, "{accent:?}: {}", contrast(TEXT, c));
            assert!(contrast(MUTED, c) >= 4.5, "{accent:?}: {}", contrast(MUTED, c));
        }
        // A dark accent keeps most of its color.
        assert_ne!(top_color(Some("#102040")), CANVAS);
    }
}
