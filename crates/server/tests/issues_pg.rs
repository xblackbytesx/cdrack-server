//! The owner's issues pages end to end (phase 2 step 4): albums to look at
//! into the editor, albums side by side, the same audio at two paths, and
//! missing tracks relinked by hand or purged; nobody else gets in.

mod common;

use std::path::PathBuf;

use axum::http::StatusCode;
use cdrack_core::overlay::{Field, FieldEdit, Value};
use cdrack_server::scan::{self, Outcome, Settings};
use cdrack_server::{accounts, changesets, libraries};
use common::audio;
use common::web::Browser;

const FRAMES: usize = 44_100;

struct Fixture {
    base: PathBuf,
    music: PathBuf,
    settings: Settings,
    library: i64,
    owner: Browser,
    owner_id: i64,
    reader: Browser,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn flac(seed: u32, title: &str, album: &str, n: &str) -> Vec<u8> {
    audio::flac(seed, FRAMES, &[("TITLE", title), ("ARTIST", "Artist A"), ("ALBUM", album), ("TRACKNUMBER", n)], None)
}

impl Fixture {
    fn put(&self, rel: &str, bytes: &[u8]) {
        let p = self.music.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    }

    async fn scan(&self, db: &common::Db) {
        assert!(matches!(scan::scan_library(&db.pool, self.library, &self.settings).await.unwrap(), Outcome::Done(_)));
    }
}

async fn setup(db: &common::Db) -> Fixture {
    let base = std::env::temp_dir().join(format!("cdrack-issues-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    let cache = base.join("cache");
    std::fs::create_dir_all(&music).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    let settings = Settings { cache_dir: cache, workers: 2 };
    let library =
        libraries::create(&db.pool, &db.state().scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    let (o, op) = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap();
    let (r, rp) = accounts::create(&db.pool, "sam", "Sam", true).await.unwrap();
    libraries::set_owner(&db.pool, library, Some(o.id)).await.unwrap();
    libraries::grant(&db.pool, library, r.id).await.unwrap();
    let mut owner = Browser::new(db.app());
    owner.sign_in("kim", &op).await;
    let mut reader = Browser::new(db.app());
    reader.sign_in("sam", &rp).await;
    let f = Fixture { base, music, settings, library, owner, owner_id: o.id, reader };
    f.put("A/Rec/01.flac", &flac(1, "One", "Rec", "1"));
    f.put("A/Rec/02.flac", &flac(2, "Two", "Rec", "2"));
    // The same album title and artist in another folder; and a copy of
    // track two's audio there.
    f.put("B/Rec/01.flac", &flac(3, "Uno", "Rec", "1"));
    f.put("B/Rec/02.flac", &flac(2, "Two", "Rec", "2"));
    f.scan(db).await;
    f
}

async fn id_at(db: &common::Db, path: &str) -> Option<i64> {
    sqlx::query_scalar("SELECT id FROM tracks WHERE path = $1 AND missing_since IS NULL")
        .bind(path)
        .fetch_optional(&db.pool)
        .await
        .unwrap()
}

async fn edit_title(db: &common::Db, f: &Fixture, track: i64, title: &str) {
    let cs = changesets::create(&db.pool, f.owner_id, f.library, None).await.unwrap();
    changesets::stage(&db.pool, f.owner_id, cs, &[(track, Field::Title, FieldEdit::Set(Value::Text(title.into())))])
        .await
        .unwrap();
    changesets::apply(&db.pool, &f.settings, f.owner_id, cs).await.unwrap();
}

#[tokio::test]
async fn the_issues_page_compares_and_leads_into_the_editor() {
    let Some(db) = common::Db::new().await else { return };
    let mut f = setup(&db).await;
    let page = f.owner.get(&format!("/libraries/{}/issues", f.library)).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Same album in several folders (1)"), "{}", page.body);
    assert!(page.body.contains("Same audio at several paths (1)") && page.body.contains("B/Rec/02.flac"));
    // Issues is a tab of the library's Manage page; the overview counts them.
    assert!(page.body.contains("aria-current=\"page\">Issues</a>"), "{}", page.body);
    let overview = f.owner.get(&format!("/libraries/{}", f.library)).await.body;
    assert!(
        overview.contains("1 album in several folders.")
            && overview.contains(&format!("/libraries/{}/issues", f.library)),
        "{overview}"
    );

    let albums: Vec<i64> = sqlx::query_scalar("SELECT id FROM albums ORDER BY id").fetch_all(&db.pool).await.unwrap();
    assert_eq!(albums.len(), 2);
    let r = f.owner.get(&format!("/libraries/{}/compare?album={}&album={}", f.library, albums[0], albums[1])).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("<code>A/Rec</code>") && r.body.contains("<code>B/Rec</code>"), "{}", r.body);

    // Edit all of them: the selection is both albums.
    let (a, b) = (albums[0].to_string(), albums[1].to_string());
    let r = f.owner.post("/selection", &[("op", "replace"), ("go", "edit"), ("album", &a), ("album", &b)]).await;
    assert_eq!(r.location().as_deref(), Some("/edit"));
    assert!(f.owner.get("/edit").await.body.contains("Edit 4 tracks"));

    // Not the owner: nothing.
    assert_eq!(f.reader.get(&format!("/libraries/{}/issues", f.library)).await.status, StatusCode::NOT_FOUND);
    let r = f.reader.get(&format!("/libraries/{}/compare?album={a}", f.library)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    db.drop().await;
}

#[tokio::test]
async fn a_rerip_is_relinked_and_keeps_its_edits() {
    let Some(db) = common::Db::new().await else { return };
    let mut f = setup(&db).await;
    let one = id_at(&db, "A/Rec/01.flac").await.unwrap();
    edit_title(&db, &f, one, "Edited").await;

    // A re-rip: new audio, a new name; the scan cannot know it is the same.
    std::fs::remove_file(f.music.join("A/Rec/01.flac")).unwrap();
    f.put("A/Rec/01 - One.flac", &flac(9, "One", "Rec", "1"));
    f.scan(&db).await;
    let fresh = id_at(&db, "A/Rec/01 - One.flac").await.unwrap();
    assert_ne!(fresh, one);

    let page = f.owner.get(&format!("/libraries/{}/issues", f.library)).await.body;
    assert!(page.contains(&format!("/libraries/{}/missing/{one}", f.library)), "listed as missing");
    let missing = f.owner.get(&format!("/libraries/{}/missing/{one}", f.library)).await.body;
    assert!(missing.contains("A/Rec/01 - One.flac"), "the same title is offered: {missing}");

    // A candidate with edits of its own is refused.
    edit_title(&db, &f, fresh, "Own edit").await;
    let target = fresh.to_string();
    let r = f.owner.post(&format!("/libraries/{}/missing/{one}/relink", f.library), &[("target", &target)]).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert!(r.body.contains("edits or history of its own"));
    assert_eq!(id_at(&db, "A/Rec/01 - One.flac").await, Some(fresh), "nothing moved");

    // Another re-rip, a file whose track has no edits: that one relinks.
    std::fs::remove_file(f.music.join("A/Rec/01 - One.flac")).unwrap();
    f.put("A/Rec/01 (2024).flac", &flac(10, "One", "Rec", "1"));
    f.scan(&db).await;
    let clean = id_at(&db, "A/Rec/01 (2024).flac").await.unwrap();
    let target = clean.to_string();
    let r = f.owner.post(&format!("/libraries/{}/missing/{one}/relink", f.library), &[("target", &target)]).await;
    assert_eq!(r.location(), Some(format!("/libraries/{}/issues?done=relinked", f.library)));

    // The old track has the file, its id and its edit; the new track went.
    assert_eq!(id_at(&db, "A/Rec/01 (2024).flac").await, Some(one));
    let gone: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tracks WHERE id = $1").bind(clean).fetch_one(&db.pool).await.unwrap();
    assert_eq!(gone, 0);
    let title: String =
        sqlx::query_scalar("SELECT title FROM tracks WHERE id = $1").bind(one).fetch_one(&db.pool).await.unwrap();
    assert_eq!(title, "Edited");
    // The next scan sees nothing to do: same path, size and mtime.
    f.scan(&db).await;
    assert_eq!(id_at(&db, "A/Rec/01 (2024).flac").await, Some(one));
    let streamed = f.owner.get_raw(&format!("/stream/{one}/original"), &[]).await;
    assert_eq!(streamed.0, StatusCode::OK, "it plays from its new file");

    // A reader cannot relink.
    let r = f.reader.post(&format!("/libraries/{}/missing/{fresh}/relink", f.library), &[("target", "1")]).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    db.drop().await;
}

#[tokio::test]
async fn purge_asks_first_and_takes_the_history_with_it() {
    let Some(db) = common::Db::new().await else { return };
    let mut f = setup(&db).await;
    let two = id_at(&db, "A/Rec/02.flac").await.unwrap();
    edit_title(&db, &f, two, "Edited").await;
    std::fs::remove_file(f.music.join("A/Rec/02.flac")).unwrap();
    f.scan(&db).await;

    let page = f.owner.get(&format!("/libraries/{}/missing/{two}", f.library)).await.body;
    assert!(page.contains("with its 1 edit and its 1 entry in the edit history"), "{page}");

    let path = format!("/libraries/{}/missing/{two}/purge", f.library);
    let r = f.owner.post(&path, &[]).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "not without the tick");
    assert_eq!(f.reader.post(&path, &[("confirm", "yes")]).await.status, StatusCode::NOT_FOUND);
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tracks WHERE id = $1").bind(two).fetch_one(&db.pool).await.unwrap();
    assert_eq!(left, 1);

    let r = f.owner.post(&path, &[("confirm", "yes")]).await;
    assert_eq!(r.location(), Some(format!("/libraries/{}/issues?done=purged", f.library)));
    for table in ["tracks WHERE id", "overlays WHERE track_id", "changes WHERE track_id"] {
        let n: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table} = $1"))
            .bind(two)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(n, 0, "{table}");
    }

    // A present track is never purged.
    let one = id_at(&db, "A/Rec/01.flac").await.unwrap();
    let r = f.owner.post(&format!("/libraries/{}/missing/{one}/purge", f.library), &[("confirm", "yes")]).await;
    assert_ne!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(id_at(&db, "A/Rec/01.flac").await, Some(one));
    db.drop().await;
}
