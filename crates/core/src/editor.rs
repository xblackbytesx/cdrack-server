//! The editor's pure parts (phase 2 step 3): how fields are labeled, shown
//! and typed, the value a selection shares, the helpers' rules, and what a
//! change does to albums.

use std::collections::{BTreeMap, BTreeSet};

use crate::album::Album;
use crate::model::Track;
use crate::normalize::title_from_file_name;
use crate::overlay::{Field, Kind, Overlay, OverlayError, Value, value_of};

/// What the form calls a field.
pub fn label(f: Field) -> &'static str {
    match f {
        Field::Title => "Title",
        Field::Artists => "Artists",
        Field::Album => "Album",
        Field::AlbumArtists => "Album artists",
        Field::TrackNumber => "Track number",
        Field::TrackTotal => "Track total",
        Field::DiscNumber => "Disc number",
        Field::DiscTotal => "Disc total",
        Field::DiscSubtitle => "Disc subtitle",
        Field::Date => "Date",
        Field::OriginalDate => "Original date",
        Field::Genres => "Genres",
        Field::Compilation => "Compilation",
        Field::SortTitle => "Sort title",
        Field::SortArtist => "Sort artist",
        Field::SortAlbum => "Sort album",
        Field::SortAlbumArtist => "Sort album artist",
        Field::Cover => "Cover",
        Field::ArtistIds => "MusicBrainz artist ids",
        Field::AlbumArtistIds => "MusicBrainz album artist ids",
    }
}

/// Lists are typed and shown with this between entries (artists may hold
/// commas and slashes, `AC/DC`; genres were split on `;` already).
pub const LIST_SEPARATOR: &str = "; ";

/// A value as the form shows it.
pub fn show(v: &Value) -> String {
    match v {
        Value::Text(s) => s.clone(),
        Value::List(l) => l.join(LIST_SEPARATOR),
        Value::Number(n) => n.to_string(),
        Value::Flag(true) => "yes".into(),
        Value::Flag(false) => "no".into(),
    }
}

/// What the owner typed, as a value for the field (checked). Empty input is
/// an error: clearing is its own explicit choice.
pub fn parse(field: Field, input: &str) -> Result<Value, OverlayError> {
    let input = input.trim();
    let v = match field.kind() {
        Kind::Text => Value::Text(input.into()),
        Kind::List => Value::List(input.split(';').map(str::to_string).collect()),
        Kind::Number => match input.parse::<u32>() {
            Ok(n) => Value::Number(n),
            Err(_) if input.is_empty() => return Err(OverlayError::Empty(field.name())),
            Err(_) => return Err(OverlayError::WrongKind { field: field.name(), expected: "a number" }),
        },
        Kind::Flag => match input.to_ascii_lowercase().as_str() {
            "yes" | "true" | "1" => Value::Flag(true),
            "no" | "false" | "0" => Value::Flag(false),
            _ => return Err(OverlayError::WrongKind { field: field.name(), expected: "yes or no" }),
        },
    };
    v.checked(field)
}

/// What a selection has in a field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shared {
    /// Every track has this (`None`: every track has it empty).
    Same(Option<Value>),
    Several,
}

pub fn shared<'a>(tracks: impl IntoIterator<Item = &'a Track>, field: Field) -> Shared {
    let mut it = tracks.into_iter().map(|t| value_of(t, field));
    let Some(first) = it.next() else { return Shared::Same(None) };
    if it.all(|v| v == first) { Shared::Same(first) } else { Shared::Several }
}

/// Fill titles from file names: a title for a track whose file has no
/// title tag and whose overlay does not set one (41 in the owner's report).
pub fn title_from_file(file: &Track, overlay: &Overlay, path: &str) -> Option<Value> {
    if file.title.is_some() || overlay.get(Field::Title).is_some() {
        return None;
    }
    title_from_file_name(path).map(Value::Text)
}

/// Copy the album artist from the track artist: for a track without album
/// artists, its artists.
pub fn album_artists_from_artists(t: &Track) -> Option<Value> {
    (t.album_artists.is_empty() && !t.artists.is_empty()).then(|| Value::List(t.artists.clone()))
}

/// Number tracks by their order: the discs of the selection in play
/// order; each disc counts from 1.
pub fn numbers_by_order(discs: &[u32]) -> Vec<u32> {
    let mut next: BTreeMap<u32, u32> = BTreeMap::new();
    discs
        .iter()
        .map(|d| {
            let n = next.entry(*d).or_insert(0);
            *n += 1;
            *n
        })
        .collect()
}

/// What a change does to albums, for the review page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Several albums become one.
    Merge {
        title: Option<String>,
        from: usize,
        tracks: usize,
    },
    /// One album becomes several.
    Split {
        title: Option<String>,
        into: usize,
    },
    Retitled {
        from: Option<String>,
        to: Option<String>,
    },
    DiscsAppear {
        title: Option<String>,
        discs: Vec<u32>,
    },
    DiscsGo {
        title: Option<String>,
        discs: Vec<u32>,
    },
}

fn quoted(t: &Option<String>) -> String {
    match t {
        Some(t) => format!("“{t}”"),
        None => "An untitled album".into(),
    }
}

fn numbers(d: &[u32]) -> String {
    let s: Vec<String> = d.iter().map(u32::to_string).collect();
    s.join(", ")
}

impl Effect {
    pub fn describe(&self) -> String {
        match self {
            Effect::Merge { title, from, tracks } => {
                format!("{from} albums become one: {} with {tracks} tracks", quoted(title))
            }
            Effect::Split { title, into } => format!("{} splits into {into} albums", quoted(title)),
            Effect::Retitled { from, to } => format!("{} becomes {}", quoted(from), quoted(to)),
            Effect::DiscsAppear { title, discs } => {
                let s = if discs.len() == 1 { "disc" } else { "discs" };
                format!("{}: {s} {} appear{}", quoted(title), numbers(discs), if discs.len() == 1 { "s" } else { "" })
            }
            Effect::DiscsGo { title, discs } => {
                let s = if discs.len() == 1 { "disc" } else { "discs" };
                format!("{}: {s} {} go{}", quoted(title), numbers(discs), if discs.len() == 1 { "es" } else { "" })
            }
        }
    }
}

/// The album each input track lands in.
fn album_of(albums: &[Album], n: usize) -> Vec<Option<usize>> {
    let mut of = vec![None; n];
    for (a, album) in albums.iter().enumerate() {
        for d in &album.discs {
            for &i in &d.tracks {
                if i < n {
                    of[i] = Some(a);
                }
            }
        }
    }
    of
}

fn discs(a: &Album) -> BTreeSet<u32> {
    a.discs.iter().map(|d| d.number).collect()
}

/// Compare the grouping of the same `n` tracks before and after a change
/// (`old` and `new` from `album::group` over the same input order), for
/// the albums the `changed` tracks were in or land in.
pub fn effects(old: &[Album], new: &[Album], n: usize, changed: &[usize]) -> Vec<Effect> {
    let (old_of, new_of) = (album_of(old, n), album_of(new, n));
    let mut targets: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    let mut sources: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    for i in 0..n {
        if let (Some(a), Some(b)) = (old_of[i], new_of[i]) {
            targets.entry(a).or_default().insert(b);
            sources.entry(b).or_default().insert(a);
        }
    }
    let touched_old: BTreeSet<usize> = changed.iter().filter_map(|&i| old_of.get(i).copied().flatten()).collect();
    let touched_new: BTreeSet<usize> = changed.iter().filter_map(|&i| new_of.get(i).copied().flatten()).collect();
    let mut out = Vec::new();
    for &a in &touched_old {
        let into = targets.get(&a).map_or(0, BTreeSet::len);
        if into > 1 {
            out.push(Effect::Split { title: old[a].title.clone(), into });
        }
    }
    for &b in &touched_new {
        let from = sources.get(&b).map_or(0, BTreeSet::len);
        if from > 1 {
            let tracks = new[b].discs.iter().map(|d| d.tracks.len()).sum();
            out.push(Effect::Merge { title: new[b].title.clone(), from, tracks });
            continue;
        }
        let Some(&a) = sources.get(&b).and_then(|s| s.iter().next()) else { continue };
        if targets.get(&a).map_or(0, BTreeSet::len) != 1 {
            continue;
        }
        let (was, now) = (&old[a], &new[b]);
        if was.title != now.title {
            out.push(Effect::Retitled { from: was.title.clone(), to: now.title.clone() });
        }
        let (dw, dn) = (discs(was), discs(now));
        let appear: Vec<u32> = dn.difference(&dw).copied().collect();
        let gone: Vec<u32> = dw.difference(&dn).copied().collect();
        if !appear.is_empty() {
            out.push(Effect::DiscsAppear { title: now.title.clone(), discs: appear });
        }
        if !gone.is_empty() {
            out.push(Effect::DiscsGo { title: now.title.clone(), discs: gone });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::album::{Placed, group};
    use crate::tags::{TagBag, TagFormat};

    fn t(title: &str, album: &str, n: &str, disc: &str) -> Track {
        Track::from_tags(&[TagBag::new(TagFormat::Vorbis)
            .with("TITLE", title)
            .with("ARTIST", "A")
            .with("ALBUMARTIST", "A")
            .with("ALBUM", album)
            .with("TRACKNUMBER", n)
            .with("DISCNUMBER", disc)])
    }

    #[test]
    fn typing_and_showing_values() {
        assert_eq!(parse(Field::Artists, " A ; AC/DC;A "), Ok(Value::List(vec!["A".into(), "AC/DC".into()])));
        assert_eq!(show(&Value::List(vec!["A".into(), "B".into()])), "A; B");
        assert_eq!(parse(Field::TrackNumber, "07"), Ok(Value::Number(7)));
        assert!(parse(Field::TrackNumber, "seven").is_err());
        assert!(parse(Field::TrackNumber, "0").is_err());
        assert!(parse(Field::Title, "   ").is_err(), "empty is not a clear");
        assert_eq!(parse(Field::Compilation, "Yes"), Ok(Value::Flag(true)));
        assert_eq!(label(Field::SortAlbumArtist), "Sort album artist");
    }

    #[test]
    fn shared_values() {
        let a = [t("One", "Rec", "1", "1"), t("Two", "Rec", "2", "1")];
        assert_eq!(shared(&a, Field::Album), Shared::Same(Some(Value::Text("Rec".into()))));
        assert_eq!(shared(&a, Field::Title), Shared::Several);
        assert_eq!(shared(&a, Field::DiscSubtitle), Shared::Same(None));
    }

    #[test]
    fn helpers() {
        assert_eq!(numbers_by_order(&[1, 1, 2, 1, 2]), [1, 2, 1, 3, 2]);
        let bare = Track::from_tags(&[TagBag::new(TagFormat::Vorbis).with("ARTIST", "X")]);
        assert_eq!(
            title_from_file(&bare, &Overlay::default(), "A/Rec/03 - Song.flac"),
            Some(Value::Text("Song".into()))
        );
        let mut o = Overlay::default();
        o.clear(Field::Title);
        assert_eq!(title_from_file(&bare, &o, "A/03 - Song.flac"), None, "the owner decided already");
        assert_eq!(album_artists_from_artists(&bare), Some(Value::List(vec!["X".into()])));
        assert_eq!(album_artists_from_artists(&t("a", "b", "1", "1")), None);
    }

    #[test]
    fn album_effects() {
        let before = [t("1", "Rec", "1", "1"), t("2", "Rec", "2", "1"), t("3", "Live", "1", "2")];
        let paths = ["A/Rec/1.flac", "A/Rec/2.flac", "A/Rec/3.flac"];
        let place = |ts: &[Track]| -> Vec<Album> {
            let p: Vec<Placed> = paths.iter().zip(ts).map(|(path, track)| Placed { path, track }).collect();
            group(&p)
        };
        let old = place(&before);
        assert_eq!(old.len(), 2);

        // Retitle track 3's album: two albums become one, disc 2 joins.
        let mut after = before.clone();
        after[2] = t("3", "Rec", "1", "2");
        let fx = effects(&old, &place(&after), 3, &[2]);
        assert_eq!(fx, [Effect::Merge { title: Some("Rec".into()), from: 2, tracks: 3 }]);
        assert_eq!(fx[0].describe(), "2 albums become one: “Rec” with 3 tracks");

        // Split back out.
        let fx = effects(&place(&after), &old, 3, &[2]);
        assert!(matches!(fx[0], Effect::Split { into: 2, .. }), "{fx:?}");

        // Retitle a whole album; and move a track to disc 3.
        let mut renamed = before.clone();
        renamed[0] = t("1", "Record", "1", "1");
        renamed[1] = t("2", "Record", "2", "3");
        let fx = effects(&old, &place(&renamed), 3, &[0, 1]);
        assert!(fx.contains(&Effect::Retitled { from: Some("Rec".into()), to: Some("Record".into()) }), "{fx:?}");
        assert!(fx.contains(&Effect::DiscsAppear { title: Some("Record".into()), discs: vec![3] }), "{fx:?}");
        assert!(fx.iter().all(|e| !e.describe().is_empty()));
    }
}
