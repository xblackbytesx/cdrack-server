//! Normalization for comparing, grouping and sorting. Never used to change
//! what is shown or written: display values stay as tagged.

use unicode_normalization::UnicodeNormalization as _;
use unicode_normalization::char::is_combining_mark;

/// The comparison form of a name or title: compatibility-decomposed,
/// accents dropped, lowercased, typographic quotes and dashes made plain,
/// whitespace collapsed. `Beyoncé` and `beyonce` fold alike; `AC/DC` keeps
/// its slash.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.nfkd().filter(|c| !is_combining_mark(*c)) {
        let c = match c {
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{2032}' | '`' | '\u{00B4}' => '\'',
            '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{2033}' => '"',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{2026}' => {
                out.push_str("...");
                space = false;
                continue;
            }
            c => c,
        };
        if c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// A title from a file name: the stem without a leading track number
/// (`01 - Song.flac`, `1-03. Song.mp3`, `07_Song.flac` -> `Song`). A name
/// that is only a number stays as it is.
pub fn title_from_file_name(path: &str) -> Option<String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s).trim();
    let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
    let mut rest = stem;
    let d = digits(rest);
    if (1..=3).contains(&d) {
        rest = &rest[d..];
        // A disc-track form: 1-03
        if let Some(after) = rest.strip_prefix('-')
            && (1..=3).contains(&digits(after))
        {
            rest = &after[digits(after)..];
        }
        let trimmed = rest.trim_start_matches([' ', '.', '-', '_', ')']);
        // Only a separator after the number makes it a track number ("1999"
        // stays). "99 Luftballons" reads as track 99: in a file name without
        // a title tag, that is the usual meaning.
        rest = if trimmed.len() < rest.len() && !trimmed.is_empty() && rest.starts_with([' ', '.', '-', '_', ')']) {
            trimmed
        } else {
            stem
        };
    }
    let title = rest.trim();
    (!title.is_empty()).then(|| title.to_string())
}

/// A sort key: the sort tag when the file has one, else the folded name
/// with a leading article dropped (`The Beatles` sorts under b). Which
/// articles count is the caller's (a setting later); `DEFAULT_ARTICLES` is
/// English.
pub fn sort_key(name: &str, sort_tag: Option<&str>, articles: &[&str]) -> String {
    if let Some(tag) = sort_tag.filter(|t| !t.trim().is_empty()) {
        return fold(tag);
    }
    let folded = fold(name);
    for a in articles {
        if let Some(rest) = folded.strip_prefix(a).and_then(|r| r.strip_prefix(' '))
            && !rest.is_empty()
        {
            return rest.to_string();
        }
    }
    folded
}

pub const DEFAULT_ARTICLES: &[&str] = &["the", "a", "an"];

/// `3`, `03`, `3/12`, ` 3 / 12 ` -> (Some(3), Some(12)). Anything that is
/// not a plain number (vinyl sides like `A1`) gives None for that part; the
/// raw value stays in the tag bag.
pub fn parse_position(s: &str) -> (Option<u32>, Option<u32>) {
    let (n, total) = match s.split_once('/') {
        Some((n, t)) => (n, Some(t)),
        None => (s, None),
    };
    (number(n), total.and_then(number))
}

/// A positive whole number, leading zeros allowed.
pub fn number(s: &str) -> Option<u32> {
    let s = s.trim();
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok().filter(|n| *n > 0)
}

/// The year in a date as tagged: the first run of exactly four digits
/// between 1000 and 2999 (`2003`, `2003-05-12`, `12.05.2003`).
pub fn parse_year(s: &str) -> Option<i32> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() {
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i - start == 4 {
                let y: i32 = s[start..i].parse().ok()?;
                if (1000..3000).contains(&y) {
                    return Some(y);
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

/// `1`, `true`, `yes` (any case) are true; everything else is false.
pub fn parse_bool(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
}

/// A disc marker as people write it in folder names and album titles:
/// `CD1`, `cd 2`, `Disc 02`, `Disk_3`, `Disc 1 of 2`, `CD2 - Live`,
/// `Disc 1: The Early Years`. Returns the number and the subtitle, if any.
pub fn disc_marker(s: &str) -> Option<(u32, Option<String>)> {
    let t = s.trim();
    let lower = t.to_ascii_lowercase();
    let rest = ["disc", "disk", "cd"].iter().find_map(|p| lower.strip_prefix(p))?;
    let offset = t.len() - rest.len();
    let rest = &t[offset..];
    let rest = rest.trim_start_matches([' ', '_', '-', '.', '#']);
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    // One or two digits: "CD1999" is a year, not disc 1999.
    if digits == 0 || digits > 2 {
        return None;
    }
    let n = number(&rest[..digits])?;
    let mut tail = rest[digits..].trim_start();
    // "of 2"
    if let Some(after) =
        tail.strip_prefix("of ").or_else(|| tail.strip_prefix("OF ")).or_else(|| tail.strip_prefix("Of "))
    {
        let d = after.trim_start().bytes().take_while(u8::is_ascii_digit).count();
        if d > 0 {
            tail = after.trim_start()[d..].trim_start();
        }
    }
    if tail.is_empty() {
        return Some((n, None));
    }
    // A subtitle needs a separator, so "CD1999" or "Discography" are not markers.
    let sub = tail.strip_prefix(':').or_else(|| tail.strip_prefix('-')).or_else(|| {
        let inner = tail.strip_prefix('(').and_then(|x| x.strip_suffix(')'));
        inner.or_else(|| tail.strip_prefix('[').and_then(|x| x.strip_suffix(']')))
    })?;
    let sub = sub.trim();
    Some((n, (!sub.is_empty()).then(|| sub.to_string())))
}

/// An album title with a trailing disc marker removed:
/// `Album (Disc 1)`, `Album [CD 2]`, `Album - CD1`, `Album CD2` ->
/// (`Album`, Some(n)). Titles without one come back unchanged.
pub fn strip_disc_suffix(title: &str) -> (&str, Option<u32>) {
    let t = title.trim_end();
    for (open, close) in [('(', ')'), ('[', ']')] {
        if let Some(body) = t.strip_suffix(close)
            && let Some(at) = body.rfind(open)
            && let Some((n, _)) = disc_marker(&body[at + 1..])
        {
            let head = body[..at].trim_end();
            if !head.is_empty() {
                return (head, Some(n));
            }
        }
    }
    // "Album - CD1" or "Album CD1": the marker is the last one or two words.
    let words: Vec<(usize, &str)> = t.match_indices(' ').map(|(i, _)| (i, &t[i + 1..])).collect();
    for (at, tail) in words.iter().rev().take(4) {
        if let Some((n, None)) = disc_marker(tail) {
            let head = t[..*at].trim_end().trim_end_matches(['-', ':', ',']).trim_end();
            if !head.is_empty() {
                return (head, Some(n));
            }
        }
    }
    (t, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding() {
        assert_eq!(fold("  Beyoncé   Knowles "), "beyonce knowles");
        assert_eq!(fold("Don\u{2019}t Stop \u{2014} Live"), "don't stop - live");
        assert_eq!(fold("AC/DC"), "ac/dc");
        assert_eq!(fold("Ｆｕｌｌ"), "full");
        assert_eq!(fold("Wait\u{2026}"), "wait...");
        assert_eq!(fold(""), "");
    }

    #[test]
    fn sort_keys() {
        assert_eq!(sort_key("The Beatles", None, DEFAULT_ARTICLES), "beatles");
        assert_eq!(sort_key("The The", None, DEFAULT_ARTICLES), "the");
        assert_eq!(sort_key("The", None, DEFAULT_ARTICLES), "the");
        assert_eq!(sort_key("Theory", None, DEFAULT_ARTICLES), "theory");
        assert_eq!(sort_key("Prince", Some("Prince"), DEFAULT_ARTICLES), "prince");
        assert_eq!(sort_key("Björk", Some("Bjork"), &[]), "bjork");
        assert_eq!(sort_key("The Beatles", Some("  "), DEFAULT_ARTICLES), "beatles");
    }

    #[test]
    fn positions() {
        assert_eq!(parse_position("3"), (Some(3), None));
        assert_eq!(parse_position("03/12"), (Some(3), Some(12)));
        assert_eq!(parse_position(" 2 / 3 "), (Some(2), Some(3)));
        assert_eq!(parse_position("A1"), (None, None));
        assert_eq!(parse_position("/12"), (None, Some(12)));
        assert_eq!(parse_position("0"), (None, None));
    }

    #[test]
    fn years() {
        assert_eq!(parse_year("2003"), Some(2003));
        assert_eq!(parse_year("2003-05-12"), Some(2003));
        assert_eq!(parse_year("12.05.1999"), Some(1999));
        assert_eq!(parse_year("20031"), None);
        assert_eq!(parse_year("0000"), None);
        assert_eq!(parse_year("unknown"), None);
    }

    #[test]
    fn disc_markers() {
        assert_eq!(disc_marker("CD1"), Some((1, None)));
        assert_eq!(disc_marker("cd 2"), Some((2, None)));
        assert_eq!(disc_marker("Disc 02"), Some((2, None)));
        assert_eq!(disc_marker("Disk_3"), Some((3, None)));
        assert_eq!(disc_marker("Disc 1 of 2"), Some((1, None)));
        assert_eq!(disc_marker("CD2 - Live"), Some((2, Some("Live".into()))));
        assert_eq!(disc_marker("Disc 1: The Early Years"), Some((1, Some("The Early Years".into()))));
        assert_eq!(disc_marker("CD1999"), None);
        assert_eq!(disc_marker("Discography"), None);
        assert_eq!(disc_marker("CD1 extra"), None);
        assert_eq!(disc_marker("Disco 2000"), None);
        assert_eq!(disc_marker("Disc"), None);
        assert_eq!(disc_marker("Disc 0"), None);
    }

    #[test]
    fn titles_from_file_names() {
        let t = |p: &str| title_from_file_name(p);
        assert_eq!(t("A/Rec/01 - Song.flac").as_deref(), Some("Song"));
        assert_eq!(t("1-03. Song Two.mp3").as_deref(), Some("Song Two"));
        assert_eq!(t("07_Song.flac").as_deref(), Some("Song"));
        assert_eq!(t("Song.flac").as_deref(), Some("Song"));
        assert_eq!(t("99 Luftballons.flac").as_deref(), Some("Luftballons"));
        assert_eq!(t("1999.flac").as_deref(), Some("1999"));
        assert_eq!(t("03.flac").as_deref(), Some("03"));
    }

    #[test]
    fn disc_suffixes() {
        assert_eq!(strip_disc_suffix("Album (Disc 1)"), ("Album", Some(1)));
        assert_eq!(strip_disc_suffix("Album [CD 2]"), ("Album", Some(2)));
        assert_eq!(strip_disc_suffix("Album (Disc 2 of 3)"), ("Album", Some(2)));
        assert_eq!(strip_disc_suffix("Album - CD1"), ("Album", Some(1)));
        assert_eq!(strip_disc_suffix("Album CD2"), ("Album", Some(2)));
        assert_eq!(strip_disc_suffix("Album, Disc 3"), ("Album", Some(3)));
        assert_eq!(strip_disc_suffix("Album (Live)"), ("Album (Live)", None));
        assert_eq!(strip_disc_suffix("CD1"), ("CD1", None));
        assert_eq!(strip_disc_suffix("Disco Inferno"), ("Disco Inferno", None));
        assert_eq!(strip_disc_suffix("Songs (Disc 1: Early)"), ("Songs", Some(1)));
    }
}
