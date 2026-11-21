//! `cdrack-server report <folder>`: a structure-only report of a real
//! library, so the owner can show what the household's files look like
//! without sharing them. Counts and field names only: no titles, names,
//! paths or tag values ever appear. Field names pass a strict allowlist;
//! anything else is counted as `<other>`. Read-only, needs no database.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::{Context, Result};
use cdrack_core::album::{self, AlbumArtist, Issue, Placed};
use cdrack_core::identity::{Container, Identity};
use cdrack_core::leftovers::{self, Agreement};
use cdrack_core::model::Track;
use cdrack_core::normalize::{disc_marker, fold, strip_disc_suffix};
use cdrack_core::tags::{TagBag, TagFormat};

use crate::probe::{self, Probe};
use crate::scan::parallel_map;
use crate::walk;

/// A field name safe to print: short, plain characters.
fn allowed(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b' ' | b'.' | b'-' | b'/'))
}

/// The printable form of a tag key.
pub fn key_label(format: TagFormat, key: &str) -> String {
    if format.is_id3v2() {
        let (id, rest) = key.split_once(':').unwrap_or((key, ""));
        let id = if allowed(id) { id } else { "<other>" };
        return match id {
            "TXXX" | "WXXX" if allowed(rest) => format!("{id}:{rest}"),
            "TXXX" | "WXXX" => format!("{id}:<other>"),
            "UFID" if rest == "http://musicbrainz.org" => "UFID:musicbrainz".into(),
            "UFID" => "UFID:<other>".into(),
            _ => id.to_string(),
        };
    }
    if format == TagFormat::Mp4 {
        if let Some(name) = key.strip_prefix("----:").and_then(|r| r.rsplit_once(':')).map(|(_, n)| n) {
            return if allowed(name) { format!("----:{name}") } else { "----:<other>".into() };
        }
        let plain: String = key.chars().map(|c| if c == '\u{a9}' { '@' } else { c }).collect();
        let rest = plain.strip_prefix('@').unwrap_or(&plain);
        return if allowed(rest) { plain } else { "<other>".into() };
    }
    let upper = key.to_ascii_uppercase();
    if allowed(&upper) { upper } else { "<other>".into() }
}

fn format_label(f: TagFormat) -> String {
    match f {
        TagFormat::Vorbis => "vorbis".into(),
        TagFormat::Id3v2(m) => format!("id3v2.{m}"),
        TagFormat::Id3v1 => "id3v1".into(),
        TagFormat::Ape => "ape".into(),
        TagFormat::Mp4 => "mp4".into(),
    }
}

fn counts<K: Ord + std::fmt::Display>(m: &BTreeMap<K, usize>) -> String {
    if m.is_empty() {
        return "none".into();
    }
    m.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", ")
}

/// A folder name with its words hidden: every run of letters becomes `A`,
/// every run of digits `9`, punctuation stays, and only words that mark
/// discs or parts stay readable. `My Album (Disc 2)` -> `A A (disc 9)`.
fn shape(name: &str) -> String {
    const KEEP: [&str; 22] = [
        "cd", "disc", "disk", "part", "pt", "vol", "volume", "side", "of", "one", "two", "three", "four", "i", "ii",
        "iii", "iv", "v", "lp", "ep", "dvd", "bonus",
    ];
    let mut out = String::new();
    let mut chars = name.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_alphabetic() {
            let mut word = String::new();
            while let Some(&c) = chars.peek().filter(|c| c.is_alphabetic()) {
                word.push(c);
                chars.next();
            }
            let lower = word.to_lowercase();
            out.push_str(if KEEP.contains(&lower.as_str()) { &lower } else { "A" });
        } else if c.is_ascii_digit() {
            while chars.peek().is_some_and(char::is_ascii_digit) {
                chars.next();
            }
            out.push('9');
        } else {
            out.push(c);
            chars.next();
        }
    }
    out
}

/// What an unsupported file begins with, after any ID3v2 tags: a class,
/// never the bytes themselves.
fn leading_bytes(path: &Path) -> &'static str {
    use std::io::Read;
    let mut head = vec![0u8; 64 * 1024];
    let n = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
    let mut head = &head[..n];
    while head.len() >= 10 && &head[..3] == b"ID3" {
        let size = head[6..10].iter().fold(0usize, |a, &b| (a << 7) | usize::from(b & 0x7f));
        let skip = (10 + size + if head[5] & 0x10 != 0 { 10 } else { 0 }).min(head.len());
        head = &head[skip..];
    }
    match head {
        [] => "nothing after the tags",
        h if h.starts_with(b"RIFF") => "RIFF (WAV wrapper)",
        h if h.starts_with(b"ID3") => "a damaged ID3v2 tag",
        h if h.starts_with(b"APETAGEX") => "an APE tag",
        h if h.iter().take(4096).all(|&b| b == 0) => "zeros",
        h if h.starts_with(b"<") || h.starts_with(b"{") => "text (HTML, XML or JSON)",
        _ => "other bytes",
    }
}

fn pct(n: usize, of: usize) -> String {
    if of == 0 { "0".into() } else { format!("{n} ({:.0}%)", n as f64 * 100.0 / of as f64) }
}

pub fn report(root: &Path, workers: usize) -> Result<String> {
    let started = Instant::now();
    eprintln!("Listing {} ...", root.display());
    let walked = walk::walk(root).with_context(|| format!("reading {}", root.display()))?;
    let paths: Vec<_> = walked.audio.iter().map(|f| root.join(&f.rel)).collect();
    eprintln!("Reading {} audio files (the report prints when all are read) ...", paths.len());
    // Progress on stderr every 5 s, so a long read over NFS does not look hung.
    let done = AtomicUsize::new(0);
    let shown = Mutex::new(Instant::now());
    let probes: Vec<Result<Probe, probe::ProbeError>> = parallel_map(&paths, workers, |p| {
        let r = probe::probe(p);
        let n = done.fetch_add(1, Ordering::Relaxed) + 1;
        if let Ok(mut t) = shown.try_lock()
            && t.elapsed().as_secs() >= 5
        {
            *t = Instant::now();
            eprintln!("  read {n} of {} files", paths.len());
        }
        r
    });
    let secs = started.elapsed().as_secs_f64();

    let mut o = String::new();
    let w = &mut o;
    writeln!(w, "CDRack library report")?;
    writeln!(w, "Structure only: counts and field names. No titles, names, paths or values.")?;
    writeln!(w, "Read {} files in {secs:.1} s ({:.0} files/s)", paths.len(), paths.len() as f64 / secs.max(0.001))?;

    // Files.
    let total_bytes: u64 = walked.audio.iter().map(|f| f.size).sum();
    let mut by_container: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_ext: BTreeMap<String, usize> = BTreeMap::new();
    let mut errors: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut starts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut ok: Vec<(String, &Probe)> = Vec::new();
    for (f, p) in walked.audio.iter().zip(&probes) {
        let ext = f.rel.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
        *by_ext.entry(ext).or_default() += 1;
        match p {
            Ok(p) => {
                *by_container.entry(format!("{:?}", p.container).to_ascii_lowercase()).or_default() += 1;
                ok.push((format!("0/{}", f.rel), p));
            }
            Err(e) => {
                *errors.entry(e.kind()).or_default() += 1;
                if matches!(e, probe::ProbeError::Unsupported) {
                    *starts.entry(leading_bytes(&root.join(&f.rel))).or_default() += 1;
                }
            }
        }
    }
    let mut same: HashMap<Identity, usize> = HashMap::new();
    for (_, p) in &ok {
        *same.entry(p.identity).or_default() += 1;
    }
    let dup_groups = same.values().filter(|&&n| n > 1).count();
    let dup_files: usize = same.values().filter(|&&n| n > 1).sum();
    let unstable = ok.iter().filter(|(_, p)| !p.identity.survives_retag()).count();
    writeln!(w, "\nFiles")?;
    writeln!(w, "  audio files              {}", walked.audio.len())?;
    writeln!(w, "  total size               {:.1} GB", total_bytes as f64 / 1e9)?;
    writeln!(w, "  by extension             {}", counts(&by_ext))?;
    writeln!(w, "  by content               {}", counts(&by_container))?;
    match errors.values().sum::<usize>() {
        0 => writeln!(w, "  unreadable               0")?,
        n => writeln!(w, "  unreadable               {n} ({})", counts(&errors))?,
    }
    if !starts.is_empty() {
        writeln!(w, "  unsupported files start with  {}", counts(&starts))?;
    }
    writeln!(w, "  names not UTF-8          {}", walked.bad_names)?;
    let paired = walked.audio.iter().filter(|f| walked.lyrics.contains_key(walk::stem(&f.rel))).count();
    writeln!(w, "  lyrics files (.lrc)      {} ({paired} next to an audio file)", walked.lyrics.len())?;
    writeln!(w, "  same audio at 2+ paths   {dup_files} files in {dup_groups} groups")?;
    writeln!(w, "  identity changes on retag (Ogg, MP4)  {unstable}")?;

    // Audio.
    let mut rates: BTreeMap<u32, usize> = BTreeMap::new();
    let mut depths: BTreeMap<u8, usize> = BTreeMap::new();
    let mut chans: BTreeMap<u8, usize> = BTreeMap::new();
    let (mut flac_zero_md5, mut mp3, mut mp3_exact) = (0, 0, 0);
    for (_, p) in &ok {
        if let Some(r) = p.stream.sample_rate {
            *rates.entry(r).or_default() += 1;
        }
        if let Some(b) = p.stream.bits_per_sample {
            *depths.entry(b).or_default() += 1;
        }
        if let Some(c) = p.stream.channels {
            *chans.entry(c).or_default() += 1;
        }
        if p.container == Container::Flac && !matches!(p.identity, Identity::FlacMd5(_)) {
            flac_zero_md5 += 1;
        }
        if p.container == Container::Mpeg {
            mp3 += 1;
            if p.stream.total_samples.is_some() && p.stream.encoder_delay.is_some() {
                mp3_exact += 1;
            }
        }
    }
    writeln!(w, "\nAudio")?;
    writeln!(w, "  sample rates             {}", counts(&rates))?;
    writeln!(w, "  bit depths               {}", counts(&depths))?;
    writeln!(w, "  channels                 {}", counts(&chans))?;
    writeln!(w, "  FLAC without STREAMINFO MD5  {flac_zero_md5}")?;
    writeln!(w, "  MP3 with LAME gapless info   {mp3_exact} of {mp3}")?;

    // Tag blocks and keys.
    let mut blocks: BTreeMap<String, usize> = BTreeMap::new();
    let mut keys: BTreeMap<String, usize> = BTreeMap::new();
    let mut untagged = 0;
    for (_, p) in &ok {
        let mut seen: HashSet<String> = HashSet::new();
        let mut any = false;
        for b in &p.bags {
            if b.entries.is_empty() && b.pictures.is_empty() {
                continue;
            }
            any = true;
            *blocks.entry(format_label(b.format)).or_default() += 1;
            for e in &b.entries {
                seen.insert(format!("{} {}", format_label(b.format), key_label(b.format, &e.key)));
            }
        }
        if !any {
            untagged += 1;
        }
        for k in seen {
            *keys.entry(k).or_default() += 1;
        }
    }
    writeln!(w, "\nTag blocks (files carrying each)")?;
    writeln!(w, "  {}, no tags {untagged}", counts(&blocks))?;

    // Field coverage through the model.
    let tracks: Vec<Track> = ok.iter().map(|(_, p)| Track::from_tags(&p.bags)).collect();
    let n = tracks.len();
    let c = |f: &dyn Fn(&Track) -> bool| pct(tracks.iter().filter(|t| f(t)).count(), n);
    writeln!(w, "\nFields (tracks that have them)")?;
    for (label, line) in [
        ("title", c(&|t| t.title.is_some())),
        ("artist", c(&|t| t.artist.is_some())),
        ("several artists", c(&|t| t.artists.len() > 1)),
        ("album", c(&|t| t.album.is_some())),
        ("album artist", c(&|t| t.album_artist.is_some())),
        ("track number", c(&|t| t.track_number.is_some())),
        ("track total", c(&|t| t.track_total.is_some())),
        ("disc number", c(&|t| t.disc_number.is_some())),
        ("disc total", c(&|t| t.disc_total.is_some())),
        ("disc subtitle", c(&|t| t.disc_subtitle.is_some())),
        ("date", c(&|t| t.date.is_some())),
        ("original date", c(&|t| t.original_date.is_some())),
        ("genre", c(&|t| !t.genres.is_empty())),
        ("compilation flag", c(&|t| t.compilation)),
        ("sort names", c(&|t| t.sort.artist.is_some() || t.sort.album_artist.is_some())),
        ("MusicBrainz release", c(&|t| t.mbid.release.is_some())),
        ("MusicBrainz recording", c(&|t| t.mbid.recording.is_some())),
        ("ReplayGain track", c(&|t| t.replay_gain.track_gain.is_some())),
        ("ReplayGain album", c(&|t| t.replay_gain.album_gain.is_some())),
        ("lyrics", c(&|t| t.lyrics.is_some())),
        ("synced lyrics", c(&|t| t.lyrics.as_ref().is_some_and(|l| l.synced))),
        ("embedded picture", c(&|t| t.has_picture)),
    ] {
        writeln!(w, "  {label:<24} {line}")?;
    }
    // Tags present that the model could not use: empty, zero, a flag set to
    // no, an id that is not a UUID. Treated as absent; listed so a gap in the
    // counts above is explained, not guessed.
    let mut unread: BTreeMap<&str, usize> = BTreeMap::new();
    for ((_, p), t) in ok.iter().zip(&tracks) {
        for label in cdrack_core::model::tagged_but_unread(&p.bags, t) {
            *unread.entry(label).or_default() += 1;
        }
    }
    writeln!(
        w,
        "  tagged but empty, zero or not understood: {}",
        if unread.is_empty() { "none".into() } else { counts(&unread) }
    )?;

    // Disc patterns.
    let mut disc_forms: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, p) in &ok {
        let raw = p
            .bags
            .iter()
            .find_map(|b: &TagBag| b.first(if b.format.is_id3v2() { &["TPOS"] } else { &["DISCNUMBER", "DISC"] }));
        let form = match raw {
            None => "absent",
            Some(v) if v.contains('/') => "n/total",
            Some(v) if v.trim().bytes().all(|b| b.is_ascii_digit()) => "n",
            Some(_) => "other",
        };
        *disc_forms.entry(form).or_default() += 1;
    }
    let mut dirs: HashSet<&str> = HashSet::new();
    for f in &walked.audio {
        if let Some((d, _)) = f.rel.rsplit_once('/') {
            dirs.insert(d);
        }
    }
    let disc_dirs = dirs
        .iter()
        .filter(|d| {
            let last = d.rsplit('/').next().unwrap_or(d);
            disc_marker(last).is_some() || strip_disc_suffix(last).1.is_some()
        })
        .count();
    let title_suffix =
        tracks.iter().filter(|t| t.album.as_deref().is_some_and(|a| strip_disc_suffix(a).1.is_some())).count();
    // Leftover tags (phase 2 step 5 cleans them up, with the owner).
    let kind = |c: Container| match c {
        Container::Flac => "FLAC",
        Container::Mpeg => "MP3",
        Container::Mp4 => "M4A",
        Container::Ogg => "Ogg",
        Container::Unknown => "other",
    };
    let tag = |f: TagFormat| match f {
        TagFormat::Vorbis => "Vorbis",
        TagFormat::Id3v2(_) => "ID3v2",
        TagFormat::Id3v1 => "ID3v1",
        TagFormat::Ape => "APE",
        TagFormat::Mp4 => "MP4",
    };
    let mut per_kind: BTreeMap<String, (usize, BTreeMap<&str, [usize; 3]>)> = BTreeMap::new();
    let (mut no_own, mut differing, mut by_container) = (0, 0, BTreeMap::<&str, usize>::new());
    for (_, p) in &ok {
        *by_container.entry(kind(p.container)).or_default() += 1;
        let own = p.bags.iter().find(|b| leftovers::is_own(p.container, b.format));
        let lefts: Vec<&TagBag> = p.bags.iter().filter(|b| !leftovers::is_own(p.container, b.format)).collect();
        if lefts.is_empty() {
            continue;
        }
        if own.is_none() {
            no_own += 1;
        }
        let mut differs = false;
        for l in lefts {
            let e = per_kind.entry(format!("{} with {}", kind(p.container), tag(l.format))).or_default();
            e.0 += 1;
            for (field, a) in leftovers::compare(own, l) {
                let slot = match a {
                    Agreement::Agrees => 0,
                    Agreement::Adds => 1,
                    Agreement::Conflicts => 2,
                };
                differs |= slot > 0;
                e.1.entry(field.name()).or_default()[slot] += 1;
            }
        }
        differing += usize::from(differs);
    }
    writeln!(w, "\nLeftover tags (each file's own tag: Vorbis in FLAC, ID3v2 in MP3)")?;
    if per_kind.is_empty() {
        writeln!(w, "  none")?;
    }
    for (label, (files, fields)) in &per_kind {
        let of = label.split(' ').next().and_then(|k| by_container.get(k)).copied().unwrap_or(0);
        writeln!(w, "  {label:<24} {files} of {of} files")?;
        let line: Vec<String> = fields.iter().map(|(f, [a, b, c])| format!("{f} {a}/{b}/{c}")).collect();
        if !line.is_empty() {
            writeln!(w, "    fields agree/add/conflict: {}", line.join(", "))?;
        }
    }
    if !per_kind.is_empty() {
        writeln!(w, "  without an own tag (a leftover is the only tag)  {no_own} files")?;
        writeln!(w, "  where a leftover adds or conflicts  {differing} files")?;
    }

    writeln!(w, "\nDiscs")?;
    writeln!(w, "  disc number written as   {}", counts(&disc_forms))?;
    writeln!(w, "  disc folders             {disc_dirs} of {} folders with audio", dirs.len())?;
    writeln!(w, "  album titles with a disc suffix  {title_suffix} tracks")?;

    // Albums.
    let placed: Vec<Placed> = ok.iter().zip(&tracks).map(|((path, _), track)| Placed { path, track }).collect();
    let albums = album::group(&placed);
    let mut disc_hist: BTreeMap<String, usize> = BTreeMap::new();
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    let mut issues: BTreeMap<&str, usize> = BTreeMap::new();
    let mut families: HashMap<&str, usize> = HashMap::new();
    let mut sizes: Vec<usize> = Vec::new();
    let (mut folder_cover, mut embedded_cover, mut no_cover) = (0, 0, 0);
    let image_dirs: HashSet<String> =
        walked.images.keys().map(|d| if d.is_empty() { "0".into() } else { format!("0/{d}") }).collect();
    for a in &albums {
        let discs = a.discs.len();
        *disc_hist.entry(if discs >= 4 { "4+".into() } else { discs.to_string() }).or_default() += 1;
        *kinds
            .entry(match a.artist {
                AlbumArtist::Tagged(_) => "tagged",
                AlbumArtist::TrackArtist(_) => "one track artist",
                AlbumArtist::Various => "various",
            })
            .or_default() += 1;
        for i in &a.issues {
            *issues
                .entry(match i {
                    Issue::MissingDiscs(_) => "missing discs",
                    Issue::MissingTracks { .. } => "missing tracks",
                    Issue::DuplicatePosition { .. } => "duplicate positions",
                    Issue::DiscTotalsDisagree => "disc totals disagree",
                    Issue::DiscsFromFolders => "discs from folders or titles",
                    Issue::UnnumberedTracks(_) => "unnumbered tracks",
                    Issue::SameReleaseElsewhere => "same release in another folder",
                })
                .or_default() += 1;
        }
        *families.entry(a.family.as_str()).or_default() += 1;
        let members: Vec<usize> = a.discs.iter().flat_map(|d| d.tracks.iter().copied()).collect();
        sizes.push(members.len());
        let mut album_dirs: Vec<String> = vec![a.family.clone()];
        album_dirs
            .extend(members.iter().map(|&i| ok[i].0.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default()));
        if album_dirs.iter().any(|d| image_dirs.contains(d)) {
            folder_cover += 1;
        } else if members.iter().any(|&i| tracks[i].has_picture) {
            embedded_cover += 1;
        } else {
            no_cover += 1;
        }
    }
    sizes.sort_unstable();
    writeln!(w, "\nAlbums (grouping rules, AGENTS.md decision 27)")?;
    writeln!(w, "  albums                   {}", albums.len())?;
    writeln!(w, "  by number of discs       {}", counts(&disc_hist))?;
    writeln!(w, "  album artist             {}", counts(&kinds))?;
    writeln!(w, "  compilations             {}", albums.iter().filter(|a| a.compilation).count())?;
    writeln!(w, "  with MusicBrainz release {}", albums.iter().filter(|a| a.release.is_some()).count())?;
    writeln!(w, "  cover                    folder image {folder_cover}, embedded {embedded_cover}, none {no_cover}")?;
    if let (Some(min), Some(max)) = (sizes.first(), sizes.last()) {
        writeln!(w, "  tracks per album         min {min}, median {}, max {max}", sizes[sizes.len() / 2])?;
    }
    writeln!(w, "  single-track albums      {}", sizes.iter().filter(|&&s| s == 1).count())?;
    writeln!(w, "  folders holding 2+ albums {}", families.values().filter(|&&n| n > 1).count())?;
    // Copies of one album in several folders (a FLAC and an MP3 tree): the
    // same title and album artist, without a release id to prove it. These
    // stay separate albums, so the owner should know how many there are.
    let mut same: HashMap<(String, String), Vec<&album::Album>> = HashMap::new();
    for a in &albums {
        let artist = match &a.artist {
            AlbumArtist::Tagged(s) | AlbumArtist::TrackArtist(s) => fold(s),
            AlbumArtist::Various => String::new(),
        };
        same.entry((a.title.as_deref().map(fold).unwrap_or_default(), artist)).or_default().push(a);
    }
    let groups: Vec<&Vec<&album::Album>> = same.values().filter(|g| g.len() > 1).collect();
    writeln!(
        w,
        "  same title + artist in 2+ folders  {} albums, {} copies",
        groups.len(),
        groups.iter().map(|g| g.len()).sum::<usize>()
    )?;
    // Are they copies, or one album split over folders CDRack did not read
    // as disc folders? Sibling folders with disc numbers apart point at the
    // second. Folder names show as shapes only (see `shape`).
    let (mut siblings, mut apart) = (0, 0);
    let mut shapes: BTreeMap<String, usize> = BTreeMap::new();
    for g in &groups {
        let parent = |a: &album::Album| a.family.rsplit_once('/').map_or(String::new(), |(p, _)| p.to_string());
        if g.iter().all(|a| parent(a) == parent(g[0])) {
            siblings += 1;
        }
        let mut seen = HashSet::new();
        if g.iter().flat_map(|a| a.discs.iter().map(|d| d.number)).all(|n| seen.insert(n)) {
            apart += 1;
        }
        for a in g.iter() {
            let last = a.family.rsplit_once('/').map_or(a.family.as_str(), |(_, l)| l);
            *shapes.entry(shape(last)).or_default() += 1;
        }
    }
    if !groups.is_empty() {
        writeln!(w, "    in sibling folders     {siblings} of {} groups", groups.len())?;
        writeln!(w, "    disc numbers apart     {apart} of {} groups (one album split, not copies)", groups.len())?;
        writeln!(w, "    folder name shapes     {}", counts(&shapes))?;
    }
    // Albums with missing discs: what their folders look like.
    let mut missing_shapes: BTreeMap<String, usize> = BTreeMap::new();
    for a in albums.iter().filter(|a| a.issues.iter().any(|i| matches!(i, Issue::MissingDiscs(_)))) {
        let last = a.family.rsplit_once('/').map_or(a.family.as_str(), |(_, l)| l);
        *missing_shapes.entry(shape(last)).or_default() += 1;
    }
    if !missing_shapes.is_empty() {
        writeln!(w, "  missing-disc album folder shapes  {}", counts(&missing_shapes))?;
    }
    let tops: HashSet<&str> = walked.audio.iter().filter_map(|f| f.rel.split_once('/').map(|(t, _)| t)).collect();
    writeln!(w, "  top-level folders with audio {}", tops.len())?;
    writeln!(w, "  issues (albums)          {}", counts(&issues))?;

    writeln!(w, "\nTag keys (files carrying each; names outside a plain allowlist show as <other>)")?;
    for (k, v) in &keys {
        writeln!(w, "  {k:<44} {v}")?;
    }
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_labels_never_leak_descriptions() {
        let id3 = TagFormat::Id3v2(4);
        assert_eq!(key_label(id3, "TPE1"), "TPE1");
        assert_eq!(key_label(id3, "TXXX:MusicBrainz Album Id"), "TXXX:MusicBrainz Album Id");
        assert_eq!(key_label(id3, "TXXX:Notes for Anna's birthday!"), "TXXX:<other>");
        assert_eq!(key_label(id3, "COMM:eng:my private description"), "COMM");
        assert_eq!(key_label(id3, "USLT:eng:"), "USLT");
        assert_eq!(key_label(id3, "UFID:http://musicbrainz.org"), "UFID:musicbrainz");
        assert_eq!(key_label(id3, "UFID:mailto:someone@example.com"), "UFID:<other>");
        assert_eq!(key_label(TagFormat::Vorbis, "Album Artist"), "ALBUM ARTIST");
        assert_eq!(key_label(TagFormat::Vorbis, "Jan's €"), "<other>");
        assert_eq!(key_label(TagFormat::Mp4, "\u{a9}nam"), "@nam");
        assert_eq!(
            key_label(TagFormat::Mp4, "----:com.apple.iTunes:MusicBrainz Album Id"),
            "----:MusicBrainz Album Id"
        );
        assert_eq!(key_label(TagFormat::Vorbis, &"X".repeat(41)), "<other>");
    }
}

#[cfg(test)]
mod shape_tests {
    use super::shape;

    #[test]
    fn folder_shapes_hide_words_but_keep_disc_markers() {
        assert_eq!(shape("My Album (Disc 2)"), "A A (disc 9)");
        assert_eq!(shape("Greatest Hits Part One"), "A A part one");
        assert_eq!(shape("Live 1999 - CD 01"), "A 9 - cd 9");
        assert_eq!(shape("Ægir's Sång"), "A'A A");
    }
}
