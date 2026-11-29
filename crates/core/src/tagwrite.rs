//! Writing the owner's edits into a file's own tag (phase 2 step 5): which
//! keys each field takes, per format, and what an ID3v2.3 tag cannot hold
//! (decision 23). Pure: the server turns a `Plan` into lofty calls and
//! verifies the result against `expected`.
//!
//! Every field owns a set of keys (the ones `model` reads it from). Writing
//! a field drops all of its keys and sets the primary ones, so the file
//! then reads exactly the new value; any key outside the written fields'
//! sets must come out of the write unchanged.

use crate::model::Track;
use crate::overlay::{Field, Overlay, Value, value_of};

/// The tag a write goes to: the file's own (decision 35).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Vorbis,
    /// ID3v2 of this minor version (3 or 4); a file without one gets 2.4.
    Id3v2(u8),
}

/// What to do to the tag: drop these keys (bag key names, as the probe
/// writes them), then set these keys to these values (several values: one
/// entry each in Vorbis, one NUL-separated frame in ID3v2.4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub drop: Vec<String>,
    pub set: Vec<(String, Vec<String>)>,
    /// Replace the front cover (the overlay's uploaded cover).
    pub cover: Option<String>,
    /// Remove the front cover (the cover field cleared).
    pub drop_cover: bool,
}

/// Why a field cannot be written to this file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub field: Field,
    pub reason: &'static str,
}

fn keys(target: Target, field: Field) -> &'static [&'static str] {
    let v = matches!(target, Target::Vorbis);
    match field {
        Field::Title => {
            if v {
                &["TITLE"]
            } else {
                &["TIT2"]
            }
        }
        Field::Artists => {
            if v {
                &["ARTIST", "ARTISTS"]
            } else {
                &["TPE1", "TXXX:ARTISTS"]
            }
        }
        Field::Album => {
            if v {
                &["ALBUM"]
            } else {
                &["TALB"]
            }
        }
        Field::AlbumArtists => {
            if v {
                &["ALBUMARTIST", "ALBUM ARTIST", "ALBUM_ARTIST", "ALBUMARTISTS"]
            } else {
                &["TPE2", "TXXX:ALBUMARTISTS"]
            }
        }
        Field::TrackNumber | Field::TrackTotal => {
            if v {
                &["TRACKNUMBER", "TRACK", "TRACKTOTAL", "TOTALTRACKS"]
            } else {
                &["TRCK", "TXXX:TRACKTOTAL", "TXXX:TOTALTRACKS"]
            }
        }
        Field::DiscNumber | Field::DiscTotal => {
            if v {
                &["DISCNUMBER", "DISC", "DISCTOTAL", "TOTALDISCS"]
            } else {
                &["TPOS", "TXXX:DISCTOTAL", "TXXX:TOTALDISCS"]
            }
        }
        Field::DiscSubtitle => {
            if v {
                &["DISCSUBTITLE"]
            } else {
                &["TSST", "TXXX:DISCSUBTITLE"]
            }
        }
        Field::Date => {
            if v {
                &["DATE", "YEAR"]
            } else {
                &["TDRC", "TYER", "TDAT"]
            }
        }
        Field::OriginalDate => {
            if v {
                &["ORIGINALDATE", "ORIGINALYEAR"]
            } else {
                &["TDOR", "TORY", "TXXX:ORIGINALDATE", "TXXX:ORIGINALYEAR"]
            }
        }
        Field::Genres => {
            if v {
                &["GENRE"]
            } else {
                &["TCON"]
            }
        }
        Field::Compilation => {
            if v {
                &["COMPILATION"]
            } else {
                &["TCMP", "TXXX:COMPILATION"]
            }
        }
        Field::SortTitle => {
            if v {
                &["TITLESORT"]
            } else {
                &["TSOT", "XSOT"]
            }
        }
        Field::SortArtist => {
            if v {
                &["ARTISTSORT"]
            } else {
                &["TSOP", "XSOP", "TXXX:ARTISTSORT"]
            }
        }
        Field::SortAlbum => {
            if v {
                &["ALBUMSORT"]
            } else {
                &["TSOA", "XSOA"]
            }
        }
        Field::SortAlbumArtist => {
            if v {
                &["ALBUMARTISTSORT"]
            } else {
                &["TSO2", "TXXX:ALBUMARTISTSORT"]
            }
        }
        Field::Cover => &[],
        Field::ArtistIds => {
            if v {
                &["MUSICBRAINZ_ARTISTID"]
            } else {
                &["TXXX:MusicBrainz Artist Id"]
            }
        }
        Field::AlbumArtistIds => {
            if v {
                &["MUSICBRAINZ_ALBUMARTISTID"]
            } else {
                &["TXXX:MusicBrainz Album Artist Id"]
            }
        }
    }
}

/// Whether a tag key holds one of the editable fields (in the Vorbis-style
/// naming APE and ID3v1 bags share, case-insensitive; or ID3v2 frames).
pub fn owns_key(target: Target, key: &str) -> bool {
    Field::ALL.iter().any(|f| {
        keys(target, *f).iter().any(|k| match target {
            Target::Vorbis => k.eq_ignore_ascii_case(key),
            Target::Id3v2(_) => *k == key,
        })
    })
}

/// Every key the written fields own: a write may change these and nothing
/// else in the tag.
pub fn intended_keys(target: Target, fields: &[Field]) -> Vec<String> {
    let mut out: Vec<String> = fields.iter().flat_map(|f| keys(target, *f)).map(|k| k.to_string()).collect();
    out.sort();
    out.dedup();
    out
}

fn is_year(s: &str) -> bool {
    s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit())
}

/// `YYYY-MM-DD` as ID3v2.3's `TYER` and `TDAT` (`DDMM`).
fn v23_date(s: &str) -> Option<(String, Option<String>)> {
    if is_year(s) {
        return Some((s.to_string(), None));
    }
    let b = s.as_bytes();
    let ok = s.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && [0, 1, 2, 3, 5, 6, 8, 9].iter().all(|&i| b[i].is_ascii_digit());
    ok.then(|| (s[..4].to_string(), Some(format!("{}{}", &s[8..10], &s[5..7]))))
}

/// The track the file should read as after the write: its tags now with
/// the written fields laid over them.
pub fn expected(before: &Track, writes: &[(Field, Option<Value>)]) -> Track {
    let mut o = Overlay::default();
    for (f, v) in writes {
        match v {
            Some(v) => {
                let _ = o.set(*f, v.clone());
            }
            None => o.clear(*f),
        }
    }
    o.apply(before.clone())
}

/// What to write for these overlay fields (set, or cleared: `None`), given
/// the file's track now. A field the format version cannot hold is refused
/// with the reason; the others still plan.
pub fn plan(target: Target, before: &Track, writes: &[(Field, Option<Value>)]) -> (Plan, Vec<Refusal>) {
    let after = expected(before, writes);
    let mut plan = Plan::default();
    let mut refused = Vec::new();
    let v23 = target == Target::Id3v2(3);
    let vorbis = target == Target::Vorbis;
    let mut done: Vec<Field> = Vec::new();
    let list = |v: Option<Value>| match v {
        Some(Value::List(l)) => l,
        Some(Value::Text(t)) => vec![t],
        Some(Value::Number(n)) => vec![n.to_string()],
        Some(Value::Flag(true)) => vec!["1".into()],
        _ => Vec::new(),
    };
    for (field, _) in writes {
        let field = *field;
        // Number and total share their keys: written together once.
        let group = match field {
            Field::TrackTotal => Field::TrackNumber,
            Field::DiscTotal => Field::DiscNumber,
            f => f,
        };
        if done.contains(&group) {
            continue;
        }
        done.push(group);
        if field == Field::Cover {
            match &after.cover {
                Some(h) => plan.cover = Some(h.clone()),
                None => plan.drop_cover = true,
            }
            continue;
        }
        let value = value_of(&after, group);
        let mut set: Vec<(String, Vec<String>)> = Vec::new();
        let mut refuse = |reason| refused.push(Refusal { field, reason });
        match group {
            Field::TrackNumber | Field::DiscNumber => {
                let (n, t) = if group == Field::TrackNumber {
                    (after.track_number, after.track_total)
                } else {
                    (after.disc_number, after.disc_total)
                };
                let (num_key, total_key, frame, total_frame) = if group == Field::TrackNumber {
                    ("TRACKNUMBER", "TRACKTOTAL", "TRCK", "TXXX:TRACKTOTAL")
                } else {
                    ("DISCNUMBER", "DISCTOTAL", "TPOS", "TXXX:DISCTOTAL")
                };
                if vorbis {
                    if let Some(n) = n {
                        set.push((num_key.into(), vec![n.to_string()]));
                    }
                    if let Some(t) = t {
                        set.push((total_key.into(), vec![t.to_string()]));
                    }
                } else {
                    match (n, t) {
                        (Some(n), Some(t)) => set.push((frame.into(), vec![format!("{n}/{t}")])),
                        (Some(n), None) => set.push((frame.into(), vec![n.to_string()])),
                        (None, Some(t)) => set.push((total_frame.into(), vec![t.to_string()])),
                        (None, None) => {}
                    }
                }
            }
            Field::ArtistIds | Field::AlbumArtistIds => {
                // As Picard writes them (decision 92): one entry per id in
                // Vorbis, one NUL-separated frame in ID3v2.4, `/`-joined in
                // ID3v2.3 (the model reads all three).
                let values = list(value);
                let key = keys(target, group)[0];
                if !values.is_empty() {
                    if v23 {
                        set.push((key.into(), vec![values.join("/")]));
                    } else {
                        set.push((key.into(), values));
                    }
                }
            }
            Field::Artists | Field::AlbumArtists | Field::Genres => {
                let values = list(value);
                if v23 && values.len() > 1 && group != Field::Genres {
                    refuse("several names need ID3v2.4; this file has ID3v2.3");
                    continue;
                }
                let key = keys(target, group)[0];
                if !values.is_empty() {
                    if v23 && group == Field::Genres {
                        // ID3v2.3 has one TCON string; genres read back split on `;`.
                        set.push((key.into(), vec![values.join("; ")]));
                    } else {
                        set.push((key.into(), values));
                    }
                }
            }
            Field::Date if !vorbis => {
                if let Some(d) = list(value).into_iter().next() {
                    if v23 {
                        match v23_date(&d) {
                            Some((y, dm)) => {
                                set.push(("TYER".into(), vec![y]));
                                if let Some(dm) = dm {
                                    set.push(("TDAT".into(), vec![dm]));
                                }
                            }
                            None => {
                                refuse("ID3v2.3 holds a year or a full date (YYYY-MM-DD) only");
                                continue;
                            }
                        }
                    } else {
                        set.push(("TDRC".into(), vec![d]));
                    }
                }
            }
            Field::OriginalDate if !vorbis => {
                if let Some(d) = list(value).into_iter().next() {
                    let key = match (v23, is_year(&d)) {
                        (false, _) => "TDOR",
                        (true, true) => "TORY",
                        (true, false) => "TXXX:ORIGINALDATE",
                    };
                    set.push((key.into(), vec![d]));
                }
            }
            Field::DiscSubtitle if v23 => {
                if let Some(s) = list(value).into_iter().next() {
                    set.push(("TXXX:DISCSUBTITLE".into(), vec![s]));
                }
            }
            Field::SortTitle | Field::SortArtist | Field::SortAlbum if v23 => {
                let key = match group {
                    Field::SortTitle => "XSOT",
                    Field::SortArtist => "XSOP",
                    _ => "XSOA",
                };
                if let Some(s) = list(value).into_iter().next() {
                    set.push((key.into(), vec![s]));
                }
            }
            Field::Compilation => {
                if after.compilation {
                    set.push((keys(target, group)[0].into(), vec!["1".into()]));
                }
            }
            _ => {
                let values = list(value);
                if !values.is_empty() {
                    set.push((keys(target, group)[0].into(), values));
                }
            }
        }
        plan.drop.extend(keys(target, group).iter().map(|k| k.to_string()));
        plan.set.extend(set);
    }
    plan.drop.sort();
    plan.drop.dedup();
    (plan, refused)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tags::{TagBag, TagFormat};

    fn track() -> Track {
        Track::from_tags(&[TagBag::new(TagFormat::Vorbis)
            .with("TITLE", "One")
            .with("ARTIST", "A")
            .with("TRACKNUMBER", "3/12")
            .with("DATE", "1999")])
    }

    #[test]
    fn vorbis_plans() {
        let (p, r) = plan(
            Target::Vorbis,
            &track(),
            &[
                (Field::Title, Some(Value::Text("Uno".into()))),
                (Field::Artists, Some(Value::List(vec!["A".into(), "B".into()]))),
                (Field::TrackNumber, Some(Value::Number(4))),
                (Field::Date, None),
            ],
        );
        assert!(r.is_empty());
        assert!(p.set.contains(&("TITLE".into(), vec!["Uno".into()])));
        assert!(p.set.contains(&("ARTIST".into(), vec!["A".into(), "B".into()])));
        // The total from `3/12` is kept, now in its own key.
        assert!(p.set.contains(&("TRACKNUMBER".into(), vec!["4".into()])));
        assert!(p.set.contains(&("TRACKTOTAL".into(), vec!["12".into()])));
        assert!(p.drop.contains(&"YEAR".to_string()) && !p.set.iter().any(|(k, _)| k == "DATE"), "cleared");
        assert!(p.drop.contains(&"ARTISTS".to_string()));
    }

    #[test]
    fn id3v23_limits() {
        let t = track();
        let (p, r) = plan(
            Target::Id3v2(3),
            &t,
            &[
                (Field::Artists, Some(Value::List(vec!["A".into(), "B".into()]))),
                (Field::Date, Some(Value::Text("1999-05-01".into()))),
                (Field::DiscSubtitle, Some(Value::Text("Live".into()))),
                (Field::SortArtist, Some(Value::Text("A, The".into()))),
                (Field::Genres, Some(Value::List(vec!["Rock".into(), "Pop".into()]))),
            ],
        );
        assert_eq!(r, [Refusal { field: Field::Artists, reason: "several names need ID3v2.4; this file has ID3v2.3" }]);
        assert!(p.set.contains(&("TYER".into(), vec!["1999".into()])));
        assert!(p.set.contains(&("TDAT".into(), vec!["0105".into()])));
        assert!(p.set.contains(&("TXXX:DISCSUBTITLE".into(), vec!["Live".into()])));
        assert!(p.set.contains(&("XSOP".into(), vec!["A, The".into()])));
        assert!(p.set.contains(&("TCON".into(), vec!["Rock; Pop".into()])));
        let (_, r) = plan(Target::Id3v2(3), &t, &[(Field::Date, Some(Value::Text("1999-05".into())))]);
        assert_eq!(r.len(), 1);
        let (p, r) = plan(Target::Id3v2(4), &t, &[(Field::Artists, Some(Value::List(vec!["A".into(), "B".into()])))]);
        assert!(r.is_empty() && p.set == [("TPE1".to_string(), vec!["A".to_string(), "B".to_string()])]);
    }

    /// MusicBrainz artist ids as Picard writes them (decision 92).
    #[test]
    fn artist_ids() {
        const A: &str = "5b11f4ce-a62d-471e-81fc-a69a8278c7da";
        const B: &str = "65f4f0c5-ef9e-490c-aee3-909e7ae6b2ab";
        let ids = || Some(Value::List(vec![A.to_uppercase(), B.into()]));
        let (p, r) = plan(Target::Vorbis, &track(), &[(Field::ArtistIds, ids())]);
        assert!(r.is_empty());
        assert_eq!(p.set, [("MUSICBRAINZ_ARTISTID".to_string(), vec![A.to_string(), B.to_string()])]);
        let (p, _) = plan(Target::Id3v2(4), &track(), &[(Field::AlbumArtistIds, ids())]);
        assert_eq!(p.set, [("TXXX:MusicBrainz Album Artist Id".to_string(), vec![A.to_string(), B.to_string()])]);
        let (p, r) = plan(Target::Id3v2(3), &track(), &[(Field::ArtistIds, ids())]);
        assert!(r.is_empty(), "ids are not names: ID3v2.3 takes them joined");
        assert_eq!(p.set, [("TXXX:MusicBrainz Artist Id".to_string(), vec![format!("{A}/{B}")])]);
        // What the file then reads, the model's way, is the intent.
        let back = Track::from_tags(&[
            TagBag::new(TagFormat::Id3v2(3)).with("TXXX:MusicBrainz Artist Id", &format!("{A}/{B}"))
        ]);
        assert_eq!(back.mbid.artists, [A, B]);
        assert!(Value::List(vec!["not-an-id".into()]).checked(Field::ArtistIds).is_err());
    }

    #[test]
    fn numbers_and_covers() {
        let (p, _) = plan(Target::Id3v2(4), &track(), &[(Field::TrackTotal, Some(Value::Number(13)))]);
        assert_eq!(p.set, [("TRCK".to_string(), vec!["3/13".to_string()])]);
        let hash = "a".repeat(64);
        let (p, _) = plan(Target::Vorbis, &track(), &[(Field::Cover, Some(Value::Text(hash.clone())))]);
        assert_eq!(p.cover, Some(hash));
        assert!(intended_keys(Target::Vorbis, &[Field::TrackTotal]).contains(&"TOTALTRACKS".to_string()));
    }
}
