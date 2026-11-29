//! The owner's edits (decision 7, refined in phase 2): a field-level overlay
//! on a track's file tags. Each field is either not overridden, set to a
//! value, or cleared (an explicit empty that hides the file's value).
//! `effective` is the one place a catalog track is built.

use std::collections::BTreeMap;

use crate::model::Track;
use crate::normalize::parse_year;
use crate::tags::TagBag;

/// The fields an owner can edit. Stored by their snake_case name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Title,
    Artists,
    Album,
    AlbumArtists,
    TrackNumber,
    TrackTotal,
    DiscNumber,
    DiscTotal,
    DiscSubtitle,
    Date,
    OriginalDate,
    Genres,
    Compilation,
    SortTitle,
    SortArtist,
    SortAlbum,
    SortAlbumArtist,
    /// An uploaded cover for the track's album, by the image's SHA-256.
    Cover,
    /// MusicBrainz artist ids, in the order of the artists (phase 6).
    ArtistIds,
    /// MusicBrainz album artist ids, in the order of the album artists.
    AlbumArtistIds,
}

/// The kind of value a field holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    List,
    Number,
    Flag,
}

impl Field {
    pub const ALL: [Field; 20] = [
        Field::Title,
        Field::Artists,
        Field::Album,
        Field::AlbumArtists,
        Field::TrackNumber,
        Field::TrackTotal,
        Field::DiscNumber,
        Field::DiscTotal,
        Field::DiscSubtitle,
        Field::Date,
        Field::OriginalDate,
        Field::Genres,
        Field::Compilation,
        Field::SortTitle,
        Field::SortArtist,
        Field::SortAlbum,
        Field::SortAlbumArtist,
        Field::Cover,
        Field::ArtistIds,
        Field::AlbumArtistIds,
    ];

    pub fn kind(self) -> Kind {
        match self {
            Field::Artists | Field::AlbumArtists | Field::Genres | Field::ArtistIds | Field::AlbumArtistIds => {
                Kind::List
            }
            Field::TrackNumber | Field::TrackTotal | Field::DiscNumber | Field::DiscTotal => Kind::Number,
            Field::Compilation => Kind::Flag,
            _ => Kind::Text,
        }
    }

    /// The stored name (`album_artists`).
    pub fn name(self) -> &'static str {
        match self {
            Field::Title => "title",
            Field::Artists => "artists",
            Field::Album => "album",
            Field::AlbumArtists => "album_artists",
            Field::TrackNumber => "track_number",
            Field::TrackTotal => "track_total",
            Field::DiscNumber => "disc_number",
            Field::DiscTotal => "disc_total",
            Field::DiscSubtitle => "disc_subtitle",
            Field::Date => "date",
            Field::OriginalDate => "original_date",
            Field::Genres => "genres",
            Field::Compilation => "compilation",
            Field::SortTitle => "sort_title",
            Field::SortArtist => "sort_artist",
            Field::SortAlbum => "sort_album",
            Field::SortAlbumArtist => "sort_album_artist",
            Field::Cover => "cover",
            Field::ArtistIds => "artist_ids",
            Field::AlbumArtistIds => "album_artist_ids",
        }
    }

    pub fn from_name(name: &str) -> Option<Field> {
        Field::ALL.into_iter().find(|f| f.name() == name)
    }
}

/// A set value. Serialized untagged: a string, a list of strings, a number
/// or a boolean, so the stored JSON reads naturally.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum Value {
    Text(String),
    List(Vec<String>),
    Number(u32),
    Flag(bool),
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum OverlayError {
    #[error("{field} takes {expected}")]
    WrongKind { field: &'static str, expected: &'static str },
    #[error("{0} cannot be empty; clear it instead")]
    Empty(&'static str),
    #[error("{0} starts at 1")]
    Zero(&'static str),
}

impl Value {
    /// The value checked against the field: the right kind, no empty text
    /// or list (that is a clear), no zero numbers. Text and list entries are
    /// trimmed; repeated list entries are dropped.
    pub fn checked(self, field: Field) -> Result<Value, OverlayError> {
        let name = field.name();
        let expected = match field.kind() {
            Kind::Text => "text",
            Kind::List => "a list",
            Kind::Number => "a number",
            Kind::Flag => "yes or no",
        };
        match (field.kind(), self) {
            (Kind::Text, Value::Text(s)) if field == Field::Cover => {
                let ok = s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
                if ok {
                    Ok(Value::Text(s))
                } else {
                    Err(OverlayError::WrongKind { field: name, expected: "an uploaded cover" })
                }
            }
            (Kind::Text, Value::Text(s)) => {
                let s = s.trim();
                if s.is_empty() { Err(OverlayError::Empty(name)) } else { Ok(Value::Text(s.to_string())) }
            }
            (Kind::List, Value::List(items)) => {
                let ids = matches!(field, Field::ArtistIds | Field::AlbumArtistIds);
                let mut out: Vec<String> = Vec::new();
                for i in items {
                    let lower = i.trim().to_ascii_lowercase();
                    let i = if ids { lower.as_str() } else { i.trim() };
                    if ids && !crate::model::is_uuid(i) {
                        return Err(OverlayError::WrongKind { field: name, expected: "MusicBrainz ids" });
                    }
                    if !i.is_empty() && !out.iter().any(|x| x == i) {
                        out.push(i.to_string());
                    }
                }
                if out.is_empty() { Err(OverlayError::Empty(name)) } else { Ok(Value::List(out)) }
            }
            (Kind::Number, Value::Number(0)) => Err(OverlayError::Zero(name)),
            (Kind::Number, v @ Value::Number(_)) | (Kind::Flag, v @ Value::Flag(_)) => Ok(v),
            _ => Err(OverlayError::WrongKind { field: name, expected }),
        }
    }
}

/// One track's edits: absent = not overridden, `None` = cleared.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overlay {
    fields: BTreeMap<Field, Option<Value>>,
}

impl Overlay {
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// Set a field; the value is checked (`Value::checked`).
    pub fn set(&mut self, field: Field, value: Value) -> Result<(), OverlayError> {
        self.fields.insert(field, Some(value.checked(field)?));
        Ok(())
    }

    /// Hide the file's value.
    pub fn clear(&mut self, field: Field) {
        self.fields.insert(field, None);
    }

    /// Back to the file's value.
    pub fn unset(&mut self, field: Field) {
        self.fields.remove(&field);
    }

    pub fn get(&self, field: Field) -> Option<&Option<Value>> {
        self.fields.get(&field)
    }

    pub fn iter(&self) -> impl Iterator<Item = (Field, &Option<Value>)> {
        self.fields.iter().map(|(f, v)| (*f, v))
    }

    /// Rebuild from stored rows (field name, value or null). Rows that do not
    /// parse or check are skipped and returned, so the caller can log them;
    /// a bad row never hides the rest.
    pub fn from_rows<'a>(
        rows: impl IntoIterator<Item = (&'a str, Option<&'a serde_json::Value>)>,
    ) -> (Overlay, Vec<String>) {
        let mut o = Overlay::default();
        let mut skipped = Vec::new();
        for (name, value) in rows {
            let Some(field) = Field::from_name(name) else {
                skipped.push(name.to_string());
                continue;
            };
            match value {
                None | Some(serde_json::Value::Null) => o.clear(field),
                Some(v) => match serde_json::from_value::<Value>(v.clone())
                    .map_err(|_| ())
                    .and_then(|v| v.checked(field).map_err(|_| ()))
                {
                    Ok(v) => {
                        o.fields.insert(field, Some(v));
                    }
                    Err(()) => skipped.push(name.to_string()),
                },
            }
        }
        (o, skipped)
    }

    /// The overlay laid over a track built from its file tags.
    pub fn apply(&self, mut t: Track) -> Track {
        for (field, value) in &self.fields {
            let text = || match value {
                Some(Value::Text(s)) => Some(s.clone()),
                _ => None,
            };
            let list = || match value {
                Some(Value::List(l)) => l.clone(),
                _ => Vec::new(),
            };
            let number = || match value {
                Some(Value::Number(n)) => Some(*n),
                _ => None,
            };
            match field {
                Field::Title => t.title = text(),
                Field::Artists => {
                    t.artists = list();
                    t.artist = (!t.artists.is_empty()).then(|| t.artists.join(", "));
                }
                Field::Album => t.album = text(),
                Field::AlbumArtists => {
                    t.album_artists = list();
                    t.album_artist = (!t.album_artists.is_empty()).then(|| t.album_artists.join(", "));
                }
                Field::TrackNumber => t.track_number = number(),
                Field::TrackTotal => t.track_total = number(),
                Field::DiscNumber => t.disc_number = number(),
                Field::DiscTotal => t.disc_total = number(),
                Field::DiscSubtitle => t.disc_subtitle = text(),
                Field::Date => {
                    t.date = text();
                    t.year = t.date.as_deref().and_then(parse_year);
                }
                Field::OriginalDate => {
                    t.original_date = text();
                    t.original_year = t.original_date.as_deref().and_then(parse_year);
                }
                Field::Genres => t.genres = list(),
                Field::Compilation => t.compilation = matches!(value, Some(Value::Flag(true))),
                Field::SortTitle => t.sort.title = text(),
                Field::SortArtist => t.sort.artist = text(),
                Field::SortAlbum => t.sort.album = text(),
                Field::SortAlbumArtist => t.sort.album_artist = text(),
                Field::Cover => t.cover = text(),
                Field::ArtistIds => t.mbid.artists = list(),
                Field::AlbumArtistIds => t.mbid.album_artists = list(),
            }
        }
        t
    }
}

/// What one change does to an overlay field (phase 2 step 2): set it, clear
/// it (hide the file's value), or unset it (back to the file's value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldEdit {
    Set(Value),
    Clear,
    Unset,
}

impl FieldEdit {
    /// The stored form: `set` with the value as JSON, `clear` or `unset`
    /// without one.
    pub fn to_row(&self) -> (&'static str, Option<serde_json::Value>) {
        match self {
            FieldEdit::Set(v) => ("set", Some(serde_json::to_value(v).expect("a value serializes"))),
            FieldEdit::Clear => ("clear", None),
            FieldEdit::Unset => ("unset", None),
        }
    }

    /// Back from the stored form; the value is checked against the field.
    pub fn from_row(field: Field, edit: &str, value: Option<&serde_json::Value>) -> Option<FieldEdit> {
        match (edit, value) {
            ("set", Some(v)) => {
                serde_json::from_value::<Value>(v.clone()).ok()?.checked(field).ok().map(FieldEdit::Set)
            }
            ("clear", None) => Some(FieldEdit::Clear),
            ("unset", None) => Some(FieldEdit::Unset),
            _ => None,
        }
    }
}

impl Overlay {
    /// The field's state as the edit that would produce it.
    pub fn state(&self, field: Field) -> FieldEdit {
        match self.fields.get(&field) {
            None => FieldEdit::Unset,
            Some(None) => FieldEdit::Clear,
            Some(Some(v)) => FieldEdit::Set(v.clone()),
        }
    }

    /// Apply one edit; a set value is checked (`Value::checked`).
    pub fn edit(&mut self, field: Field, edit: FieldEdit) -> Result<(), OverlayError> {
        match edit {
            FieldEdit::Set(v) => self.set(field, v),
            FieldEdit::Clear => {
                self.clear(field);
                Ok(())
            }
            FieldEdit::Unset => {
                self.unset(field);
                Ok(())
            }
        }
    }
}

/// The track the catalog shows: file tags, then the owner's overlay, then a
/// title from the file name when neither has one. The only place a catalog
/// track is built.
pub fn effective(bags: &[TagBag], overlay: &Overlay, path: &str) -> Track {
    overlay.apply(Track::from_tags(bags)).title_or_file_name(path)
}

/// What the effective track says for a field, as an overlay value (`None`
/// when empty). For diffs and the editor's shared-value view.
pub fn value_of(t: &Track, field: Field) -> Option<Value> {
    let text = |s: &Option<String>| s.clone().map(Value::Text);
    let list = |l: &Vec<String>| (!l.is_empty()).then(|| Value::List(l.clone()));
    match field {
        Field::Title => text(&t.title),
        Field::Artists => list(&t.artists),
        Field::Album => text(&t.album),
        Field::AlbumArtists => list(&t.album_artists),
        Field::TrackNumber => t.track_number.map(Value::Number),
        Field::TrackTotal => t.track_total.map(Value::Number),
        Field::DiscNumber => t.disc_number.map(Value::Number),
        Field::DiscTotal => t.disc_total.map(Value::Number),
        Field::DiscSubtitle => text(&t.disc_subtitle),
        Field::Date => text(&t.date),
        Field::OriginalDate => text(&t.original_date),
        Field::Genres => list(&t.genres),
        Field::Compilation => Some(Value::Flag(t.compilation)),
        Field::SortTitle => text(&t.sort.title),
        Field::SortArtist => text(&t.sort.artist),
        Field::SortAlbum => text(&t.sort.album),
        Field::SortAlbumArtist => text(&t.sort.album_artist),
        Field::Cover => text(&t.cover),
        Field::ArtistIds => list(&t.mbid.artists),
        Field::AlbumArtistIds => list(&t.mbid.album_artists),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tags::TagFormat;

    fn bags() -> Vec<TagBag> {
        vec![
            TagBag::new(TagFormat::Vorbis)
                .with("TITLE", "Song")
                .with("ARTIST", "A")
                .with("ARTIST", "B")
                .with("ALBUM", "Rec")
                .with("ALBUMARTIST", "A")
                .with("TRACKNUMBER", "3")
                .with("DISCNUMBER", "1")
                .with("DATE", "1999-05-01")
                .with("GENRE", "Rock"),
        ]
    }

    fn text(s: &str) -> Value {
        Value::Text(s.into())
    }

    #[test]
    fn an_empty_overlay_changes_nothing() {
        let b = bags();
        assert_eq!(effective(&b, &Overlay::default(), "Rec/03 - x.flac"), Track::from_tags(&b));
    }

    #[test]
    fn set_clear_and_unset() {
        let b = bags();
        let mut o = Overlay::default();
        o.set(Field::Title, text(" New ")).unwrap();
        o.set(Field::Artists, Value::List(vec!["C".into(), " C ".into(), "D".into()])).unwrap();
        o.set(Field::Date, text("2003")).unwrap();
        o.set(Field::DiscNumber, Value::Number(2)).unwrap();
        o.set(Field::Compilation, Value::Flag(true)).unwrap();
        o.clear(Field::Genres);
        o.clear(Field::AlbumArtists);
        let t = effective(&b, &o, "Rec/03 - x.flac");
        assert_eq!(t.title.as_deref(), Some("New"));
        assert_eq!(t.artists, ["C", "D"]);
        assert_eq!(t.artist.as_deref(), Some("C, D"));
        assert_eq!((t.date.as_deref(), t.year), (Some("2003"), Some(2003)));
        assert_eq!(t.disc_number, Some(2));
        assert!(t.compilation);
        assert!(t.genres.is_empty());
        assert_eq!((t.album_artist.as_deref(), t.album_artists.len()), (None, 0));
        // Untouched fields keep the file's value.
        assert_eq!((t.album.as_deref(), t.track_number), (Some("Rec"), Some(3)));

        o.unset(Field::Title);
        assert_eq!(effective(&b, &o, "x.flac").title.as_deref(), Some("Song"));
    }

    #[test]
    fn a_cleared_title_falls_back_to_the_file_name() {
        let mut o = Overlay::default();
        o.clear(Field::Title);
        assert_eq!(effective(&bags(), &o, "Rec/03 - From Disk.flac").title.as_deref(), Some("From Disk"));
    }

    #[test]
    fn the_last_write_wins() {
        let mut o = Overlay::default();
        o.set(Field::Album, text("One")).unwrap();
        o.clear(Field::Album);
        o.set(Field::Album, text("Two")).unwrap();
        assert_eq!(effective(&bags(), &o, "x.flac").album.as_deref(), Some("Two"));
    }

    #[test]
    fn values_are_checked() {
        assert_eq!(text("  ").checked(Field::Title), Err(OverlayError::Empty("title")));
        assert_eq!(Value::Number(0).checked(Field::TrackNumber), Err(OverlayError::Zero("track_number")));
        assert!(matches!(text("3").checked(Field::TrackNumber), Err(OverlayError::WrongKind { .. })));
        assert!(matches!(Value::Flag(true).checked(Field::Genres), Err(OverlayError::WrongKind { .. })));
        assert_eq!(Value::List(vec![" ".into()]).checked(Field::Genres), Err(OverlayError::Empty("genres")));
    }

    #[test]
    fn rows_round_trip_and_bad_rows_are_skipped() {
        let mut o = Overlay::default();
        o.set(Field::Title, text("T")).unwrap();
        o.set(Field::Genres, Value::List(vec!["Pop".into()])).unwrap();
        o.set(Field::TrackNumber, Value::Number(7)).unwrap();
        o.set(Field::Compilation, Value::Flag(false)).unwrap();
        o.clear(Field::Album);
        let stored: Vec<(&str, Option<serde_json::Value>)> = o
            .iter()
            .map(|(f, v)| (f.name(), v.as_ref().map(|v| serde_json::to_value(v).unwrap())))
            .chain([("no_such_field", Some(serde_json::json!("x"))), ("track_total", Some(serde_json::json!("x")))])
            .collect();
        let (back, skipped) = Overlay::from_rows(stored.iter().map(|(n, v)| (*n, v.as_ref())));
        assert_eq!(back, o);
        assert_eq!(skipped, ["no_such_field", "track_total"]);
        // The stored JSON reads naturally.
        assert_eq!(serde_json::to_value(text("T")).unwrap(), serde_json::json!("T"));
        assert_eq!(serde_json::to_value(Value::Number(7)).unwrap(), serde_json::json!(7));
    }

    #[test]
    fn value_of_reads_back_what_was_set() {
        let mut o = Overlay::default();
        for (f, v) in [
            (Field::Title, text("T")),
            (Field::Artists, Value::List(vec!["X".into()])),
            (Field::TrackTotal, Value::Number(12)),
            (Field::OriginalDate, text("1970")),
            (Field::SortAlbumArtist, text("X, The")),
        ] {
            o.set(f, v.clone()).unwrap();
            assert_eq!(value_of(&effective(&bags(), &o, "x.flac"), f), Some(v));
        }
    }

    #[test]
    fn field_names_round_trip() {
        for f in Field::ALL {
            assert_eq!(Field::from_name(f.name()), Some(f));
            assert_eq!(serde_json::to_value(f).unwrap(), serde_json::json!(f.name()));
        }
    }

    #[test]
    fn field_edits_round_trip_and_reproduce_the_state() {
        for e in [FieldEdit::Set(Value::List(vec!["A".into(), "B".into()])), FieldEdit::Clear, FieldEdit::Unset] {
            let (kind, value) = e.to_row();
            assert_eq!(FieldEdit::from_row(Field::Artists, kind, value.as_ref()), Some(e.clone()));
            let mut o = Overlay::default();
            o.edit(Field::Artists, e.clone()).unwrap();
            assert_eq!(o.state(Field::Artists), e, "state gives back the edit");
        }
        assert_eq!(FieldEdit::from_row(Field::TrackNumber, "set", Some(&serde_json::json!("x"))), None);
        assert_eq!(FieldEdit::from_row(Field::Title, "clear", Some(&serde_json::json!("x"))), None);
        assert_eq!(FieldEdit::from_row(Field::Title, "set", None), None);
        let mut o = Overlay::default();
        assert!(o.edit(Field::Title, FieldEdit::Set(Value::Text("  ".into()))).is_err());
    }
}
