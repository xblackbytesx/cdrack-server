//! ID3 numeric genres: ID3v1's list with the Winamp extensions (0 to 191),
//! for `TCON` values like `(17)` or `17` and ID3v1 genre bytes.

const ID3V1: [&str; 192] = [
    "Blues",
    "Classic Rock",
    "Country",
    "Dance",
    "Disco",
    "Funk",
    "Grunge",
    "Hip-Hop",
    "Jazz",
    "Metal",
    "New Age",
    "Oldies",
    "Other",
    "Pop",
    "R&B",
    "Rap",
    "Reggae",
    "Rock",
    "Techno",
    "Industrial",
    "Alternative",
    "Ska",
    "Death Metal",
    "Pranks",
    "Soundtrack",
    "Euro-Techno",
    "Ambient",
    "Trip-Hop",
    "Vocal",
    "Jazz+Funk",
    "Fusion",
    "Trance",
    "Classical",
    "Instrumental",
    "Acid",
    "House",
    "Game",
    "Sound Clip",
    "Gospel",
    "Noise",
    "AlternRock",
    "Bass",
    "Soul",
    "Punk",
    "Space",
    "Meditative",
    "Instrumental Pop",
    "Instrumental Rock",
    "Ethnic",
    "Gothic",
    "Darkwave",
    "Techno-Industrial",
    "Electronic",
    "Pop-Folk",
    "Eurodance",
    "Dream",
    "Southern Rock",
    "Comedy",
    "Cult",
    "Gangsta",
    "Top 40",
    "Christian Rap",
    "Pop/Funk",
    "Jungle",
    "Native American",
    "Cabaret",
    "New Wave",
    "Psychedelic",
    "Rave",
    "Showtunes",
    "Trailer",
    "Lo-Fi",
    "Tribal",
    "Acid Punk",
    "Acid Jazz",
    "Polka",
    "Retro",
    "Musical",
    "Rock & Roll",
    "Hard Rock",
    "Folk",
    "Folk-Rock",
    "National Folk",
    "Swing",
    "Fast Fusion",
    "Bebop",
    "Latin",
    "Revival",
    "Celtic",
    "Bluegrass",
    "Avantgarde",
    "Gothic Rock",
    "Progressive Rock",
    "Psychedelic Rock",
    "Symphonic Rock",
    "Slow Rock",
    "Big Band",
    "Chorus",
    "Easy Listening",
    "Acoustic",
    "Humour",
    "Speech",
    "Chanson",
    "Opera",
    "Chamber Music",
    "Sonata",
    "Symphony",
    "Booty Bass",
    "Primus",
    "Porn Groove",
    "Satire",
    "Slow Jam",
    "Club",
    "Tango",
    "Samba",
    "Folklore",
    "Ballad",
    "Power Ballad",
    "Rhythmic Soul",
    "Freestyle",
    "Duet",
    "Punk Rock",
    "Drum Solo",
    "A capella",
    "Euro-House",
    "Dance Hall",
    "Goa",
    "Drum & Bass",
    "Club-House",
    "Hardcore",
    "Terror",
    "Indie",
    "BritPop",
    "Afro-Punk",
    "Polsk Punk",
    "Beat",
    "Christian Gangsta Rap",
    "Heavy Metal",
    "Black Metal",
    "Crossover",
    "Contemporary Christian",
    "Christian Rock",
    "Merengue",
    "Salsa",
    "Thrash Metal",
    "Anime",
    "JPop",
    "Synthpop",
    "Abstract",
    "Art Rock",
    "Baroque",
    "Bhangra",
    "Big Beat",
    "Breakbeat",
    "Chillout",
    "Downtempo",
    "Dub",
    "EBM",
    "Eclectic",
    "Electro",
    "Electroclash",
    "Emo",
    "Experimental",
    "Garage",
    "Global",
    "IDM",
    "Illbient",
    "Industro-Goth",
    "Jam Band",
    "Krautrock",
    "Leftfield",
    "Lounge",
    "Math Rock",
    "New Romantic",
    "Nu-Breakz",
    "Post-Punk",
    "Post-Rock",
    "Psytrance",
    "Shoegaze",
    "Space Rock",
    "Trop Rock",
    "World Music",
    "Neoclassical",
    "Audiobook",
    "Audio Theatre",
    "Neue Deutsche Welle",
    "Podcast",
    "Indie Rock",
    "G-Funk",
    "Dubstep",
    "Garage Rock",
    "Psybient",
];

pub fn id3v1(n: u32) -> Option<&'static str> {
    ID3V1.get(n as usize).copied()
}

/// One `TCON` value as a genre name: `(17)` and `17` are looked up,
/// `(17)Rock` keeps its refinement, `(RX)` and `(CR)` are Remix and Cover,
/// anything else is the name as written.
pub fn tcon(value: &str) -> Option<String> {
    let v = value.trim();
    if v.is_empty() {
        return None;
    }
    if let Some(rest) = v.strip_prefix('(')
        && let Some((code, refinement)) = rest.split_once(')')
    {
        let refinement = refinement.trim();
        if !refinement.is_empty() {
            return Some(refinement.to_string());
        }
        return match code {
            "RX" => Some("Remix".into()),
            "CR" => Some("Cover".into()),
            c => c.parse().ok().and_then(id3v1).map(str::to_string).or_else(|| Some(v.to_string())),
        };
    }
    if v.bytes().all(|b| b.is_ascii_digit()) {
        return v.parse().ok().and_then(id3v1).map(str::to_string).or_else(|| Some(v.to_string()));
    }
    Some(v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_genres() {
        assert_eq!(id3v1(0), Some("Blues"));
        assert_eq!(id3v1(17), Some("Rock"));
        assert_eq!(id3v1(79), Some("Hard Rock"));
        assert_eq!(id3v1(80), Some("Folk"));
        assert_eq!(id3v1(127), Some("Drum & Bass"));
        assert_eq!(id3v1(147), Some("Synthpop"));
        assert_eq!(id3v1(191), Some("Psybient"));
        assert_eq!(id3v1(192), None);
    }

    #[test]
    fn tcon_values() {
        assert_eq!(tcon("(17)").as_deref(), Some("Rock"));
        assert_eq!(tcon("17").as_deref(), Some("Rock"));
        assert_eq!(tcon("(17)Indie Rock").as_deref(), Some("Indie Rock"));
        assert_eq!(tcon("(RX)").as_deref(), Some("Remix"));
        assert_eq!(tcon("Shoegaze").as_deref(), Some("Shoegaze"));
        assert_eq!(tcon("(999)").as_deref(), Some("(999)"));
        assert_eq!(tcon(" ").as_deref(), None);
    }
}
