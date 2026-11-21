//! Album grouping and discs (decision 21).
//!
//! Tracks become albums by these rules, in order:
//! 1. The album folder ("family"): the track's directory, with a disc
//!    folder (`CD1`, `Disc 2 - Live`) folded into its parent and a disc
//!    suffix on the folder (`Album (CD1)`) removed, so every disc of an
//!    album lands in one family.
//! 2. Within a family, the same MusicBrainz release id is one album.
//! 3. Otherwise the same album title (disc suffix like `(Disc 1)` removed,
//!    folded) and the same album artist tag are one album.
//! 4. Tracks without an album artist tag join the one album in the family
//!    with that title, if there is exactly one; tracks without a release id
//!    join the one release with that title and artist the same way.
//!
//! Disc numbers come from `DISCNUMBER`; a disc folder or title suffix is
//! only a fallback, and such albums are flagged so the owner can fix the
//! tags in the editor (phase 2). The same release in two families stays two
//! albums (a FLAC and an MP3 copy), flagged.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::model::Track;
use crate::normalize::{disc_marker, fold, strip_disc_suffix};

/// A track and where it lives: the path relative to the library root,
/// `/`-separated.
#[derive(Debug, Clone, Copy)]
pub struct Placed<'a> {
    pub path: &'a str,
    pub track: &'a Track,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Album {
    /// Stable while the tags and folders stay the same; the catalog uses it
    /// to recognize an album across scans.
    pub key: String,
    /// The album folder (rule 1), relative to the library root; may be a
    /// folder that does not exist when discs sit in sibling folders.
    pub family: String,
    /// As tagged, disc suffix removed. None when no track has an album tag.
    pub title: Option<String>,
    pub artist: AlbumArtist,
    pub release: Option<String>,
    pub compilation: bool,
    pub year: Option<i32>,
    pub discs: Vec<Disc>,
    /// Declared or observed, whichever is larger.
    pub disc_total: u32,
    pub issues: Vec<Issue>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlbumArtist {
    /// From the album artist tag.
    Tagged(String),
    /// No album artist tag, every track by the same artist.
    TrackArtist(String),
    /// A compilation, or no album artist tag and several artists.
    Various,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disc {
    pub number: u32,
    pub subtitle: Option<String>,
    /// Indices into the input, in play order.
    pub tracks: Vec<usize>,
}

/// Things the owner may want to fix; information, never a forced choice.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum Issue {
    /// Disc numbers between 1 and the total that have no tracks.
    MissingDiscs(Vec<u32>),
    /// Track numbers up to the declared total that are not there.
    MissingTracks { disc: u32, tracks: Vec<u32> },
    /// Two tracks claim the same position.
    DuplicatePosition { disc: u32, track: u32 },
    /// Tracks disagree about how many discs there are.
    DiscTotalsDisagree,
    /// Disc numbers taken from folder names or album titles, not tags.
    DiscsFromFolders,
    /// Tracks without a track number.
    UnnumberedTracks(usize),
    /// The same MusicBrainz release is also an album in another folder.
    SameReleaseElsewhere,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiscFrom {
    Tag,
    Folder,
    Title,
    Default,
}

struct Prep {
    family: String,
    title: Option<String>,
    title_norm: String,
    artist_norm: Option<String>,
    release: Option<String>,
    disc: u32,
    disc_from: DiscFrom,
    folder_subtitle: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Release { family: String, id: String },
    Folder { family: String, title: String, artist: Option<String> },
}

impl Key {
    fn family(&self) -> &str {
        match self {
            Key::Release { family, .. } | Key::Folder { family, .. } => family,
        }
    }

    fn string(&self) -> String {
        match self {
            Key::Release { family, id } => format!("release\u{1f}{family}\u{1f}{id}"),
            Key::Folder { family, title, artist } => {
                format!("folder\u{1f}{family}\u{1f}{title}\u{1f}{}", artist.as_deref().unwrap_or(""))
            }
        }
    }
}

/// The album family of a directory and the disc its name implies.
fn family_of(dir: &str) -> (String, Option<(u32, Option<String>)>) {
    let (parent, last) = match dir.rsplit_once('/') {
        Some((p, l)) => (p, l),
        None => ("", dir),
    };
    if let Some(m) = disc_marker(last) {
        return (parent.to_string(), Some(m));
    }
    if let (stripped, Some(n)) = strip_disc_suffix(last) {
        let fam = if parent.is_empty() { stripped.to_string() } else { format!("{parent}/{stripped}") };
        return (fam, Some((n, None)));
    }
    (dir.to_string(), None)
}

fn prep(p: &Placed) -> Prep {
    let dir = p.path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let (family, folder_disc) = family_of(dir);
    let t = p.track;
    let (title, title_disc) = match t.album.as_deref() {
        Some(a) => {
            let (stripped, n) = strip_disc_suffix(a);
            (Some(stripped.to_string()), n)
        }
        None => (None, None),
    };
    let (disc, disc_from) = match (t.disc_number, &folder_disc, title_disc) {
        (Some(n), _, _) => (n, DiscFrom::Tag),
        (None, Some((n, _)), _) => (*n, DiscFrom::Folder),
        (None, None, Some(n)) => (n, DiscFrom::Title),
        (None, None, None) => (1, DiscFrom::Default),
    };
    Prep {
        family,
        title_norm: title.as_deref().map(fold).unwrap_or_default(),
        title,
        artist_norm: t.album_artist.as_deref().map(fold).filter(|a| !a.is_empty()),
        release: t.mbid.release.clone(),
        disc,
        disc_from,
        folder_subtitle: folder_disc.and_then(|(_, s)| s),
    }
}

/// Discs in sibling folders whose names carry no disc marker (`Album/Acoustic`
/// and `Album/Electric`, `Album/1` and `Album/2`): the tags prove they are one
/// album when every folder holds exactly one disc, every track's disc number
/// comes from its tags, the discs do not overlap, and declared disc totals
/// agree. Those folders join their parent's family. Anything less is left
/// as separate albums (two editions tagged disc 1 stay two).
fn join_sibling_disc_folders(tracks: &[Placed], preps: &mut [Prep]) {
    type Sibling<'a> = (&'a str, &'a str, Option<&'a str>);
    let mut folders: BTreeMap<Sibling, BTreeMap<&str, Vec<usize>>> = BTreeMap::new();
    for (i, p) in preps.iter().enumerate() {
        let Some((parent, _)) = p.family.rsplit_once('/') else { continue };
        if p.title_norm.is_empty() {
            continue;
        }
        folders
            .entry((parent, p.title_norm.as_str(), p.artist_norm.as_deref()))
            .or_default()
            .entry(p.family.as_str())
            .or_default()
            .push(i);
    }
    let mut joins: Vec<(Vec<usize>, String)> = Vec::new();
    for ((parent, _, _), by_family) in &folders {
        if by_family.len() < 2 {
            continue;
        }
        let mut seen = HashSet::new();
        let mut totals = HashSet::new();
        let proven = by_family.values().all(|members| {
            let discs: HashSet<u32> = members.iter().map(|&i| preps[i].disc).collect();
            totals.extend(members.iter().filter_map(|&i| tracks[i].track.disc_total));
            members.iter().all(|&i| preps[i].disc_from == DiscFrom::Tag)
                && discs.len() == 1
                && discs.iter().all(|d| seen.insert(*d))
        });
        if proven && totals.len() <= 1 {
            joins.push((by_family.values().flatten().copied().collect(), parent.to_string()));
        }
    }
    for (members, parent) in joins {
        for i in members {
            preps[i].family.clone_from(&parent);
        }
    }
}

/// The most common value; ties go to the first seen.
fn most_common<T: Eq + std::hash::Hash + Clone>(items: impl IntoIterator<Item = T>) -> Option<T> {
    let mut counts: HashMap<T, (usize, usize)> = HashMap::new();
    for (i, x) in items.into_iter().enumerate() {
        counts.entry(x).or_insert((0, i)).0 += 1;
    }
    counts.into_iter().max_by(|a, b| a.1.0.cmp(&b.1.0).then(b.1.1.cmp(&a.1.1))).map(|(x, _)| x)
}

struct UnionFind(Vec<usize>);

impl UnionFind {
    fn find(&mut self, i: usize) -> usize {
        let mut r = i;
        while self.0[r] != r {
            r = self.0[r];
        }
        self.0[i] = r;
        r
    }
}

/// Group tracks into albums. Albums come back ordered by their first
/// track's path.
pub fn group(tracks: &[Placed]) -> Vec<Album> {
    let mut preps: Vec<Prep> = tracks.iter().map(prep).collect();
    join_sibling_disc_folders(tracks, &mut preps);

    let mut by_key: BTreeMap<Key, Vec<usize>> = BTreeMap::new();
    for (i, p) in preps.iter().enumerate() {
        let key = match &p.release {
            Some(id) => Key::Release { family: p.family.clone(), id: id.clone() },
            None => {
                Key::Folder { family: p.family.clone(), title: p.title_norm.clone(), artist: p.artist_norm.clone() }
            }
        };
        by_key.entry(key).or_default().push(i);
    }
    let keys: Vec<Key> = by_key.keys().cloned().collect();
    let members: Vec<Vec<usize>> = by_key.into_values().collect();

    // Majority title and artist per release group, for the merge rules.
    let release_title_artist: Vec<Option<(String, Option<String>)>> = keys
        .iter()
        .zip(&members)
        .map(|(k, m)| {
            matches!(k, Key::Release { .. }).then(|| {
                let title = most_common(m.iter().map(|&i| preps[i].title_norm.clone())).unwrap_or_default();
                let artist = most_common(m.iter().map(|&i| preps[i].artist_norm.clone())).flatten();
                (title, artist)
            })
        })
        .collect();

    let mut uf = UnionFind((0..keys.len()).collect());
    // Pass 1 merges folder groups with an album artist; pass 2 those without,
    // so they see the result of pass 1.
    for pass_artist_known in [true, false] {
        for g in 0..keys.len() {
            let Key::Folder { family, title, artist } = &keys[g] else { continue };
            if artist.is_some() != pass_artist_known {
                continue;
            }
            let mut candidates: Vec<usize> = Vec::new();
            for (c, k) in keys.iter().enumerate() {
                if c == g || k.family() != family {
                    continue;
                }
                let fits = match (k, &release_title_artist[c]) {
                    (Key::Release { .. }, Some((rt, ra))) => {
                        rt == title && (artist.is_none() || ra.is_none() || ra == artist)
                    }
                    (Key::Folder { title: t, artist: Some(_), .. }, _) => artist.is_none() && t == title,
                    _ => false,
                };
                if fits {
                    let root = uf.find(c);
                    if !candidates.contains(&root) {
                        candidates.push(root);
                    }
                }
            }
            if let [target] = candidates[..] {
                let root = uf.find(g);
                if root != target {
                    uf.0[root] = target;
                }
            }
        }
    }

    let mut merged: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (g, m) in members.iter().enumerate() {
        let root = uf.find(g);
        merged.entry(root).or_default().extend(m);
    }

    let mut releases_seen: HashMap<String, usize> = HashMap::new();
    let mut albums: Vec<Album> = merged
        .into_iter()
        .map(|(root, mut idx)| {
            idx.sort_by(|&a, &b| tracks[a].path.cmp(tracks[b].path));
            let album = build(&keys[root], &idx, tracks, &preps);
            if let Some(r) = &album.release {
                *releases_seen.entry(r.clone()).or_default() += 1;
            }
            album
        })
        .collect();
    for a in &mut albums {
        if a.release.as_ref().is_some_and(|r| releases_seen[r] > 1) {
            a.issues.push(Issue::SameReleaseElsewhere);
        }
    }
    albums.sort_by(|a, b| {
        let first = |x: &Album| x.discs.iter().flat_map(|d| &d.tracks).map(|&i| tracks[i].path).min();
        first(a).cmp(&first(b))
    });
    albums
}

fn build(key: &Key, idx: &[usize], tracks: &[Placed], preps: &[Prep]) -> Album {
    let t = |i: usize| tracks[i].track;

    let title = most_common(idx.iter().filter_map(|&i| preps[i].title.clone()));
    let tagged_artist = most_common(idx.iter().filter_map(|&i| t(i).album_artist.clone()));
    let compilation = idx.iter().filter(|&&i| t(i).compilation).count() * 2 > idx.len();
    let artist = match tagged_artist {
        Some(a) => AlbumArtist::Tagged(a),
        None if compilation => AlbumArtist::Various,
        None => {
            let artists: Vec<Option<String>> = idx.iter().map(|&i| t(i).artist.as_deref().map(fold)).collect();
            match (&artists[0], artists.iter().all(|a| a == &artists[0])) {
                (Some(_), true) => {
                    AlbumArtist::TrackArtist(most_common(idx.iter().filter_map(|&i| t(i).artist.clone())).unwrap())
                }
                _ => AlbumArtist::Various,
            }
        }
    };

    // Discs, in order, tracks by number then path.
    let mut by_disc: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for &i in idx {
        by_disc.entry(preps[i].disc).or_default().push(i);
    }
    let mut issues = Vec::new();
    let mut discs = Vec::new();
    for (&number, members) in &mut by_disc {
        members.sort_by(|&a, &b| {
            let n = |i: usize| t(i).track_number.unwrap_or(u32::MAX);
            n(a).cmp(&n(b)).then(tracks[a].path.cmp(tracks[b].path))
        });
        let subtitle = most_common(members.iter().filter_map(|&i| t(i).disc_subtitle.clone()))
            .or_else(|| most_common(members.iter().filter_map(|&i| preps[i].folder_subtitle.clone())));

        let mut seen: BTreeMap<u32, usize> = BTreeMap::new();
        for &i in members.iter() {
            if let Some(n) = t(i).track_number {
                *seen.entry(n).or_default() += 1;
            }
        }
        for (&track, &count) in &seen {
            if count > 1 {
                issues.push(Issue::DuplicatePosition { disc: number, track });
            }
        }
        if let Some(total) = most_common(members.iter().filter_map(|&i| t(i).track_total)) {
            let missing: Vec<u32> = (1..=total).filter(|n| !seen.contains_key(n)).collect();
            if !missing.is_empty() && missing.len() < total as usize {
                issues.push(Issue::MissingTracks { disc: number, tracks: missing });
            }
        }
        discs.push(Disc { number, subtitle, tracks: members.clone() });
    }

    let declared: Vec<u32> = idx.iter().filter_map(|&i| t(i).disc_total).collect();
    if declared.iter().any(|d| *d != declared[0]) {
        issues.push(Issue::DiscTotalsDisagree);
    }
    let observed = discs.last().map(|d| d.number).unwrap_or(1);
    let disc_total = declared.iter().copied().max().unwrap_or(0).max(observed);
    if disc_total > 1 {
        let missing: Vec<u32> = (1..=disc_total).filter(|n| !by_disc.contains_key(n)).collect();
        if !missing.is_empty() {
            issues.insert(0, Issue::MissingDiscs(missing));
        }
        if idx.iter().any(|&i| matches!(preps[i].disc_from, DiscFrom::Folder | DiscFrom::Title)) {
            issues.push(Issue::DiscsFromFolders);
        }
    }
    let unnumbered = idx.iter().filter(|&&i| t(i).track_number.is_none()).count();
    if unnumbered > 0 && idx.len() > 1 {
        issues.push(Issue::UnnumberedTracks(unnumbered));
    }

    Album {
        key: key.string(),
        family: key.family().to_string(),
        title,
        artist,
        release: match key {
            Key::Release { id, .. } => Some(id.clone()),
            Key::Folder { .. } => None,
        },
        compilation,
        year: most_common(idx.iter().filter_map(|&i| t(i).year)),
        discs,
        disc_total,
        issues,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REL: &str = "0b3f3b5c-2c3a-4a7e-9a4e-1c2d3e4f5a6b";

    #[derive(Default)]
    struct T(Track);

    impl T {
        fn album(mut self, a: &str) -> Self {
            self.0.album = Some(a.into());
            self
        }
        fn by(mut self, a: &str) -> Self {
            self.0.artist = Some(a.into());
            self
        }
        fn aa(mut self, a: &str) -> Self {
            self.0.album_artist = Some(a.into());
            self
        }
        fn n(mut self, n: u32) -> Self {
            self.0.track_number = Some(n);
            self
        }
        fn of(mut self, n: u32) -> Self {
            self.0.track_total = Some(n);
            self
        }
        fn disc(mut self, d: u32) -> Self {
            self.0.disc_number = Some(d);
            self
        }
        fn discs(mut self, d: u32) -> Self {
            self.0.disc_total = Some(d);
            self
        }
        fn sub(mut self, s: &str) -> Self {
            self.0.disc_subtitle = Some(s.into());
            self
        }
        fn rel(mut self, r: &str) -> Self {
            self.0.mbid.release = Some(r.into());
            self
        }
        fn comp(mut self) -> Self {
            self.0.compilation = true;
            self
        }
    }

    fn t() -> T {
        T::default()
    }

    fn run(items: &[(&str, T)]) -> Vec<Album> {
        let placed: Vec<Placed> = items.iter().map(|(p, t)| Placed { path: p, track: &t.0 }).collect();
        group(&placed)
    }

    fn order(a: &Album) -> Vec<(u32, Vec<usize>)> {
        a.discs.iter().map(|d| (d.number, d.tracks.clone())).collect()
    }

    #[test]
    fn a_plain_album() {
        let albums = run(&[
            ("A/Rec/02.flac", t().album("Rec").aa("A").by("A").n(2).of(2)),
            ("A/Rec/01.flac", t().album("Rec").aa("A").by("A").n(1).of(2)),
        ]);
        assert_eq!(albums.len(), 1);
        let a = &albums[0];
        assert_eq!(a.title.as_deref(), Some("Rec"));
        assert_eq!(a.artist, AlbumArtist::Tagged("A".into()));
        assert_eq!(order(a), [(1, vec![1, 0])]);
        assert_eq!(a.disc_total, 1);
        assert!(a.issues.is_empty(), "{:?}", a.issues);
    }

    #[test]
    fn sibling_folders_without_disc_markers_join_when_the_tags_prove_it() {
        // Folders named after the disc subtitle, and bare numbers.
        for (one, two) in [("Acoustic", "Electric"), ("1", "2")] {
            let albums = run(&[
                (&format!("A/Rec/{one}/01.flac"), t().album("Rec").aa("A").disc(1).discs(2).n(1)),
                (&format!("A/Rec/{one}/02.flac"), t().album("Rec").aa("A").disc(1).discs(2).n(2)),
                (&format!("A/Rec/{two}/01.flac"), t().album("Rec").aa("A").disc(2).discs(2).n(1)),
            ]);
            assert_eq!(albums.len(), 1, "{one}/{two}");
            assert_eq!(albums[0].family, "A/Rec");
            assert_eq!(order(&albums[0]), [(1, vec![0, 1]), (2, vec![2])]);
            assert!(albums[0].issues.is_empty(), "{:?}", albums[0].issues);
        }
    }

    #[test]
    fn sibling_folders_stay_apart_without_proof() {
        let two = |albums: Vec<Album>| assert_eq!(albums.len(), 2);
        // Two editions, both disc 1.
        two(run(&[
            ("A/Live 2001/01.flac", t().album("Live").aa("A").disc(1).n(1)),
            ("A/Live 2005/01.flac", t().album("Live").aa("A").disc(1).n(1)),
        ]));
        // No disc tags at all.
        two(run(&[
            ("A/Rec/x/01.flac", t().album("Rec").aa("A").n(1)),
            ("A/Rec/y/01.flac", t().album("Rec").aa("A").n(1)),
        ]));
        // One folder already holds two discs.
        two(run(&[
            ("A/Rec/x/01.flac", t().album("Rec").aa("A").disc(1).n(1)),
            ("A/Rec/x/02.flac", t().album("Rec").aa("A").disc(2).n(1)),
            ("A/Rec/y/01.flac", t().album("Rec").aa("A").disc(3).n(1)),
        ]));
        // Disc totals disagree.
        two(run(&[
            ("A/Rec/x/01.flac", t().album("Rec").aa("A").disc(1).discs(2).n(1)),
            ("A/Rec/y/01.flac", t().album("Rec").aa("A").disc(2).discs(3).n(1)),
        ]));
        // A different album artist.
        two(run(&[
            ("A/Rec/x/01.flac", t().album("Rec").aa("A").disc(1).n(1)),
            ("A/Rec/y/01.flac", t().album("Rec").aa("B").disc(2).n(1)),
        ]));
    }

    #[test]
    fn multi_disc_by_tags_in_disc_folders() {
        let albums = run(&[
            ("A/Rec/CD2/01.flac", t().album("Rec").aa("A").disc(2).discs(2).n(1).sub("Live")),
            ("A/Rec/CD1/01.flac", t().album("Rec").aa("A").disc(1).discs(2).n(1)),
            ("A/Rec/CD1/02.flac", t().album("Rec").aa("A").disc(1).discs(2).n(2)),
        ]);
        assert_eq!(albums.len(), 1);
        let a = &albums[0];
        assert_eq!(order(a), [(1, vec![1, 2]), (2, vec![0])]);
        assert_eq!(a.discs[1].subtitle.as_deref(), Some("Live"));
        assert_eq!(a.disc_total, 2);
        assert!(a.issues.is_empty(), "{:?}", a.issues);
    }

    #[test]
    fn discs_from_folders_when_tags_lack_them() {
        let albums = run(&[
            ("A/Rec/Disc 1/01.mp3", t().album("Rec").aa("A").n(1)),
            ("A/Rec/Disc 2 - Bonus/01.mp3", t().album("Rec").aa("A").n(1)),
        ]);
        assert_eq!(albums.len(), 1);
        assert_eq!(order(&albums[0]), [(1, vec![0]), (2, vec![1])]);
        assert_eq!(albums[0].discs[1].subtitle.as_deref(), Some("Bonus"));
        assert_eq!(albums[0].issues, [Issue::DiscsFromFolders]);
    }

    #[test]
    fn sibling_disc_folders_and_title_suffixes() {
        let albums = run(&[
            ("A/Rec (CD1)/01.mp3", t().album("Rec (Disc 1)").aa("A").n(1)),
            ("A/Rec (CD2)/01.mp3", t().album("Rec (Disc 2)").aa("A").n(1)),
        ]);
        assert_eq!(albums.len(), 1, "{albums:#?}");
        assert_eq!(albums[0].title.as_deref(), Some("Rec"));
        assert_eq!(order(&albums[0]), [(1, vec![0]), (2, vec![1])]);
    }

    #[test]
    fn title_suffix_alone_gives_the_disc() {
        let albums = run(&[
            ("A/Rec/101.mp3", t().album("Rec [CD 1]").aa("A").n(1)),
            ("A/Rec/201.mp3", t().album("Rec [CD 2]").aa("A").n(1)),
        ]);
        assert_eq!(albums.len(), 1);
        assert_eq!(order(&albums[0]), [(1, vec![0]), (2, vec![1])]);
        assert_eq!(albums[0].issues, [Issue::DiscsFromFolders]);
    }

    #[test]
    fn missing_discs_tracks_and_duplicates_are_flagged() {
        let albums = run(&[
            ("A/Rec/1-01.flac", t().album("Rec").aa("A").disc(1).discs(3).n(1).of(3)),
            ("A/Rec/1-03.flac", t().album("Rec").aa("A").disc(1).discs(3).n(3).of(3)),
            ("A/Rec/1-03b.flac", t().album("Rec").aa("A").disc(1).discs(2).n(3).of(3)),
            ("A/Rec/3-01.flac", t().album("Rec").aa("A").disc(3).discs(3)),
        ]);
        assert_eq!(albums.len(), 1);
        assert_eq!(
            albums[0].issues,
            [
                Issue::MissingDiscs(vec![2]),
                Issue::DuplicatePosition { disc: 1, track: 3 },
                Issue::MissingTracks { disc: 1, tracks: vec![2] },
                Issue::DiscTotalsDisagree,
                Issue::UnnumberedTracks(1),
            ]
        );
    }

    #[test]
    fn compilation_without_album_artist_is_one_album() {
        let albums = run(&[
            ("Various/Hits/01.mp3", t().album("Hits").by("X").n(1)),
            ("Various/Hits/02.mp3", t().album("Hits").by("Y").n(2)),
        ]);
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].artist, AlbumArtist::Various);
    }

    #[test]
    fn single_artist_without_album_artist_tag() {
        let albums =
            run(&[("A/Rec/01.mp3", t().album("Rec").by("A").n(1)), ("A/Rec/02.mp3", t().album("Rec").by("a").n(2))]);
        assert_eq!(albums[0].artist, AlbumArtist::TrackArtist("A".into()));
    }

    #[test]
    fn compilation_flag_means_various_without_album_artist() {
        let albums =
            run(&[("V/H/01.mp3", t().album("H").by("A").comp()), ("V/H/02.mp3", t().album("H").by("A").comp())]);
        assert_eq!(albums[0].artist, AlbumArtist::Various);
        assert!(albums[0].compilation);
    }

    #[test]
    fn same_title_different_album_artists_in_one_folder_stay_apart() {
        let albums = run(&[
            ("Flat/01.mp3", t().album("Greatest Hits").aa("A").n(1)),
            ("Flat/02.mp3", t().album("Greatest Hits").aa("B").n(1)),
        ]);
        assert_eq!(albums.len(), 2);
    }

    #[test]
    fn untagged_album_artist_joins_the_only_tagged_album() {
        let albums = run(&[
            ("A/Rec/01.mp3", t().album("Rec").aa("A").by("A").n(1)),
            ("A/Rec/02.mp3", t().album("Rec").by("A feat. B").n(2)),
        ]);
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].artist, AlbumArtist::Tagged("A".into()));
    }

    #[test]
    fn untagged_album_artist_with_two_candidates_stays_apart() {
        let albums = run(&[
            ("Flat/01.mp3", t().album("Hits").aa("A").n(1)),
            ("Flat/02.mp3", t().album("Hits").aa("B").n(1)),
            ("Flat/03.mp3", t().album("Hits").by("C").n(1)),
        ]);
        assert_eq!(albums.len(), 3);
    }

    #[test]
    fn release_id_groups_and_absorbs_partly_tagged_tracks() {
        let albums = run(&[
            ("A/Rec/01.flac", t().album("Rec").aa("A").rel(REL).n(1)),
            ("A/Rec/02.flac", t().album("Rec").aa("A").n(2)),
            ("A/Rec/03.flac", t().album("Rec").n(3)),
        ]);
        assert_eq!(albums.len(), 1, "{albums:#?}");
        assert_eq!(albums[0].release.as_deref(), Some(REL));
        assert_eq!(order(&albums[0]), [(1, vec![0, 1, 2])]);
    }

    #[test]
    fn release_id_beats_title_differences() {
        let albums = run(&[
            ("A/Rec/01.flac", t().album("Rec").aa("A").rel(REL).n(1)),
            ("A/Rec/02.flac", t().album("Rec (Bonus Edition)").aa("A").rel(REL).n(2)),
        ]);
        assert_eq!(albums.len(), 1);
    }

    #[test]
    fn same_release_in_two_folders_is_two_flagged_albums() {
        let albums = run(&[
            ("flac/A/Rec/01.flac", t().album("Rec").aa("A").rel(REL).n(1)),
            ("mp3/A/Rec/01.mp3", t().album("Rec").aa("A").rel(REL).n(1)),
        ]);
        assert_eq!(albums.len(), 2);
        assert!(albums.iter().all(|a| a.issues == [Issue::SameReleaseElsewhere]));
    }

    #[test]
    fn loose_untagged_files_group_per_folder() {
        let albums = run(&[("Inbox/a.mp3", t()), ("Inbox/b.mp3", t()), ("Other/c.mp3", t())]);
        assert_eq!(albums.len(), 2);
        assert_eq!(albums[0].title, None);
        assert_eq!(albums[0].issues, [Issue::UnnumberedTracks(2)]);
    }

    #[test]
    fn titles_fold_for_grouping_but_display_as_tagged() {
        let albums = run(&[
            ("A/R/01.flac", t().album("Café  Society").aa("A").n(1)),
            ("A/R/02.flac", t().album("Cafe Society").aa("A").n(2)),
            ("A/R/03.flac", t().album("Café  Society").aa("a").n(3)),
        ]);
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].title.as_deref(), Some("Café  Society"));
    }

    #[test]
    fn files_at_the_root_have_an_empty_family() {
        assert_eq!(family_of(""), (String::new(), None));
        assert_eq!(family_of("CD1"), (String::new(), Some((1, None))));
        assert_eq!(family_of("A/Rec (Disc 2)"), ("A/Rec".into(), Some((2, None))));
        let albums = run(&[("01.mp3", t().album("X").n(1))]);
        assert_eq!(albums.len(), 1);
    }
}
