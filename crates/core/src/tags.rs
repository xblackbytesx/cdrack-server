//! The raw tag bag: what a file's tag says, as read, lossless (decision 23).
//!
//! Nothing here normalizes. Keys keep their case, values keep their text,
//! entries keep their order, repeated keys stay repeated. The reader (the
//! server's scanner, on lofty's format types without implicit conversions)
//! fills one bag per tag block it finds; `model` interprets them.
//!
//! Key conventions per format:
//! - Vorbis comments (FLAC, Ogg) and APEv2: the field name as written
//!   (`ARTIST`, `Album Artist`), one entry per value.
//! - ID3v2 (2.3 and 2.4): the four-character frame id (`TPE1`). ID3v2.4
//!   lists separated by NUL become one entry per value. Frames with a
//!   description carry it in the key: `TXXX:<description>`,
//!   `COMM:<lang>:<description>`, `USLT:<lang>:<description>`,
//!   `SYLT:<lang>:<description>`, `UFID:<owner>`, `WXXX:<description>`.
//!   Binary frames other than pictures appear with an empty value, so a
//!   report can still count them.
//! - ID3v1: the Vorbis names `TITLE`, `ARTIST`, `ALBUM`, `YEAR`, `COMMENT`,
//!   `TRACKNUMBER`, `GENRE` (the genre as its number).
//! - MP4 atoms: the atom name (`©nam`); not interpreted yet (no M4A seen in
//!   the library so far, decision 22).

/// Which kind of tag block a bag came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TagFormat {
    Vorbis,
    /// ID3v2 with its minor version (3 or 4), kept so writes keep it.
    Id3v2(u8),
    Id3v1,
    Ape,
    Mp4,
}

impl TagFormat {
    /// Vorbis, APE and ID3v1 bags share field names; ID3v2 uses frame ids.
    pub fn is_id3v2(self) -> bool {
        matches!(self, TagFormat::Id3v2(_))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub key: String,
    pub value: String,
}

/// An embedded picture, described (the bytes stay in the file; the scanner
/// extracts the one it uses into the cache).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Picture {
    /// The APIC / FLAC picture type (3 = front cover).
    pub kind: u8,
    pub mime: String,
    pub len: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TagBag {
    pub format: TagFormat,
    pub entries: Vec<Entry>,
    pub pictures: Vec<Picture>,
}

impl TagBag {
    pub fn new(format: TagFormat) -> Self {
        Self { format, entries: Vec::new(), pictures: Vec::new() }
    }

    /// The bag without NUL characters, which Postgres refuses in text and
    /// jsonb. ID3v2.4 separates multiple values with NUL (and some taggers
    /// pad with it): each part becomes its own entry under the same key, the
    /// way Vorbis comments hold several values, so `values` reads the same.
    /// A value that was only NULs stays as one empty entry (the tag exists).
    pub fn without_nuls(mut self) -> Self {
        if !self.entries.iter().any(|e| e.key.contains('\0') || e.value.contains('\0'))
            && !self.pictures.iter().any(|p| p.mime.contains('\0'))
        {
            return self;
        }
        let mut entries = Vec::with_capacity(self.entries.len());
        for e in self.entries {
            let key = e.key.replace('\0', "");
            if !e.value.contains('\0') {
                entries.push(Entry { key, value: e.value });
                continue;
            }
            let parts: Vec<&str> = e.value.split('\0').filter(|p| !p.trim().is_empty()).collect();
            if parts.is_empty() {
                entries.push(Entry { key, value: String::new() });
                continue;
            }
            for p in parts {
                entries.push(Entry { key: key.clone(), value: p.to_string() });
            }
        }
        self.entries = entries;
        for p in &mut self.pictures {
            p.mime = p.mime.replace('\0', "");
        }
        self
    }

    /// Builder for tests and readers.
    pub fn with(mut self, key: &str, value: &str) -> Self {
        self.entries.push(Entry { key: key.to_string(), value: value.to_string() });
        self
    }

    /// Every value whose key matches one of `keys`, in bag order. Keys match
    /// ignoring ASCII case; a key ending in `*` matches by prefix
    /// (`USLT:*`). ID3v2.4 NUL-separated lists are split here as well, in
    /// case a reader left them joined. Empty values are skipped.
    pub fn values<'a>(&'a self, keys: &[&str]) -> Vec<&'a str> {
        self.entries
            .iter()
            .filter(|e| keys.iter().any(|k| key_matches(k, &e.key)))
            .flat_map(|e| e.value.split('\0'))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .collect()
    }

    /// The first value for `keys`, if any.
    pub fn first<'a>(&'a self, keys: &[&str]) -> Option<&'a str> {
        self.values(keys).into_iter().next()
    }

    /// Whether any entry matches, even with an empty value.
    pub fn has(&self, keys: &[&str]) -> bool {
        self.entries.iter().any(|e| keys.iter().any(|k| key_matches(k, &e.key)))
    }
}

fn key_matches(pattern: &str, key: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => {
            key.len() >= prefix.len() && key.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
        }
        None => pattern.eq_ignore_ascii_case(key),
    }
}

#[cfg(test)]
mod nul_tests {
    use super::*;

    #[test]
    fn nul_separated_values_become_entries_with_the_same_reading() {
        let raw = TagBag::new(TagFormat::Id3v2(4))
            .with("TPE1", "A\0B")
            .with("TIT2", "Song\0")
            .with("TCON", "\0\0")
            .with("TXXX:x\0", "v");
        let clean = raw.clone().without_nuls();
        assert!(clean.entries.iter().all(|e| !e.key.contains('\0') && !e.value.contains('\0')));
        assert_eq!(clean.values(&["TPE1"]), raw.values(&["TPE1"]));
        assert_eq!(clean.values(&["TPE1"]), vec!["A", "B"]);
        assert_eq!(clean.values(&["TIT2"]), vec!["Song"]);
        assert!(clean.has(&["TCON"]) && clean.values(&["TCON"]).is_empty());
        assert_eq!(clean.values(&["TXXX:x"]), vec!["v"]);
        let plain = TagBag::new(TagFormat::Vorbis).with("TITLE", "x");
        assert_eq!(plain.clone().without_nuls(), plain);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookups_ignore_case_keep_order_and_split_nul_lists() {
        let bag = TagBag::new(TagFormat::Vorbis)
            .with("Artist", "A")
            .with("TITLE", "T")
            .with("ARTIST", "B\0C")
            .with("artist", "  ");
        assert_eq!(bag.values(&["ARTIST"]), ["A", "B", "C"]);
        assert_eq!(bag.first(&["title"]), Some("T"));
        assert!(bag.has(&["ARTIST"]));
        assert!(bag.values(&["ALBUM"]).is_empty());
    }

    #[test]
    fn prefix_keys_match_described_frames() {
        let bag = TagBag::new(TagFormat::Id3v2(4)).with("USLT:eng:", "words").with("TXXX:MusicBrainz Album Id", "x");
        assert_eq!(bag.first(&["USLT:*"]), Some("words"));
        assert_eq!(bag.first(&["TXXX:MUSICBRAINZ ALBUM ID"]), Some("x"));
        assert!(!bag.has(&["USL"]));
    }

    #[test]
    fn prefix_match_never_slices_inside_a_character() {
        let bag = TagBag::new(TagFormat::Vorbis).with("é", "x");
        assert!(!bag.has(&["a*"]));
    }
}
