//! Leftover tags: every file has one tag of its own (Vorbis comments in a
//! FLAC, ID3v2 in an MP3); anything else (an ID3v2 tag in front of a FLAC,
//! APE and ID3v1 on an MP3) is a leftover. Compared field by field with the
//! own tag through the model, so the report measures what the cleanup in
//! phase 2 step 5 will show.

use crate::identity::Container;
use crate::model::Track;
use crate::overlay::{Field, Value, value_of};
use crate::tags::{TagBag, TagFormat};

/// Whether a bag is the file's own tag.
pub fn is_own(container: Container, format: TagFormat) -> bool {
    matches!(
        (container, format),
        (Container::Flac | Container::Ogg, TagFormat::Vorbis)
            | (Container::Mpeg, TagFormat::Id3v2(_))
            | (Container::Mp4, TagFormat::Mp4)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agreement {
    /// The same value as the own tag (for ID3v1, a 30-character cut of it).
    Agrees,
    /// The own tag lacks the field: the leftover adds it.
    Adds,
    /// Both have it, with different values.
    Conflicts,
}

/// Each field the leftover has, against the own tag (absent: everything the
/// leftover has is an addition).
pub fn compare(own: Option<&TagBag>, leftover: &TagBag) -> Vec<(Field, Agreement)> {
    let mine = own.map(|b| Track::from_tags(std::slice::from_ref(b))).unwrap_or_default();
    let theirs = Track::from_tags(std::slice::from_ref(leftover));
    // A compilation flag that is off is the same as none.
    let present = |v: Option<Value>| v.filter(|v| *v != Value::Flag(false));
    let truncated = leftover.format == TagFormat::Id3v1;
    Field::ALL
        .into_iter()
        .filter_map(|f| {
            let theirs = present(value_of(&theirs, f))?;
            let agreement = match present(value_of(&mine, f)) {
                None => Agreement::Adds,
                Some(mine) if mine == theirs => Agreement::Agrees,
                Some(Value::Text(m)) if truncated && agrees_truncated(&m, &theirs) => Agreement::Agrees,
                Some(_) => Agreement::Conflicts,
            };
            Some((f, agreement))
        })
        .collect()
}

/// ID3v1 holds 30 bytes per text field: a cut of the full value agrees.
fn agrees_truncated(full: &str, cut: &Value) -> bool {
    let Value::Text(cut) = cut else { return false };
    cut.len() >= 28 && full.starts_with(cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vorbis() -> TagBag {
        TagBag::new(TagFormat::Vorbis).with("TITLE", "Song").with("ARTIST", "A").with("ALBUM", "Record")
    }

    #[test]
    fn own_tags_by_container() {
        assert!(is_own(Container::Flac, TagFormat::Vorbis));
        assert!(!is_own(Container::Flac, TagFormat::Id3v2(3)));
        assert!(is_own(Container::Mpeg, TagFormat::Id3v2(4)));
        assert!(!is_own(Container::Mpeg, TagFormat::Ape));
        assert!(!is_own(Container::Mpeg, TagFormat::Id3v1));
    }

    #[test]
    fn agrees_adds_and_conflicts() {
        let id3 = TagBag::new(TagFormat::Id3v2(3))
            .with("TIT2", "Song")
            .with("TPE1", "Other")
            .with("TPE2", "Album Artist")
            .with("TCMP", "0");
        let c = compare(Some(&vorbis()), &id3);
        assert_eq!(
            c,
            [
                (Field::Title, Agreement::Agrees),
                (Field::Artists, Agreement::Conflicts),
                (Field::AlbumArtists, Agreement::Adds),
            ],
            "an off compilation flag counts as absent"
        );
    }

    #[test]
    fn id3v1_cuts_agree_and_no_own_tag_means_everything_adds() {
        let long = "A Title That Is Much Longer Than Thirty Characters";
        let own = TagBag::new(TagFormat::Id3v2(4)).with("TIT2", long);
        let v1 = TagBag::new(TagFormat::Id3v1).with("TITLE", &long[..30]);
        assert_eq!(compare(Some(&own), &v1), [(Field::Title, Agreement::Agrees)]);
        let short_other = TagBag::new(TagFormat::Id3v1).with("TITLE", "Else");
        assert_eq!(compare(Some(&own), &short_other), [(Field::Title, Agreement::Conflicts)]);
        assert_eq!(compare(None, &short_other), [(Field::Title, Agreement::Adds)]);
    }
}
