//! The file writer on real FLAC and MP3 bytes (phase 2 step 5): written
//! fields read back as intended, everything else stays (comments in order,
//! pictures, a FLAC's leading ID3v2 tag, MP3 tails, the audio), ID3v2.3
//! stays 2.3 and its limits are refused, a clear a leftover tag would undo
//! is refused, covers, and undo restores the original bytes exactly.

mod common;

use cdrack_core::model::Track;
use cdrack_core::overlay::{Field, Value};
use cdrack_core::tags::TagFormat;
use cdrack_server::probe;
use cdrack_server::write::{self, WriteError};
use common::audio;

const FRAMES: usize = 44_100;

fn text(s: &str) -> Option<Value> {
    Some(Value::Text(s.into()))
}

fn list(v: &[&str]) -> Option<Value> {
    Some(Value::List(v.iter().map(|s| s.to_string()).collect()))
}

fn track(bytes: &[u8]) -> (Track, probe::Probe) {
    let p = probe::probe_bytes(bytes).unwrap();
    (Track::from_tags(&p.bags), p)
}

fn flac() -> Vec<u8> {
    audio::flac(
        1,
        FRAMES,
        &[
            ("TITLE", "One"),
            ("MY_CUSTOM", "keep me"),
            ("ARTIST", "A"),
            ("ALBUM", "Rec"),
            ("DISCNUMBER", "1/2"),
            ("COMMENT", "also keep"),
        ],
        Some(&audio::jpeg([200, 10, 10])),
    )
}

/// An ID3v2.3 tag with Latin-1 text frames (sizes are plain big-endian).
fn id3v23(frames: &[(&str, &str)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (id, t) in frames {
        let mut p = vec![0u8];
        p.extend(t.as_bytes());
        body.extend(id.as_bytes());
        body.extend((p.len() as u32).to_be_bytes());
        body.extend([0, 0]);
        body.extend(p);
    }
    let n = body.len();
    let mut tag = b"ID3\x03\x00\x00".to_vec();
    tag.extend([(n >> 21) as u8 & 0x7f, (n >> 14) as u8 & 0x7f, (n >> 7) as u8 & 0x7f, n as u8 & 0x7f]);
    tag.extend(body);
    tag
}

fn id3v1_tail() -> Vec<u8> {
    let mut t = b"TAG".to_vec();
    for s in ["One", "A", "Rec"] {
        let mut f = s.as_bytes().to_vec();
        f.resize(30, 0);
        t.extend(f);
    }
    t.extend(b"1999");
    t.extend([0u8; 28]);
    t.extend([0, 1, 17]);
    t
}

#[test]
fn flac_fields_are_written_and_the_rest_stays() {
    let original = flac();
    let p = write::prepare(
        &original,
        &[
            (Field::Title, text("Uno")),
            (Field::Artists, list(&["A", "B"])),
            (Field::DiscNumber, Some(Value::Number(2))),
        ],
        None,
    )
    .unwrap();
    let (t, after) = track(&p.new);
    assert_eq!(t.title.as_deref(), Some("Uno"));
    assert_eq!(t.artists, ["A", "B"]);
    assert_eq!((t.disc_number, t.disc_total), (Some(2), Some(2)), "the total from 1/2 is kept");
    let (_, before) = track(&original);
    assert_eq!(after.identity, before.identity);
    let vorbis = after.bags.iter().find(|b| b.format == TagFormat::Vorbis).unwrap();
    let keys: Vec<&str> = vorbis.entries.iter().map(|e| e.key.as_str()).collect();
    let others: Vec<&str> = keys.iter().copied().filter(|k| ["MY_CUSTOM", "ALBUM", "COMMENT"].contains(k)).collect();
    assert_eq!(others, ["MY_CUSTOM", "ALBUM", "COMMENT"], "untouched comments keep their order: {keys:?}");
    assert_eq!(vorbis.pictures, before.bags.iter().find(|b| b.format == TagFormat::Vorbis).unwrap().pictures);
    // The journaled region is everything before the audio frames.
    assert_eq!(p.head_before, original[..write::flac_audio_offset(&original).unwrap()]);
}

/// Decision 100: comments with an empty value (`COMMENT=`), which lofty
/// leaves out when it saves, stay where they were; so does a file made
/// only of them besides the written field.
#[test]
fn empty_comments_stay() {
    let original = audio::flac(
        1,
        FRAMES,
        &[("TITLE", "One"), ("COMMENT", ""), ("ARTIST", "A"), ("DESCRIPTION", ""), ("ALBUM", "Rec")],
        None,
    );
    let p = write::prepare(&original, &[(Field::Title, text("Uno"))], None).unwrap();
    let (t, after) = track(&p.new);
    assert_eq!(t.title.as_deref(), Some("Uno"));
    let vorbis = after.bags.iter().find(|b| b.format == TagFormat::Vorbis).unwrap();
    let entries: Vec<(&str, &str)> = vorbis.entries.iter().map(|e| (e.key.as_str(), e.value.as_str())).collect();
    assert_eq!(entries, [("TITLE", "Uno"), ("COMMENT", ""), ("ARTIST", "A"), ("DESCRIPTION", ""), ("ALBUM", "Rec")]);
    assert_eq!(after.identity, track(&original).1.identity);
    undo_restores(&p, &original);

    let only = audio::flac(1, FRAMES, &[("COMMENT", "")], None);
    let p = write::prepare(&only, &[(Field::Title, text("New"))], None).unwrap();
    let (_, after) = track(&p.new);
    let vorbis = after.bags.iter().find(|b| b.format == TagFormat::Vorbis).unwrap();
    let entries: Vec<(&str, &str)> = vorbis.entries.iter().map(|e| (e.key.as_str(), e.value.as_str())).collect();
    assert_eq!(entries, [("COMMENT", ""), ("TITLE", "New")]);
}

#[test]
fn a_leading_id3v2_tag_on_a_flac_stays_byte_for_byte() {
    let lead = audio::id3v24(&[("TIT2", "Old title"), ("TSST", "Leftover subtitle")], None);
    let mut original = lead.clone();
    original.extend(flac());
    let p = write::prepare(&original, &[(Field::Title, text("New"))], None).unwrap();
    assert_eq!(&p.new[..lead.len()], &lead[..]);
    assert_eq!(track(&p.new).0.title.as_deref(), Some("New"), "Vorbis wins over the leading tag");

    // Clearing a field the leftover still holds would not clear it: refused.
    let e = write::prepare(&original, &[(Field::DiscSubtitle, None)], None);
    let Err(WriteError::Verify(why)) = e else { panic!("expected a refused check, got {:?}", e.err()) };
    assert!(why.contains("leftover"), "{why}");
}

#[test]
fn mp3_tails_and_id3v24_lists() {
    let mut original = audio::id3v24(&[("TIT2", "One"), ("TPE1", "A"), ("TALB", "Rec"), ("TCON", "Rock")], None);
    original.extend(audio::mp3_audio(2, FRAMES));
    original.extend(id3v1_tail());
    let p = write::prepare(
        &original,
        &[(Field::Artists, list(&["A", "B"])), (Field::Genres, list(&["Rock", "Pop"]))],
        None,
    )
    .unwrap();
    let (t, _) = track(&p.new);
    assert_eq!(t.artists, ["A", "B"]);
    assert_eq!(t.genres, ["Rock", "Pop"]);
    // Clearing the title: the ID3v1 tail still says "One", so the file would
    // still read it. Refused, nothing written.
    let e = write::prepare(&original, &[(Field::Title, None)], None);
    assert!(matches!(e, Err(WriteError::Verify(ref w)) if w.contains("leftover")), "{:?}", e.err());
    let n = original.len();
    assert_eq!(p.new[p.new.len() - 128..], original[n - 128..], "the ID3v1 tail is untouched");
}

#[test]
fn id3v23_stays_23_and_its_limits_are_refused() {
    let mut original = id3v23(&[("TIT2", "One"), ("TPE1", "A"), ("TYER", "1999")]);
    original.extend(audio::mp3_audio(3, FRAMES));
    let p = write::prepare(
        &original,
        &[(Field::Title, text("Uno")), (Field::Date, text("2001-05-17")), (Field::DiscSubtitle, text("Live"))],
        None,
    )
    .unwrap();
    let (t, after) = track(&p.new);
    assert!(after.bags.iter().any(|b| b.format == TagFormat::Id3v2(3)), "still ID3v2.3");
    assert_eq!(t.title.as_deref(), Some("Uno"));
    assert_eq!(t.date.as_deref(), Some("2001-05-17"));
    assert_eq!(t.disc_subtitle.as_deref(), Some("Live"));
    let e = write::prepare(&original, &[(Field::Artists, list(&["A", "B"]))], None);
    assert!(matches!(e, Err(WriteError::Refused(ref w)) if w.contains("ID3v2.4")), "{:?}", e.err());
}

#[test]
fn covers_go_in_as_the_front_cover() {
    let cover = audio::jpeg([10, 200, 10]);
    let hash = "a".repeat(64);
    let p = write::prepare(&flac(), &[(Field::Cover, Some(Value::Text(hash.clone())))], Some(&cover)).unwrap();
    let (_, after) = track(&p.new);
    let pics = &after.bags.iter().find(|b| b.format == TagFormat::Vorbis).unwrap().pictures;
    assert_eq!(pics.iter().filter(|p| p.kind == 3).map(|p| p.len).collect::<Vec<_>>(), [cover.len()]);

    let mut mp3 = audio::id3v24(&[("TIT2", "One")], None);
    mp3.extend(audio::mp3_audio(4, FRAMES));
    let p = write::prepare(&mp3, &[(Field::Cover, Some(Value::Text(hash)))], Some(&cover)).unwrap();
    let (_, after) = track(&p.new);
    let pics: Vec<_> = after.bags.iter().flat_map(|b| b.pictures.clone()).collect();
    assert_eq!(pics.len(), 1);
    assert_eq!((pics[0].kind, pics[0].len), (3, cover.len()));
}

#[test]
fn a_write_lands_atomically_and_undo_restores_the_exact_bytes() {
    let dir = std::env::temp_dir().join(format!("cdrack-write-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    for (name, original) in [
        ("a.flac", flac()),
        ("b.mp3", {
            let mut m = audio::id3v24(&[("TIT2", "One")], None);
            m.extend(audio::mp3_audio(5, FRAMES));
            m.extend(id3v1_tail());
            m
        }),
    ] {
        let path = dir.join(name);
        std::fs::write(&path, &original).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        let mtime = cdrack_server::walk::mtime_ns(&meta);
        assert!(matches!(write::read_checked(&path, meta.len(), mtime + 1), Err(WriteError::Changed)));
        let read = write::read_checked(&path, meta.len(), mtime).unwrap();
        let p = write::prepare(&read, &[(Field::Title, text("Uno"))], None).unwrap();
        let temp = write::temp_path(&path);
        write::replace(&path, &temp, &p.new).unwrap();
        assert!(!temp.exists(), "no temporary file left behind");
        let on_disk = std::fs::read(&path).unwrap();
        assert_eq!(on_disk, p.new);

        let restored = write::undo_bytes(
            p.container,
            &on_disk,
            &p.head_before,
            &p.head_after_sha256,
            &p.tail_before,
            p.tail_after_len,
        )
        .unwrap();
        write::verify_undo(&on_disk, &restored, &p.tags_before).unwrap();
        assert_eq!(restored, original, "{name}: undo gives the original bytes back");
        // An undo against a file changed since is refused.
        assert!(matches!(
            write::undo_bytes(
                p.container,
                &original,
                &p.head_before,
                &p.head_after_sha256,
                &p.tail_before,
                p.tail_after_len
            ),
            Err(WriteError::Changed)
        ));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An APEv2 tag (footer only, as MP3Gain writes it).
fn ape(items: &[(&str, &str)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (k, v) in items {
        body.extend((v.len() as u32).to_le_bytes());
        body.extend(0u32.to_le_bytes());
        body.extend(k.as_bytes());
        body.push(0);
        body.extend(v.as_bytes());
    }
    let mut out = body.clone();
    out.extend(b"APETAGEX");
    out.extend(2000u32.to_le_bytes());
    out.extend(((body.len() + 32) as u32).to_le_bytes());
    out.extend((items.len() as u32).to_le_bytes());
    out.extend(0u32.to_le_bytes());
    out.extend([0u8; 8]);
    out
}

fn undo_restores(p: &write::Prepared, original: &[u8]) {
    let back =
        write::undo_bytes(p.container, &p.new, &p.head_before, &p.head_after_sha256, &p.tail_before, p.tail_after_len)
            .unwrap();
    write::verify_undo(&p.new, &back, &p.tags_before).unwrap();
    assert_eq!(back, original, "undo gives the original bytes back");
}

#[test]
fn cleanup_removes_a_flacs_leading_id3v2_after_copying_what_only_it_has() {
    let lead = audio::id3v24(&[("TIT2", "One"), ("TALB", "Other album"), ("TPE2", "Album Artist")], None);
    let mut original = lead.clone();
    original.extend(flac());
    let before = cdrack_core::model::Track::from_tags(&probe::probe_bytes(&original).unwrap().bags);
    let p =
        write::prepare_cleanup(&original, &[(Field::AlbumArtists, Value::List(vec!["Album Artist".into()]))], false)
            .unwrap();
    assert_eq!(&p.new[..4], b"fLaC", "the leading tag is gone");
    let (t, after) = track(&p.new);
    assert!(after.bags.iter().all(|b| b.format == TagFormat::Vorbis));
    assert_eq!(t.album_artists, ["Album Artist"], "copied in first");
    assert_eq!(t.album, before.album, "the own tag's album wins");
    undo_restores(&p, &original);

    // A copy that would change what the file reads is caught: here the
    // copy is missing, so the album artist would disappear.
    let e = write::prepare_cleanup(&original, &[], false);
    assert!(matches!(e, Err(WriteError::Verify(ref w)) if w.contains("Album artists")), "{:?}", e.err());
}

#[test]
fn cleanup_strips_ape_and_id3v1_tails_and_keeps_mp3gain_when_asked() {
    let mut original = audio::id3v24(&[("TIT2", "One"), ("TPE1", "A"), ("TALB", "Rec")], None);
    original.extend(audio::mp3_audio(6, FRAMES));
    let audio_end = original.len();
    original.extend(ape(&[("DISC", "2"), ("MP3GAIN_UNDO", "+001,+001,N")]));
    original.extend(id3v1_tail());

    // The copies, as the service plans them from the tags.
    let copies = |keep_ape: bool| {
        let bags = probe::probe_bytes(&original).unwrap().bags;
        let own = bags.iter().find(|b| b.format.is_id3v2());
        let lefts: Vec<&cdrack_core::tags::TagBag> =
            bags.iter().filter(|b| !(b.format.is_id3v2() || (keep_ape && b.format == TagFormat::Ape))).collect();
        cdrack_core::leftovers::cleanup(own, &lefts, &[]).copies
    };

    // MP3Gain's APE stays: only the ID3v1 tail goes, its year, track number
    // and genre copied in first.
    let p = write::prepare_cleanup(&original, &copies(true), false).unwrap();
    let (t, after) = track(&p.new);
    assert!(after.bags.iter().any(|b| b.format == TagFormat::Ape));
    assert!(!after.bags.iter().any(|b| b.format == TagFormat::Id3v1));
    assert_eq!(
        (t.track_number, t.date.as_deref(), t.genres.clone()),
        (Some(1), Some("1999"), vec!["Rock".to_string()])
    );
    undo_restores(&p, &original);

    // Both go; the disc number only APE had is copied in too.
    let p = write::prepare_cleanup(&original, &copies(false), true).unwrap();
    let (t, after) = track(&p.new);
    assert!(after.bags.iter().all(|b| b.format.is_id3v2()), "{:?}", after.bags);
    assert_eq!(t.disc_number, Some(2));
    let h = write::id3_len(&original);
    assert_eq!(&p.new[write::id3_len(&p.new)..], &original[h..audio_end], "the audio, nothing after it");
    // Without the copies, the cleanup refuses: the file would read less.
    assert!(matches!(write::prepare_cleanup(&original, &[], true), Err(WriteError::Verify(_))));
    undo_restores(&p, &original);
}
