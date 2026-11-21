//! Changesets end to end (phase 2 step 2): stage, apply, the stale check,
//! history, revert, and that only the library's owner sees any of it.

mod common;

use std::path::PathBuf;

use cdrack_core::overlay::{Field, FieldEdit, Value};
use cdrack_server::accounts;
use cdrack_server::changesets::{self, Applied, ChangesetError, Skip};
use cdrack_server::libraries;
use cdrack_server::scan::{self, Outcome, Settings};
use common::audio;

const FRAMES: usize = 44_100;

struct Lib {
    base: PathBuf,
    music: PathBuf,
    settings: Settings,
}

impl Lib {
    fn new() -> Lib {
        let base = std::env::temp_dir().join(format!("cdrack-changesets-{}", uuid::Uuid::new_v4().simple()));
        let music = base.join("music");
        let cache = base.join("cache");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        Lib { base, music, settings: Settings { cache_dir: cache, workers: 2 } }
    }

    fn put(&self, rel: &str, bytes: &[u8]) {
        let p = self.music.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    }
}

impl Drop for Lib {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn track(seed: u32, n: &str, title: &str) -> Vec<u8> {
    audio::flac(
        seed,
        FRAMES,
        &[("TITLE", title), ("ARTIST", "Artist A"), ("ALBUMARTIST", "Artist A"), ("ALBUM", "Rec"), ("TRACKNUMBER", n)],
        None,
    )
}

struct Fixture {
    lib: Lib,
    library: i64,
    owner: i64,
    other: i64,
    one: i64,
    two: i64,
}

async fn setup(db: &common::Db) -> Fixture {
    let lib = Lib::new();
    lib.put("A/Rec/01.flac", &track(1, "1", "One"));
    lib.put("A/Rec/02.flac", &track(2, "2", "Two"));
    let library =
        libraries::create(&db.pool, &lib.settings.cache_dir, "Music", &[lib.music.to_str().unwrap()]).await.unwrap();
    let owner = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap().0.id;
    // An admin who does not own the library, with a read grant.
    let other = accounts::create(&db.pool, "sam", "Sam", true).await.unwrap().0.id;
    libraries::set_owner(&db.pool, library, Some(owner)).await.unwrap();
    libraries::grant(&db.pool, library, other).await.unwrap();
    assert!(matches!(scan::scan_library(&db.pool, library, &lib.settings).await.unwrap(), Outcome::Done(_)));
    let one = track_id(db, "A/Rec/01.flac").await;
    let two = track_id(db, "A/Rec/02.flac").await;
    Fixture { lib, library, owner, other, one, two }
}

async fn track_id(db: &common::Db, path: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM tracks WHERE path = $1").bind(path).fetch_one(&db.pool).await.unwrap()
}

async fn title(db: &common::Db, track: i64) -> String {
    sqlx::query_scalar("SELECT title FROM tracks WHERE id = $1").bind(track).fetch_one(&db.pool).await.unwrap()
}

async fn album_of(db: &common::Db, track: i64) -> (i64, String) {
    sqlx::query_as("SELECT a.id, a.title FROM tracks t JOIN albums a ON a.id = t.album_id WHERE t.id = $1")
        .bind(track)
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

fn text(s: &str) -> FieldEdit {
    FieldEdit::Set(Value::Text(s.into()))
}

async fn state(db: &common::Db, id: i64) -> String {
    sqlx::query_scalar("SELECT state FROM changesets WHERE id = $1").bind(id).fetch_one(&db.pool).await.unwrap()
}

#[tokio::test]
async fn staged_changes_apply_in_one_go_and_stay_in_history() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let (album, _) = album_of(&db, f.one).await;
    let cs = changesets::create(&db.pool, f.owner, f.library, Some("Retitle")).await.unwrap();
    let staged = changesets::stage(
        &db.pool,
        f.owner,
        cs,
        &[
            (f.one, Field::Title, text("Uno")),
            (f.one, Field::Album, text("Rec (Remastered)")),
            (f.two, Field::Album, text("Rec (Remastered)")),
        ],
    )
    .await
    .unwrap();
    assert_eq!(staged, 3);

    // Staging is not applying: the catalog is unchanged.
    assert_eq!(title(&db, f.one).await, "One");
    let changes = changesets::changes(&db.pool, f.owner, cs).await.unwrap();
    let before: Vec<_> = changes.iter().map(|c| (c.field, c.before.clone())).collect();
    assert!(before.contains(&(Field::Title, Some(Value::Text("One".into())))), "{before:?}");

    let applied = changesets::apply(&db.pool, &f.lib.settings, f.owner, cs).await.unwrap();
    assert_eq!(applied, Applied::Applied { changes: 3 });
    assert_eq!(title(&db, f.one).await, "Uno");
    assert_eq!(album_of(&db, f.two).await, (album, "Rec (Remastered)".into()), "same album, new title");
    let linked: i64 = sqlx::query_scalar("SELECT count(*) FROM overlays WHERE changeset_id = $1")
        .bind(cs)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(linked, 3);

    // Applied is history: no more staging, applying or discarding.
    assert!(matches!(
        changesets::stage(&db.pool, f.owner, cs, &[(f.two, Field::Title, text("x"))]).await,
        Err(ChangesetError::NotDraft)
    ));
    assert!(matches!(changesets::apply(&db.pool, &f.lib.settings, f.owner, cs).await, Err(ChangesetError::NotDraft)));
    assert!(matches!(changesets::discard(&db.pool, f.owner, cs).await, Err(ChangesetError::NotDraft)));
    let list = changesets::list(&db.pool, f.owner, f.library).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!((list[0].state.as_str(), list[0].changes, list[0].tracks), ("applied", 3, 2));
    assert_eq!(list[0].note.as_deref(), Some("Retitle"));
    assert!(list[0].applied.is_some());
}

#[tokio::test]
async fn a_stale_change_refuses_the_whole_changeset() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;

    // Two drafts touch the same title; the first to apply wins.
    let first = changesets::create(&db.pool, f.owner, f.library, None).await.unwrap();
    let second = changesets::create(&db.pool, f.owner, f.library, None).await.unwrap();
    changesets::stage(&db.pool, f.owner, first, &[(f.one, Field::Title, text("First"))]).await.unwrap();
    changesets::stage(
        &db.pool,
        f.owner,
        second,
        &[(f.one, Field::Title, text("Second")), (f.two, Field::Title, text("Also second"))],
    )
    .await
    .unwrap();
    changesets::apply(&db.pool, &f.lib.settings, f.owner, first).await.unwrap();
    let Applied::Stale(stale) = changesets::apply(&db.pool, &f.lib.settings, f.owner, second).await.unwrap() else {
        panic!("expected stale")
    };
    assert_eq!(stale.len(), 1);
    assert_eq!((stale[0].track_id, stale[0].field), (f.one, Field::Title));
    assert_eq!(stale[0].before, Some(Value::Text("One".into())));
    assert_eq!(stale[0].now, Some(Value::Text("First".into())));
    assert_eq!(title(&db, f.two).await, "Two", "nothing of a refused changeset applies");
    assert_eq!(state(&db, second).await, "draft");

    // Restaged against the value now, it applies.
    changesets::stage(&db.pool, f.owner, second, &[(f.one, Field::Title, text("Second"))]).await.unwrap();
    assert_eq!(
        changesets::apply(&db.pool, &f.lib.settings, f.owner, second).await.unwrap(),
        Applied::Applied { changes: 2 }
    );
    assert_eq!((title(&db, f.one).await, title(&db, f.two).await), ("Second".into(), "Also second".into()));

    // The file is retagged after staging: refused too.
    let third = changesets::create(&db.pool, f.owner, f.library, None).await.unwrap();
    changesets::stage(&db.pool, f.owner, third, &[(f.two, Field::Album, text("Other"))]).await.unwrap();
    f.lib.put(
        "A/Rec/02.flac",
        &audio::flac(2, FRAMES, &[("TITLE", "Two"), ("ARTIST", "Artist A"), ("ALBUM", "Retagged")], None),
    );
    assert!(matches!(scan::scan_library(&db.pool, f.library, &f.lib.settings).await.unwrap(), Outcome::Done(_)));
    let Applied::Stale(stale) = changesets::apply(&db.pool, &f.lib.settings, f.owner, third).await.unwrap() else {
        panic!("expected stale after a retag")
    };
    assert_eq!(stale[0].now, Some(Value::Text("Retagged".into())));

    // A missing file is stale as well.
    std::fs::remove_file(f.lib.music.join("A/Rec/02.flac")).unwrap();
    assert!(matches!(scan::scan_library(&db.pool, f.library, &f.lib.settings).await.unwrap(), Outcome::Done(_)));
    let Applied::Stale(stale) = changesets::apply(&db.pool, &f.lib.settings, f.owner, third).await.unwrap() else {
        panic!("expected stale for a missing file")
    };
    assert!(stale[0].missing);
}

#[tokio::test]
async fn a_revert_is_a_new_changeset_and_skips_later_edits() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let cs = changesets::create(&db.pool, f.owner, f.library, None).await.unwrap();
    changesets::stage(
        &db.pool,
        f.owner,
        cs,
        &[(f.one, Field::Title, text("Uno")), (f.two, Field::Title, FieldEdit::Clear)],
    )
    .await
    .unwrap();
    changesets::apply(&db.pool, &f.lib.settings, f.owner, cs).await.unwrap();
    assert_eq!(title(&db, f.two).await, "02", "cleared: the title falls back to the file name");

    // A later changeset changes track one's title again.
    let later = changesets::create(&db.pool, f.owner, f.library, None).await.unwrap();
    changesets::stage(&db.pool, f.owner, later, &[(f.one, Field::Title, text("Eins"))]).await.unwrap();
    changesets::apply(&db.pool, &f.lib.settings, f.owner, later).await.unwrap();

    assert!(matches!(changesets::revert(&db.pool, f.owner, later + 100).await, Err(ChangesetError::NotFound)));
    let r = changesets::revert(&db.pool, f.owner, cs).await.unwrap();
    assert_eq!(r.skipped, [(f.one, Field::Title, Skip::ChangedSince)]);
    let draft = r.draft.expect("a revert draft");
    assert_eq!(changesets::revert(&db.pool, f.owner, cs).await.unwrap().draft, Some(draft), "the open draft is reused");
    let changes = changesets::changes(&db.pool, f.owner, draft).await.unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!((changes[0].track_id, &changes[0].edit), (f.two, &FieldEdit::Unset));

    assert_eq!(state(&db, cs).await, "applied", "staging a revert changes nothing yet");
    changesets::apply(&db.pool, &f.lib.settings, f.owner, draft).await.unwrap();
    assert_eq!(title(&db, f.two).await, "Two", "back to the file's value");
    assert_eq!(title(&db, f.one).await, "Eins", "the later edit stays");
    assert_eq!(state(&db, cs).await, "reverted");
    let overlays: i64 = sqlx::query_scalar("SELECT count(*) FROM overlays WHERE track_id = $1")
        .bind(f.two)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(overlays, 0);
    assert!(matches!(changesets::revert(&db.pool, f.owner, cs).await, Err(ChangesetError::NotApplied)));

    // The revert is history too, and can itself be reverted.
    let again = changesets::revert(&db.pool, f.owner, draft).await.unwrap().draft.unwrap();
    changesets::apply(&db.pool, &f.lib.settings, f.owner, again).await.unwrap();
    assert_eq!(title(&db, f.two).await, "02");
    assert_eq!(changesets::list(&db.pool, f.owner, f.library).await.unwrap().len(), 4);
}

#[tokio::test]
async fn staging_checks_values_tracks_and_no_ops() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let cs = changesets::create(&db.pool, f.owner, f.library, None).await.unwrap();
    // A bad value stages nothing, the good change beside it included.
    assert!(matches!(
        changesets::stage(
            &db.pool,
            f.owner,
            cs,
            &[(f.one, Field::Title, text("Fine")), (f.two, Field::TrackNumber, FieldEdit::Set(Value::Number(0)))],
        )
        .await,
        Err(ChangesetError::Value(_))
    ));
    assert!(matches!(
        changesets::stage(&db.pool, f.owner, cs, &[(f.one, Field::Title, FieldEdit::Set(Value::Number(3)))]).await,
        Err(ChangesetError::Value(_))
    ));
    assert!(matches!(
        changesets::stage(&db.pool, f.owner, cs, &[(f.one + 1000, Field::Title, text("x"))]).await,
        Err(ChangesetError::Track)
    ));
    assert!(changesets::changes(&db.pool, f.owner, cs).await.unwrap().is_empty());
    assert!(matches!(changesets::apply(&db.pool, &f.lib.settings, f.owner, cs).await, Err(ChangesetError::Empty)));

    // Values are trimmed; staging again replaces; a no-op drops out.
    changesets::stage(&db.pool, f.owner, cs, &[(f.one, Field::Title, text("  First  "))]).await.unwrap();
    changesets::stage(&db.pool, f.owner, cs, &[(f.one, Field::Title, text("Second"))]).await.unwrap();
    let c = changesets::changes(&db.pool, f.owner, cs).await.unwrap();
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].edit, text("Second"));
    assert_eq!(
        changesets::stage(&db.pool, f.owner, cs, &[(f.one, Field::Title, FieldEdit::Unset)]).await.unwrap(),
        0,
        "unset on a field without an overlay changes nothing"
    );
    assert!(changesets::changes(&db.pool, f.owner, cs).await.unwrap().is_empty());

    changesets::stage(&db.pool, f.owner, cs, &[(f.one, Field::Title, text("x"))]).await.unwrap();
    changesets::unstage(&db.pool, f.owner, cs, f.one, Field::Title).await.unwrap();
    assert!(changesets::changes(&db.pool, f.owner, cs).await.unwrap().is_empty());
    let long = "n".repeat(changesets::MAX_NOTE + 1);
    assert!(matches!(changesets::create(&db.pool, f.owner, f.library, Some(&long)).await, Err(ChangesetError::Note)));
    changesets::discard(&db.pool, f.owner, cs).await.unwrap();
    assert!(changesets::list(&db.pool, f.owner, f.library).await.unwrap().is_empty());
}

#[tokio::test]
async fn only_the_owner_sees_or_touches_changesets() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let cs = changesets::create(&db.pool, f.owner, f.library, None).await.unwrap();
    changesets::stage(&db.pool, f.owner, cs, &[(f.one, Field::Title, text("Mine"))]).await.unwrap();

    // An admin with a read grant is not the owner.
    let o = f.other;
    assert!(matches!(changesets::create(&db.pool, o, f.library, None).await, Err(ChangesetError::NotFound)));
    assert!(matches!(changesets::list(&db.pool, o, f.library).await, Err(ChangesetError::NotFound)));
    assert!(matches!(changesets::changes(&db.pool, o, cs).await, Err(ChangesetError::NotFound)));
    assert!(matches!(
        changesets::stage(&db.pool, o, cs, &[(f.two, Field::Title, text("x"))]).await,
        Err(ChangesetError::NotFound)
    ));
    assert!(matches!(changesets::unstage(&db.pool, o, cs, f.one, Field::Title).await, Err(ChangesetError::NotFound)));
    assert!(matches!(changesets::apply(&db.pool, &f.lib.settings, o, cs).await, Err(ChangesetError::NotFound)));
    assert!(matches!(changesets::discard(&db.pool, o, cs).await, Err(ChangesetError::NotFound)));

    // Ownership moves: the old owner loses access, the new one gains it.
    libraries::set_owner(&db.pool, f.library, Some(o)).await.unwrap();
    assert!(matches!(changesets::apply(&db.pool, &f.lib.settings, f.owner, cs).await, Err(ChangesetError::NotFound)));
    assert_eq!(changesets::apply(&db.pool, &f.lib.settings, o, cs).await.unwrap(), Applied::Applied { changes: 1 });
    assert_eq!(title(&db, f.one).await, "Mine");
}

#[tokio::test]
async fn apply_waits_for_a_running_scan() {
    let Some(db) = common::Db::new().await else { return };
    let f = setup(&db).await;
    let cs = changesets::create(&db.pool, f.owner, f.library, None).await.unwrap();
    changesets::stage(&db.pool, f.owner, cs, &[(f.one, Field::Title, text("Later"))]).await.unwrap();
    // Hold the library's scan lock the way a scan does.
    let mut held = db.pool.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(0x6364_7261_636b_0000_i64 + f.library)
        .execute(&mut *held)
        .await
        .unwrap();
    assert_eq!(changesets::apply(&db.pool, &f.lib.settings, f.owner, cs).await.unwrap(), Applied::Busy);
    assert_eq!(state(&db, cs).await, "draft");
    held.close().await.unwrap();
    assert_eq!(
        changesets::apply(&db.pool, &f.lib.settings, f.owner, cs).await.unwrap(),
        Applied::Applied { changes: 1 }
    );
}
