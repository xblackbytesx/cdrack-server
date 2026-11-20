//! Browse and search over real scanned files, through the router: what a
//! reader sees, what they never see (another library), multi-disc albums,
//! filters, sorting, search with accents, prefixes and typos, covers.

mod common;

use axum::http::StatusCode;
use cdrack_server::{accounts, libraries, scan};
use common::audio;
use common::web::Browser;

struct Setup {
    db: common::Db,
    reader: Browser,
    base: std::path::PathBuf,
    open_lib: i64,
}

fn flac(seed: u32, tags: &[(&str, &str)], cover: Option<&[u8]>) -> Vec<u8> {
    audio::flac(seed, 4410, tags, cover)
}

async fn setup() -> Option<Setup> {
    let db = common::Db::new().await?;
    let base = std::env::temp_dir().join(format!("cdrack-browse-{}", uuid::Uuid::new_v4().simple()));
    let open = base.join("open");
    let closed = base.join("closed");
    let put = |root: &std::path::Path, rel: &str, bytes: Vec<u8>| {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    };
    let nl = |disc: &str, n: &str, title: &str, sub: &str| {
        let mut t = vec![
            ("TITLE", title.to_string()),
            ("ARTIST", "Élodie Banks".to_string()),
            ("ALBUMARTIST", "Élodie Banks".to_string()),
            ("ALBUM", "Northern Lights".to_string()),
            ("TRACKNUMBER", n.to_string()),
            ("DISCNUMBER", disc.to_string()),
            ("DISCTOTAL", "2".to_string()),
            ("DATE", "1997".to_string()),
            ("GENRE", "Folk".to_string()),
        ];
        if !sub.is_empty() {
            t.push(("DISCSUBTITLE", sub.to_string()));
        }
        t
    };
    for (rel, seed, tags) in [
        ("Elodie/Northern Lights/CD1/01.flac", 1, nl("1", "1", "Aurora", "")),
        ("Elodie/Northern Lights/CD1/02.flac", 2, nl("1", "2", "Polar Night", "")),
        ("Elodie/Northern Lights/CD2/01.flac", 3, nl("2", "1", "Aurora (Live)", "Live")),
    ] {
        let tags: Vec<(&str, &str)> = tags.iter().map(|(k, v)| (*k, v.as_str())).collect();
        put(&open, rel, flac(seed, &tags, None));
    }
    put(&open, "Elodie/Northern Lights/cover.jpg", audio::jpeg([30, 60, 200]));
    let mut mp3 = audio::id3v24(
        &[
            ("TIT2", "Highway Song"),
            ("TPE1", "The Wanderers"),
            ("TALB", "Summer Tapes"),
            ("TRCK", "1"),
            ("TDRC", "2004"),
            ("TCON", "Rock"),
        ],
        Some(&audio::jpeg([200, 120, 20])),
    );
    mp3.extend(audio::mp3_audio(5, 4410));
    put(&open, "Wanderers/Summer Tapes/01.mp3", mp3);
    put(
        &closed,
        "Secret/01.flac",
        flac(
            9,
            &[("TITLE", "Hidden Track"), ("ARTIST", "Secret Artist"), ("ALBUM", "Secret Album")],
            Some(&audio::jpeg([1, 2, 3])),
        ),
    );

    let settings = db.state().scan;
    let open_lib = libraries::create(&db.pool, &settings.cache_dir, "Open", &[open.to_str().unwrap()]).await.unwrap();
    let closed_lib =
        libraries::create(&db.pool, &settings.cache_dir, "Closed", &[closed.to_str().unwrap()]).await.unwrap();
    for id in [open_lib, closed_lib] {
        scan::scan_library(&db.pool, id, &settings).await.unwrap();
    }
    let (reader, pass) = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap();
    libraries::grant(&db.pool, open_lib, reader.id).await.unwrap();
    let mut b = Browser::new(db.app());
    b.sign_in("kim", &pass).await;
    Some(Setup { db, reader: b, base, open_lib })
}

async fn id_of(db: &common::Db, sql: &str, name: &str) -> i64 {
    sqlx::query_scalar(sql).bind(name).fetch_one(&db.pool).await.unwrap()
}

#[tokio::test]
async fn browsing_shows_only_readable_music() {
    let Some(mut s) = setup().await else { return };
    let home = s.reader.get("/").await.body;
    assert!(home.contains("Northern Lights") && home.contains("Summer Tapes"), "{home}");
    assert!(!home.contains("Secret"), "another library never shows");
    assert!(home.contains("data-accent=\"#"), "the hero takes an album's accent");

    let albums = s.reader.get("/albums").await.body;
    assert!(albums.contains("2 albums") && !albums.contains("Secret Album"));
    let mp3 = s.reader.get("/albums?format=mp3").await.body;
    assert!(mp3.contains("Summer Tapes") && !mp3.contains("Northern Lights") && mp3.contains("1 album"));
    let nineties = s.reader.get("/albums?decade=1990").await.body;
    assert!(nineties.contains("Northern Lights") && !nineties.contains("Summer Tapes"));
    let rock = s.reader.get("/albums?genre=Rock").await.body;
    assert!(rock.contains("Summer Tapes") && !rock.contains("Northern Lights"));
    assert!(albums.contains("<option value=\"Folk\""), "genre facets");
    let by_title = s.reader.get("/albums?sort=title").await.body;
    assert!(by_title.find("Northern Lights").unwrap() < by_title.find("Summer Tapes").unwrap());
    let junk = s.reader.get("/albums?decade=abc&sort=nonsense&page=-4").await;
    assert_eq!(junk.status, StatusCode::OK, "bad parameters fall back to defaults");

    let secret = id_of(&s.db, "SELECT id FROM albums WHERE title = $1", "Secret Album").await;
    assert_eq!(s.reader.get(&format!("/albums/{secret}")).await.status, StatusCode::NOT_FOUND);
    let secret_artist = id_of(&s.db, "SELECT id FROM artists WHERE name = $1", "Secret Artist").await;
    assert_eq!(s.reader.get(&format!("/artists/{secret_artist}")).await.status, StatusCode::NOT_FOUND);
    let secret_hash: String = sqlx::query_scalar(
        "SELECT c.hash FROM albums a JOIN covers c ON c.id = a.cover_id WHERE a.title = 'Secret Album'",
    )
    .fetch_one(&s.db.pool)
    .await
    .unwrap();
    assert_eq!(s.reader.get(&format!("/art/{secret_hash}/256")).await.status, StatusCode::NOT_FOUND);
    let _ = std::fs::remove_dir_all(&s.base);
    s.db.drop().await;
}

#[tokio::test]
async fn the_album_page_groups_by_disc() {
    let Some(mut s) = setup().await else { return };
    let id = id_of(&s.db, "SELECT id FROM albums WHERE title = $1", "Northern Lights").await;
    let page = s.reader.get(&format!("/albums/{id}")).await.body;
    let (one, two, live, aurora, polar, encore) = (
        page.find("Disc 1").unwrap(),
        page.find("Disc 2").unwrap(),
        page.find(">Live<").unwrap(),
        page.find(">Aurora<").unwrap(),
        page.find(">Polar Night<").unwrap(),
        page.find(">Aurora (Live)<").unwrap(),
    );
    assert!(one < aurora && aurora < polar && polar < two && two < live && live < encore, "{page}");
    assert!(page.contains("1997") && page.contains("3 tracks") && page.contains("FLAC"));
    assert!(page.contains("data-accent=\"#") && page.contains("/512\""), "accent and a 512 px cover");
    let artist = id_of(&s.db, "SELECT id FROM artists WHERE name = $1", "Élodie Banks").await;
    assert!(page.contains(&format!("href=\"/artists/{artist}\"")));
    assert!(!page.contains("class=\"track-artist\""), "same artist as the album: not repeated");

    // A one-disc album has no disc headings.
    let single = id_of(&s.db, "SELECT id FROM albums WHERE title = $1", "Summer Tapes").await;
    assert!(!s.reader.get(&format!("/albums/{single}")).await.body.contains("class=\"disc-heading\""));

    // Covers: served to readers, cached forever, valid sizes only.
    let hash: String =
        sqlx::query_scalar("SELECT c.hash FROM albums a JOIN covers c ON c.id = a.cover_id WHERE a.id = $1")
            .bind(id)
            .fetch_one(&s.db.pool)
            .await
            .unwrap();
    let r = s.reader.get(&format!("/art/{hash}/256")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-type").as_deref(), Some("image/jpeg"));
    assert!(r.header("cache-control").unwrap().contains("immutable"));
    assert_eq!(s.reader.get(&format!("/art/{hash}/300")).await.status, StatusCode::NOT_FOUND);
    assert_eq!(s.reader.get("/art/../../etc/passwd/256").await.status, StatusCode::NOT_FOUND);

    // The cache may be deleted: the next scan makes the thumbnails again.
    let cache = s.db.state().scan.cache_dir;
    std::fs::remove_dir_all(cache.join("art")).unwrap();
    assert_eq!(s.reader.get(&format!("/art/{hash}/256")).await.status, StatusCode::NOT_FOUND);
    scan::scan_library(&s.db.pool, s.open_lib, &s.db.state().scan).await.unwrap();
    assert_eq!(s.reader.get(&format!("/art/{hash}/256")).await.status, StatusCode::OK);
    let _ = std::fs::remove_dir_all(&s.base);
    s.db.drop().await;
}

#[tokio::test]
async fn artists_list_and_page() {
    let Some(mut s) = setup().await else { return };
    let list = s.reader.get("/artists").await.body;
    let (e, w) = (list.find("Élodie Banks").unwrap(), list.find("The Wanderers").unwrap());
    assert!(e < w, "sorted by sort name: 'The Wanderers' under W");
    assert!(!list.contains("Secret Artist"));
    let id = id_of(&s.db, "SELECT id FROM artists WHERE name = $1", "Élodie Banks").await;
    let page = s.reader.get(&format!("/artists/{id}")).await.body;
    assert!(page.contains("Northern Lights") && page.contains("1 album") && page.contains("3 tracks"));
    let _ = std::fs::remove_dir_all(&s.base);
    s.db.drop().await;
}

#[tokio::test]
async fn search_forgives_accents_prefixes_and_typos() {
    let Some(mut s) = setup().await else { return };
    let results = |body: &str| body[body.find("id=\"search-results\"").unwrap()..].to_string();
    for (q, expect) in [
        ("elodie", "Élodie Banks"),
        ("ÉLODIE", "Élodie Banks"),
        ("north", "Northern Lights"),
        ("northrn lihgts", "Northern Lights"),
        ("polar", "Polar Night"),
        ("wanderers highway", "Highway Song"),
        ("wandrers", "The Wanderers"),
    ] {
        let body =
            s.reader.get(&format!("/search?q={}", common::web::form(&[("", q)]).trim_start_matches('='))).await.body;
        assert!(results(&body).contains(expect), "{q:?} should find {expect:?}:\n{}", results(&body));
    }
    let secret = s.reader.get("/search?q=secret").await.body;
    assert!(results(&secret).contains("Nothing found"), "another library never shows in search");
    let hidden = s.reader.get("/search?q=hidden").await.body;
    assert!(!hidden.contains("Hidden Track"));
    let empty = s.reader.get("/search?q=%21%21%21").await;
    assert_eq!(empty.status, StatusCode::OK);
    let weird = s.reader.get("/search?q=%27%29%3B%20DROP%20TABLE%20tracks%3B%20--").await;
    assert_eq!(weird.status, StatusCode::OK);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM tracks").fetch_one(&s.db.pool).await.unwrap();
    assert_eq!(n, 5);
    let _ = std::fs::remove_dir_all(&s.base);
    s.db.drop().await;
}
