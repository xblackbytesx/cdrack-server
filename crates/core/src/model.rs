//! A track as its file tags say. The catalog shows it with the owner's
//! overlay laid over it: `overlay::effective`.
//!
//! Values are kept as tagged (trimmed); only numbers, dates, flags, ids and
//! gains are parsed. Grouping and sorting use `normalize`, never these
//! fields rewritten.

use crate::genres;
use crate::normalize::{number, parse_bool, parse_position, parse_year};
use crate::tags::{TagBag, TagFormat};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Track {
    pub title: Option<String>,
    /// The artist credit as written (`A feat. B`).
    pub artist: Option<String>,
    /// The individual artists: `ARTISTS` when present (Picard writes it next
    /// to the credit), else each `ARTIST` value. Never split from a string:
    /// `AC/DC` and `Earth, Wind & Fire` are one artist each.
    pub artists: Vec<String>,
    pub album: Option<String>,
    /// Only what the file says; when absent, `album` decides per album.
    pub album_artist: Option<String>,
    pub album_artists: Vec<String>,
    pub track_number: Option<u32>,
    pub track_total: Option<u32>,
    pub disc_number: Option<u32>,
    pub disc_total: Option<u32>,
    pub disc_subtitle: Option<String>,
    /// The date as tagged (`2003`, `2003-05-12`).
    pub date: Option<String>,
    pub year: Option<i32>,
    pub original_date: Option<String>,
    pub original_year: Option<i32>,
    pub genres: Vec<String>,
    pub compilation: bool,
    pub sort: SortNames,
    pub mbid: MbIds,
    pub replay_gain: ReplayGain,
    pub lyrics: Option<Lyrics>,
    pub has_picture: bool,
    /// The owner's uploaded cover (its SHA-256), from the overlay only:
    /// file tags never set it.
    pub cover: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SortNames {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
}

/// MusicBrainz ids, lowercased; values that are not UUIDs are dropped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MbIds {
    /// Picard's `MUSICBRAINZ_TRACKID` is the recording id.
    pub recording: Option<String>,
    pub release_track: Option<String>,
    pub release: Option<String>,
    pub release_group: Option<String>,
    pub artists: Vec<String>,
    pub album_artists: Vec<String>,
}

/// ReplayGain as found in the file, in dB relative to the ReplayGain 2.0
/// reference (-18 LUFS). Opus `R128_*` gains are converted.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ReplayGain {
    pub track_gain: Option<f32>,
    pub track_peak: Option<f32>,
    pub album_gain: Option<f32>,
    pub album_peak: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lyrics {
    pub text: String,
    /// Time-coded: an `SYLT` frame, or LRC lines (`[01:23.45]`).
    pub synced: bool,
}

/// Which keys hold a field: Vorbis/APE/ID3v1 names (and MP4 atoms: `©nam`,
/// `aART`, `trkn` as `n/total`...), then ID3v2 frames.
struct Keys {
    text: &'static [&'static str],
    id3: &'static [&'static str],
}

const TITLE: Keys = Keys { text: &["TITLE", "\u{a9}nam"], id3: &["TIT2"] };
const ARTIST: Keys = Keys { text: &["ARTIST", "\u{a9}ART"], id3: &["TPE1"] };
const ARTISTS: Keys = Keys { text: &["ARTISTS"], id3: &["TXXX:ARTISTS"] };
const ALBUM: Keys = Keys { text: &["ALBUM", "\u{a9}alb"], id3: &["TALB"] };
const ALBUM_ARTIST: Keys = Keys { text: &["ALBUMARTIST", "ALBUM ARTIST", "ALBUM_ARTIST", "aART"], id3: &["TPE2"] };
const ALBUM_ARTISTS: Keys = Keys { text: &["ALBUMARTISTS"], id3: &["TXXX:ALBUMARTISTS"] };
const TRACK: Keys = Keys { text: &["TRACKNUMBER", "TRACK", "trkn"], id3: &["TRCK"] };
const TRACK_TOTAL: Keys = Keys { text: &["TRACKTOTAL", "TOTALTRACKS"], id3: &["TXXX:TRACKTOTAL", "TXXX:TOTALTRACKS"] };
const DISC: Keys = Keys { text: &["DISCNUMBER", "DISC", "disk"], id3: &["TPOS"] };
const DISC_TOTAL: Keys = Keys { text: &["DISCTOTAL", "TOTALDISCS"], id3: &["TXXX:DISCTOTAL", "TXXX:TOTALDISCS"] };
const DISC_SUBTITLE: Keys = Keys { text: &["DISCSUBTITLE"], id3: &["TSST", "TXXX:DISCSUBTITLE"] };
const DATE: Keys = Keys { text: &["DATE", "YEAR", "\u{a9}day"], id3: &["TDRC"] };
const ORIGINAL_DATE: Keys =
    Keys { text: &["ORIGINALDATE", "ORIGINALYEAR"], id3: &["TDOR", "TORY", "TXXX:ORIGINALDATE", "TXXX:ORIGINALYEAR"] };
const GENRE: Keys = Keys { text: &["GENRE", "\u{a9}gen"], id3: &["TCON"] };
const COMPILATION: Keys = Keys { text: &["COMPILATION", "cpil"], id3: &["TCMP", "TXXX:COMPILATION"] };
const TITLE_SORT: Keys = Keys { text: &["TITLESORT", "sonm"], id3: &["TSOT", "XSOT"] };
const ARTIST_SORT: Keys = Keys { text: &["ARTISTSORT", "soar"], id3: &["TSOP", "XSOP", "TXXX:ARTISTSORT"] };
const ALBUM_SORT: Keys = Keys { text: &["ALBUMSORT", "soal"], id3: &["TSOA", "XSOA"] };
const ALBUM_ARTIST_SORT: Keys = Keys { text: &["ALBUMARTISTSORT", "soaa"], id3: &["TSO2", "TXXX:ALBUMARTISTSORT"] };
const MB_RECORDING: Keys = Keys { text: &["MUSICBRAINZ_TRACKID"], id3: &["UFID:http://musicbrainz.org"] };
const MB_RELEASE_TRACK: Keys =
    Keys { text: &["MUSICBRAINZ_RELEASETRACKID"], id3: &["TXXX:MusicBrainz Release Track Id"] };
const MB_RELEASE: Keys = Keys { text: &["MUSICBRAINZ_ALBUMID"], id3: &["TXXX:MusicBrainz Album Id"] };
const MB_RELEASE_GROUP: Keys =
    Keys { text: &["MUSICBRAINZ_RELEASEGROUPID"], id3: &["TXXX:MusicBrainz Release Group Id"] };
const MB_ARTISTS: Keys = Keys { text: &["MUSICBRAINZ_ARTISTID"], id3: &["TXXX:MusicBrainz Artist Id"] };
const MB_ALBUM_ARTISTS: Keys =
    Keys { text: &["MUSICBRAINZ_ALBUMARTISTID"], id3: &["TXXX:MusicBrainz Album Artist Id"] };
const RG_TRACK_GAIN: Keys = Keys { text: &["REPLAYGAIN_TRACK_GAIN"], id3: &["TXXX:REPLAYGAIN_TRACK_GAIN"] };
const RG_TRACK_PEAK: Keys = Keys { text: &["REPLAYGAIN_TRACK_PEAK"], id3: &["TXXX:REPLAYGAIN_TRACK_PEAK"] };
const RG_ALBUM_GAIN: Keys = Keys { text: &["REPLAYGAIN_ALBUM_GAIN"], id3: &["TXXX:REPLAYGAIN_ALBUM_GAIN"] };
const RG_ALBUM_PEAK: Keys = Keys { text: &["REPLAYGAIN_ALBUM_PEAK"], id3: &["TXXX:REPLAYGAIN_ALBUM_PEAK"] };
const R128_TRACK: Keys = Keys { text: &["R128_TRACK_GAIN"], id3: &[] };
const R128_ALBUM: Keys = Keys { text: &["R128_ALBUM_GAIN"], id3: &[] };
const LYRICS: Keys = Keys { text: &["LYRICS", "UNSYNCEDLYRICS", "UNSYNCED LYRICS", "\u{a9}lyr"], id3: &["USLT:*"] };
const SYNCED_LYRICS: Keys = Keys { text: &[], id3: &["SYLT:*", "SYLT"] };

/// Tag bags in priority order; for each field the first bag that has it
/// wins. The file's own tag comes first (Vorbis comments in a FLAC, MP4
/// atoms), then ID3v2, APE, ID3v1: a leading ID3v2 tag in a FLAC is a
/// fallback, as players read it (decision 35). The order is decided here, so
/// bags stored in any order read the same.
struct Bags<'a>(Vec<&'a TagBag>);

fn rank(f: TagFormat) -> u8 {
    match f {
        TagFormat::Vorbis | TagFormat::Mp4 => 0,
        TagFormat::Id3v2(_) => 1,
        TagFormat::Ape => 2,
        TagFormat::Id3v1 => 3,
    }
}

impl<'a> Bags<'a> {
    fn new(bags: &'a [TagBag]) -> Self {
        let mut v: Vec<&TagBag> = bags.iter().collect();
        v.sort_by_key(|b| rank(b.format));
        Bags(v)
    }

    fn keys(b: &TagBag, k: &'a Keys) -> &'a [&'static str] {
        if b.format.is_id3v2() { k.id3 } else { k.text }
    }

    /// The first bag that has values for `k`, and those values.
    fn source(&self, k: &'a Keys) -> Option<(&'a TagBag, Vec<&'a str>)> {
        self.0.iter().map(|b| (*b, b.values(Self::keys(b, k)))).find(|(_, v)| !v.is_empty())
    }

    fn all(&self, k: &'a Keys) -> Vec<&'a str> {
        self.source(k).map(|(_, v)| v).unwrap_or_default()
    }

    fn one(&self, k: &'a Keys) -> Option<&'a str> {
        self.all(k).into_iter().next()
    }

    fn string(&self, k: &'a Keys) -> Option<String> {
        self.one(k).map(str::to_string)
    }

    fn has(&self, k: &'a Keys) -> bool {
        self.0.iter().any(|b| b.has(Self::keys(b, k)))
    }

    /// ID3v2.3 keeps the year in `TYER` and day and month in `TDAT` (DDMM).
    fn date(&self) -> Option<String> {
        if let Some(d) = self.one(&DATE) {
            return Some(d.to_string());
        }
        let bag = self.0.iter().find(|b| b.format.is_id3v2())?;
        let year = bag.first(&["TYER"])?;
        match bag.first(&["TDAT"]).filter(|d| d.len() == 4 && d.bytes().all(|b| b.is_ascii_digit())) {
            Some(ddmm) => Some(format!("{year}-{}-{}", &ddmm[2..], &ddmm[..2])),
            None => Some(year.to_string()),
        }
    }
}

impl Track {
    /// The track as its tags say, bags in priority order.
    pub fn from_tags(bags: &[TagBag]) -> Track {
        let b = Bags::new(bags);

        let artist_values = b.all(&ARTIST);
        let artist = (!artist_values.is_empty()).then(|| artist_values.join(", "));
        let artists = owned(if b.all(&ARTISTS).is_empty() { artist_values } else { b.all(&ARTISTS) });
        let album_artist_values = b.all(&ALBUM_ARTIST);
        let album_artist = (!album_artist_values.is_empty()).then(|| album_artist_values.join(", "));
        let album_artists =
            owned(if b.all(&ALBUM_ARTISTS).is_empty() { album_artist_values } else { b.all(&ALBUM_ARTISTS) });

        let (track_number, track_of) = b.one(&TRACK).map(parse_position).unwrap_or_default();
        let (disc_number, disc_of) = b.one(&DISC).map(parse_position).unwrap_or_default();

        let date = b.date();
        let original_date = b.string(&ORIGINAL_DATE);

        let mut genres: Vec<String> = Vec::new();
        // ID3 numeric genres (`(17)`) only mean something in an ID3v2 bag.
        let (genre_bag, genre_values) = b.source(&GENRE).unzip();
        let id3 = genre_bag.is_some_and(|x| x.format.is_id3v2());
        for v in genre_values.unwrap_or_default() {
            for part in v.split(';') {
                let g = if id3 { genres::tcon(part) } else { Some(part.trim().to_string()) };
                if let Some(g) = g.filter(|g| !g.is_empty())
                    && !genres.iter().any(|x| x.eq_ignore_ascii_case(&g))
                {
                    genres.push(g);
                }
            }
        }

        let lyrics = b
            .one(&LYRICS)
            .map(|text| Lyrics { synced: b.has(&SYNCED_LYRICS) || looks_like_lrc(text), text: text.to_string() });

        let r128 = |k: &Keys| b.one(k).and_then(|v| v.trim().parse::<i32>().ok()).map(|q| q as f32 / 256.0 + 5.0);
        let replay_gain = ReplayGain {
            track_gain: b.one(&RG_TRACK_GAIN).and_then(parse_gain).or_else(|| r128(&R128_TRACK)),
            track_peak: b.one(&RG_TRACK_PEAK).and_then(parse_gain),
            album_gain: b.one(&RG_ALBUM_GAIN).and_then(parse_gain).or_else(|| r128(&R128_ALBUM)),
            album_peak: b.one(&RG_ALBUM_PEAK).and_then(parse_gain),
        };

        Track {
            title: b.string(&TITLE),
            artist,
            artists,
            album: b.string(&ALBUM),
            album_artist,
            album_artists,
            track_number,
            track_total: b.one(&TRACK_TOTAL).and_then(number).or(track_of),
            disc_number,
            disc_total: b.one(&DISC_TOTAL).and_then(number).or(disc_of),
            disc_subtitle: b.string(&DISC_SUBTITLE),
            year: date.as_deref().and_then(parse_year),
            date,
            original_year: original_date.as_deref().and_then(parse_year),
            original_date,
            genres,
            compilation: b.one(&COMPILATION).is_some_and(parse_bool),
            sort: SortNames {
                title: b.string(&TITLE_SORT),
                artist: b.string(&ARTIST_SORT),
                album: b.string(&ALBUM_SORT),
                album_artist: b.string(&ALBUM_ARTIST_SORT),
            },
            mbid: MbIds {
                recording: mbids(b.all(&MB_RECORDING)).into_iter().next(),
                release_track: mbids(b.all(&MB_RELEASE_TRACK)).into_iter().next(),
                release: mbids(b.all(&MB_RELEASE)).into_iter().next(),
                release_group: mbids(b.all(&MB_RELEASE_GROUP)).into_iter().next(),
                artists: mbids(b.all(&MB_ARTISTS)),
                album_artists: mbids(b.all(&MB_ALBUM_ARTISTS)),
            },
            replay_gain,
            lyrics,
            has_picture: bags.iter().any(|x| !x.pictures.is_empty()),
            cover: None,
        }
    }
}

fn owned(v: Vec<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in v {
        if !out.iter().any(|x| x == s) {
            out.push(s.to_string());
        }
    }
    out
}

/// `-6.50 dB`, `-6.50dB`, `+1.2 dB`, `-6,50 dB`, `0.98`.
fn parse_gain(v: &str) -> Option<f32> {
    let v = v.trim();
    // Byte check first: slicing is then on an ASCII boundary.
    let v = if v.len() >= 2 && v.as_bytes()[v.len() - 2..].eq_ignore_ascii_case(b"db") { &v[..v.len() - 2] } else { v };
    v.trim().replace(',', ".").trim_start_matches('+').parse::<f32>().ok().filter(|g| g.is_finite())
}

/// MusicBrainz ids: one per value, or joined with `/` or `;` (ID3v2.3).
fn mbids(values: Vec<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in values {
        for id in v.split(['/', ';']).map(|s| s.trim().to_ascii_lowercase()) {
            if is_uuid(&id) && !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

pub(crate) fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes()
            .enumerate()
            .all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// At least one line starting with `[mm:ss]` or `[mm:ss.xx]`.
fn looks_like_lrc(text: &str) -> bool {
    text.lines().any(|l| {
        let Some(rest) = l.trim_start().strip_prefix('[') else { return false };
        let Some((stamp, _)) = rest.split_once(']') else { return false };
        let Some((m, s)) = stamp.split_once(':') else { return false };
        let s = s.split(['.', ':']).next().unwrap_or("");
        !m.is_empty() && m.bytes().all(|b| b.is_ascii_digit()) && s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit())
    })
}

impl Track {
    /// A track without a title tag shows its file name, as other players
    /// do, minus the extension and a leading track number (`01 - `,
    /// `1-03. `). Tags win whenever they have a title.
    pub fn title_or_file_name(mut self, path: &str) -> Track {
        if self.title.is_none() {
            self.title = crate::normalize::title_from_file_name(path);
        }
        self
    }
}

/// Fields a file carries a tag for that the model could not use: empty,
/// zero (`DISCNUMBER=0` means no disc number), `0`/`no` for a flag, or not a
/// UUID for a MusicBrainz id. Labels only, for the library report.
pub fn tagged_but_unread(bags: &[TagBag], t: &Track) -> Vec<&'static str> {
    let b = Bags::new(bags);
    let checks: [(&str, &Keys, bool); 9] = [
        ("title", &TITLE, t.title.is_some()),
        ("album artist", &ALBUM_ARTIST, t.album_artist.is_some()),
        ("track number", &TRACK, t.track_number.is_some()),
        ("disc number", &DISC, t.disc_number.is_some()),
        ("disc total", &DISC_TOTAL, t.disc_total.is_some()),
        ("disc subtitle", &DISC_SUBTITLE, t.disc_subtitle.is_some()),
        ("compilation flag", &COMPILATION, t.compilation),
        ("MusicBrainz release", &MB_RELEASE, t.mbid.release.is_some()),
        ("MusicBrainz recording", &MB_RECORDING, t.mbid.recording.is_some()),
    ];
    checks.into_iter().filter(|(_, k, read)| !read && b.has(k)).map(|(l, ..)| l).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tags::Picture;

    const REL: &str = "0b3f3b5c-2c3a-4a7e-9a4e-1c2d3e4f5a6b";
    const ART1: &str = "1b3f3b5c-2c3a-4a7e-9a4e-1c2d3e4f5a6b";
    const ART2: &str = "2b3f3b5c-2c3a-4a7e-9a4e-1c2d3e4f5a6b";

    fn vorbis() -> TagBag {
        TagBag::new(TagFormat::Vorbis)
    }

    #[test]
    fn mp4_atoms_fill_the_model() {
        let b = TagBag::new(TagFormat::Mp4)
            .with("\u{a9}nam", "Song")
            .with("\u{a9}ART", "A")
            .with("\u{a9}alb", "Rec")
            .with("aART", "A")
            .with("trkn", "3/12")
            .with("disk", "1/2")
            .with("\u{a9}day", "2009-04-01T07:00:00Z")
            .with("\u{a9}gen", "Pop")
            .with("cpil", "0");
        let t = Track::from_tags(&[b]);
        assert_eq!(t.title.as_deref(), Some("Song"));
        assert_eq!(t.album_artist.as_deref(), Some("A"));
        assert_eq!((t.track_number, t.track_total, t.disc_number, t.disc_total), (Some(3), Some(12), Some(1), Some(2)));
        assert_eq!(t.year, Some(2009));
        assert_eq!(t.genres, vec!["Pop".to_string()]);
        assert!(!t.compilation);
        let untitled = Track::from_tags(&[vorbis().with("ALBUM", "Rec")]).title_or_file_name("Rec/02 - Second.flac");
        assert_eq!(untitled.title.as_deref(), Some("Second"));
        let titled = Track::from_tags(&[vorbis().with("TITLE", "Tagged")]).title_or_file_name("Rec/02 - Second.flac");
        assert_eq!(titled.title.as_deref(), Some("Tagged"));
    }

    #[test]
    fn tags_present_but_unusable_are_named() {
        let bags = [vorbis()
            .with("TITLE", "Song")
            .with("DISCNUMBER", "0")
            .with("DISCSUBTITLE", "")
            .with("COMPILATION", "0")
            .with("MUSICBRAINZ_ALBUMID", "not-a-uuid")
            .with("TRACKNUMBER", "3")];
        let t = Track::from_tags(&bags);
        assert_eq!(
            tagged_but_unread(&bags, &t),
            vec!["disc number", "disc subtitle", "compilation flag", "MusicBrainz release"]
        );
        let fine = [vorbis().with("TITLE", "Song").with("COMPILATION", "1").with("DISCNUMBER", "2")];
        assert!(tagged_but_unread(&fine, &Track::from_tags(&fine)).is_empty());
    }

    #[test]
    fn picard_style_flac() {
        let bag = vorbis()
            .with("TITLE", "Song")
            .with("ARTIST", "A feat. B")
            .with("ARTISTS", "A")
            .with("ARTISTS", "B")
            .with("ALBUM", "Record")
            .with("ALBUMARTIST", "A")
            .with("TRACKNUMBER", "03")
            .with("TRACKTOTAL", "12")
            .with("DISCNUMBER", "2/3")
            .with("DISCSUBTITLE", "Live")
            .with("DATE", "2003-05-12")
            .with("ORIGINALDATE", "1999")
            .with("GENRE", "Rock")
            .with("GENRE", "rock")
            .with("GENRE", "Shoegaze; Dream Pop")
            .with("ARTISTSORT", "A, The")
            .with("MUSICBRAINZ_ALBUMID", REL)
            .with("MUSICBRAINZ_ARTISTID", ART1)
            .with("MUSICBRAINZ_ARTISTID", ART2)
            .with("MUSICBRAINZ_TRACKID", "not-a-uuid")
            .with("REPLAYGAIN_TRACK_GAIN", "-6.50 dB")
            .with("REPLAYGAIN_TRACK_PEAK", "0.988")
            .with("REPLAYGAIN_ALBUM_GAIN", "-7,25 dB");
        let t = Track::from_tags(&[bag]);
        assert_eq!(t.title.as_deref(), Some("Song"));
        assert_eq!(t.artist.as_deref(), Some("A feat. B"));
        assert_eq!(t.artists, ["A", "B"]);
        assert_eq!(t.album_artist.as_deref(), Some("A"));
        assert_eq!(t.album_artists, ["A"]);
        assert_eq!((t.track_number, t.track_total), (Some(3), Some(12)));
        assert_eq!((t.disc_number, t.disc_total), (Some(2), Some(3)));
        assert_eq!(t.disc_subtitle.as_deref(), Some("Live"));
        assert_eq!((t.year, t.original_year), (Some(2003), Some(1999)));
        assert_eq!(t.genres, ["Rock", "Shoegaze", "Dream Pop"]);
        assert_eq!(t.sort.artist.as_deref(), Some("A, The"));
        assert_eq!(t.mbid.release.as_deref(), Some(REL));
        assert_eq!(t.mbid.artists, [ART1, ART2]);
        assert_eq!(t.mbid.recording, None);
        assert_eq!(t.replay_gain.track_gain, Some(-6.5));
        assert_eq!(t.replay_gain.track_peak, Some(0.988));
        assert_eq!(t.replay_gain.album_gain, Some(-7.25));
        assert!(!t.compilation);
        assert_eq!(t.lyrics, None);
    }

    #[test]
    fn id3v23_mp3() {
        let mut bag = TagBag::new(TagFormat::Id3v2(3))
            .with("TIT2", "Song")
            .with("TPE1", "AC/DC")
            .with("TPE2", "AC/DC")
            .with("TALB", "Record (Disc 1)")
            .with("TRCK", "5/10")
            .with("TPOS", "1/2")
            .with("TYER", "1980")
            .with("TDAT", "2507")
            .with("TCON", "(17)")
            .with("TCMP", "1")
            .with("TXXX:MusicBrainz Album Id", &REL.to_uppercase())
            .with("TXXX:MusicBrainz Artist Id", &format!("{ART1}/{ART2}"))
            .with("UFID:http://musicbrainz.org", ART1)
            .with("TXXX:replaygain_track_gain", "+1.20 dB")
            .with("USLT:eng:", "[00:12.00] hello\n[00:15.50] world")
            .with("TXXX:DISCSUBTITLE", "Side A");
        bag.pictures.push(Picture { kind: 3, mime: "image/jpeg".into(), len: 1000 });
        let t = Track::from_tags(&[bag]);
        assert_eq!(t.artists, ["AC/DC"], "never split on a slash");
        assert_eq!(t.album.as_deref(), Some("Record (Disc 1)"), "titles stay as tagged");
        assert_eq!((t.track_number, t.track_total), (Some(5), Some(10)));
        assert_eq!((t.disc_number, t.disc_total), (Some(1), Some(2)));
        assert_eq!(t.date.as_deref(), Some("1980-07-25"));
        assert_eq!(t.year, Some(1980));
        assert_eq!(t.genres, ["Rock"]);
        assert!(t.compilation);
        assert_eq!(t.mbid.release.as_deref(), Some(REL));
        assert_eq!(t.mbid.artists, [ART1, ART2]);
        assert_eq!(t.mbid.recording.as_deref(), Some(ART1));
        assert_eq!(t.replay_gain.track_gain, Some(1.2));
        assert!(t.lyrics.as_ref().is_some_and(|l| l.synced));
        assert_eq!(t.disc_subtitle.as_deref(), Some("Side A"));
        assert!(t.has_picture);
    }

    #[test]
    fn id3v24_lists_and_dates() {
        let bag = TagBag::new(TagFormat::Id3v2(4))
            .with("TPE1", "A\0B")
            .with("TDRC", "2011-03")
            .with("TDOR", "1970")
            .with("TSST", "Bonus")
            .with("TSOP", "A")
            .with("SYLT:eng:", "")
            .with("USLT:eng:", "plain words");
        let t = Track::from_tags(&[bag]);
        assert_eq!(t.artist.as_deref(), Some("A, B"));
        assert_eq!(t.artists, ["A", "B"]);
        assert_eq!((t.year, t.original_year), (Some(2011), Some(1970)));
        assert_eq!(t.disc_subtitle.as_deref(), Some("Bonus"));
        assert_eq!(t.sort.artist.as_deref(), Some("A"));
        assert!(t.lyrics.as_ref().is_some_and(|l| l.synced), "SYLT present");
    }

    #[test]
    fn opus_r128_gains_convert_to_replaygain() {
        let t = Track::from_tags(&[vorbis().with("R128_TRACK_GAIN", "-1280").with("R128_ALBUM_GAIN", "0")]);
        assert_eq!(t.replay_gain.track_gain, Some(0.0));
        assert_eq!(t.replay_gain.album_gain, Some(5.0));
        let t = Track::from_tags(&[vorbis().with("R128_TRACK_GAIN", "0").with("REPLAYGAIN_TRACK_GAIN", "-3 dB")]);
        assert_eq!(t.replay_gain.track_gain, Some(-3.0), "ReplayGain tags win");
    }

    #[test]
    fn bags_in_priority_order() {
        let id3 = TagBag::new(TagFormat::Id3v2(3)).with("TIT2", "From ID3v2");
        let v1 = TagBag::new(TagFormat::Id3v1).with("TITLE", "From v1").with("ALBUM", "v1 album");
        let t = Track::from_tags(&[id3, v1]);
        assert_eq!(t.title.as_deref(), Some("From ID3v2"));
        assert_eq!(t.album.as_deref(), Some("v1 album"), "a field missing in v2 falls through");
    }

    #[test]
    fn a_flac_reads_its_vorbis_comments_before_a_leading_id3v2() {
        // The probe stores the ID3v2 bag first; the order is the model's call.
        let id3 = TagBag::new(TagFormat::Id3v2(3)).with("TIT2", "Stale").with("TCON", "(17)").with("TALB", "Only here");
        let v = vorbis().with("TITLE", "Current").with("GENRE", "Shoegaze");
        let t = Track::from_tags(&[id3.clone(), v]);
        assert_eq!(t.title.as_deref(), Some("Current"));
        assert_eq!(t.genres, ["Shoegaze"], "not read as an ID3 number, and Vorbis wins");
        assert_eq!(t.album.as_deref(), Some("Only here"), "ID3v2 is still the fallback");
        // An ID3v2 genre number still resolves when ID3v2 supplies it.
        assert_eq!(Track::from_tags(&[id3, vorbis().with("TITLE", "x")]).genres, ["Rock"]);
    }

    #[test]
    fn disc_total_tags_and_alternate_names() {
        let t = Track::from_tags(&[vorbis().with("DISCNUMBER", "1").with("TOTALDISCS", "2").with("ALBUM ARTIST", "X")]);
        assert_eq!((t.disc_number, t.disc_total), (Some(1), Some(2)));
        assert_eq!(t.album_artist.as_deref(), Some("X"));
        let t = Track::from_tags(&[vorbis().with("DISCNUMBER", "1/3").with("DISCTOTAL", "2")]);
        assert_eq!(t.disc_total, Some(2), "an explicit total wins over n/total");
    }

    #[test]
    fn empty_and_odd_values() {
        let t = Track::from_tags(&[vorbis().with("TITLE", "  ").with("TRACKNUMBER", "A1").with("COMPILATION", "0")]);
        assert_eq!(t.title, None);
        assert_eq!(t.track_number, None);
        assert!(!t.compilation);
        assert_eq!(Track::from_tags(&[]), Track::default());
    }

    #[test]
    fn gains_and_lrc() {
        assert_eq!(parse_gain("-6.50 dB"), Some(-6.5));
        assert_eq!(parse_gain("-6.50dB"), Some(-6.5));
        assert_eq!(parse_gain("+1.2 DB"), Some(1.2));
        assert_eq!(parse_gain("nan"), None);
        assert_eq!(parse_gain("loud"), None);
        assert!(looks_like_lrc("[ar:x]\n[01:02.34]line"));
        assert!(!looks_like_lrc("[Chorus]\nla la"));
    }
}
