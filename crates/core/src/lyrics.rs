//! Lyrics (phase 2 step 7): LRC parsing. A line may carry several time
//! tags (`[00:12.30][01:05.00]Chorus`); `[offset:+250]` shifts every tag
//! (positive: earlier, as LRC defines it); other `[key:value]` lines are
//! metadata and dropped. Text without any time tag is plain lyrics.

/// One line: when it starts (milliseconds, synced lyrics only) and its text.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Line {
    pub ms: Option<u32>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Parsed {
    pub synced: bool,
    pub lines: Vec<Line>,
}

/// `mm:ss`, `mm:ss.x`, `mm:ss.xx`, `mm:ss.xxx` (also `mm:ss:xx`).
fn time(tag: &str) -> Option<u32> {
    let (m, rest) = tag.split_once(':')?;
    let m: u32 = m.trim().parse().ok()?;
    let (s, frac) = match rest.split_once(['.', ':']) {
        Some((s, f)) => (s, f),
        None => (rest, ""),
    };
    let s: u32 = s.trim().parse().ok()?;
    if s >= 60 || frac.len() > 3 || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let ms = if frac.is_empty() { 0 } else { frac.parse::<u32>().ok()? * 10u32.pow(3 - frac.len() as u32) };
    Some(m * 60_000 + s * 1000 + ms)
}

pub fn parse(text: &str) -> Parsed {
    let text = text.trim_start_matches('\u{feff}');
    let mut offset: i64 = 0;
    let mut timed: Vec<(u32, String)> = Vec::new();
    let mut plain: Vec<String> = Vec::new();
    for raw in text.lines() {
        let mut rest = raw.trim_end();
        let mut stamps = Vec::new();
        let mut meta = false;
        while let Some(after) = rest.strip_prefix('[') {
            let Some(end) = after.find(']') else { break };
            let tag = &after[..end];
            match time(tag) {
                Some(t) => stamps.push(t),
                None if tag.contains(':') => {
                    if let Some(v) = tag.strip_prefix("offset:") {
                        offset = v.trim().parse().unwrap_or(0);
                    }
                    meta = true;
                }
                None => break,
            }
            rest = &after[end + 1..];
        }
        if !stamps.is_empty() {
            for t in stamps {
                timed.push((t, rest.trim().to_string()));
            }
        } else if !meta {
            plain.push(raw.trim_end().to_string());
        }
    }
    if timed.is_empty() {
        // Plain: trim blank lines at both ends, keep the inner ones.
        while plain.first().is_some_and(|l| l.trim().is_empty()) {
            plain.remove(0);
        }
        while plain.last().is_some_and(|l| l.trim().is_empty()) {
            plain.pop();
        }
        return Parsed { synced: false, lines: plain.into_iter().map(|text| Line { ms: None, text }).collect() };
    }
    timed.sort_by_key(|(t, _)| *t);
    let lines = timed
        .into_iter()
        .map(|(t, text)| Line { ms: Some((i64::from(t) - offset).clamp(0, i64::from(u32::MAX)) as u32), text })
        .collect();
    Parsed { synced: true, lines }
}

/// The line playing at `ms` (the last that started), for synced lyrics.
pub fn current(lines: &[Line], ms: u32) -> Option<usize> {
    let n = lines.partition_point(|l| l.ms.is_some_and(|t| t <= ms));
    n.checked_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synced_lines_sorted_with_repeats_and_offset() {
        let p = parse("[ar:Someone]\n[offset:+500]\n[00:12.30][01:05.00]Chorus\n[00:05.5]Verse one\n\n[00:20]\n");
        assert!(p.synced);
        let got: Vec<(Option<u32>, &str)> = p.lines.iter().map(|l| (l.ms, l.text.as_str())).collect();
        assert_eq!(
            got,
            [(Some(5000), "Verse one"), (Some(11800), "Chorus"), (Some(19500), ""), (Some(64500), "Chorus")]
        );
        assert_eq!(current(&p.lines, 4999), None);
        assert_eq!(current(&p.lines, 12000), Some(1));
        assert_eq!(current(&p.lines, 999_999), Some(3));
    }

    #[test]
    fn plain_lyrics_stay_plain() {
        let p = parse("\n\nFirst line\n\n[not a tag] second\nlast\n\n");
        assert!(!p.synced);
        let text: Vec<&str> = p.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(text, ["First line", "", "[not a tag] second", "last"]);
    }

    #[test]
    fn times() {
        assert_eq!(time("01:02.003"), Some(62_003));
        assert_eq!(time("01:02:50"), Some(62_500));
        assert_eq!(time("1:02"), Some(62_000));
        assert_eq!(time("01:75.00"), None);
        assert_eq!(time("ti:Title"), None);
    }
}
