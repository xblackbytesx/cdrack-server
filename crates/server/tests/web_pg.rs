//! Accounts, sessions, the admin pages and library access through the real
//! router.

mod common;

use axum::http::StatusCode;
use cdrack_server::{accounts, libraries};
use common::web::Browser;

async fn admin(db: &common::Db) -> (Browser, String) {
    let (_, pass) = accounts::create(&db.pool, "root", "Root", true).await.unwrap();
    let mut b = Browser::new(db.app());
    assert_eq!(b.sign_in("root", &pass).await.status, StatusCode::SEE_OTHER);
    (b, pass)
}

#[tokio::test]
async fn sign_in_and_out() {
    let Some(db) = common::Db::new().await else { return };
    let (_, pass) = accounts::create(&db.pool, "anna", "Anna", false).await.unwrap();
    let mut b = Browser::new(db.app());

    let r = b.get("/").await;
    assert_eq!((r.status, r.location().as_deref()), (StatusCode::SEE_OTHER, Some("/login")));
    let r = b.get("/login").await;
    assert_eq!(r.status, StatusCode::OK);
    let csp = r.header("content-security-policy").unwrap();
    assert!(csp.contains("default-src 'none'") && csp.contains("script-src 'self'") && !csp.contains("unsafe"));
    assert_eq!(r.header("x-content-type-options").as_deref(), Some("nosniff"));

    let r = b.sign_in("anna", "wrong passphrase").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.body.contains("do not match"));
    let r = b.sign_in("nobody", "whatever passphrase").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "unknown names look the same");

    let r = b.sign_in(" Anna ", &pass).await;
    assert_eq!((r.status, r.location().as_deref()), (StatusCode::SEE_OTHER, Some("/")));
    let cookie = r.header("set-cookie").unwrap();
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"), "{cookie}");
    let r = b.get("/").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Anna") && r.body.contains("No library is shared with you yet"));
    assert!(!r.body.contains("/admin/users"), "no admin links for listeners");
    assert_eq!(b.get("/login").await.status, StatusCode::SEE_OTHER, "signed in: login goes home");

    let r = b.post("/logout", &[]).await;
    assert_eq!(r.location().as_deref(), Some("/login"));
    assert!(b.cookie.is_none());
    assert_eq!(b.get("/").await.status, StatusCode::SEE_OTHER);
    db.drop().await;
}

#[tokio::test]
async fn cross_site_writes_are_refused() {
    let Some(db) = common::Db::new().await else { return };
    let (_, pass) = accounts::create(&db.pool, "anna", "Anna", false).await.unwrap();
    let mut b = Browser::new(db.app());
    let f = [("name", "anna"), ("passphrase", pass.as_str())];
    assert_eq!(b.post_from("/login", &f, Some("https://evil.example")).await.status, StatusCode::FORBIDDEN);
    assert_eq!(b.post_from("/login", &f, None).await.status, StatusCode::FORBIDDEN);
    assert_eq!(b.post_from("/login", &f, Some("null")).await.status, StatusCode::FORBIDDEN);
    assert!(b.cookie.is_none());
    assert_eq!(b.sign_in("anna", &pass).await.status, StatusCode::SEE_OTHER);
    db.drop().await;
}

#[tokio::test]
async fn failed_sign_ins_are_throttled() {
    let Some(db) = common::Db::new().await else { return };
    let (_, pass) = accounts::create(&db.pool, "anna", "Anna", false).await.unwrap();
    let mut b = Browser::new(db.app());
    for _ in 0..cdrack_server::throttle::PER_ACCOUNT {
        assert_eq!(b.sign_in("anna", "not it at all").await.status, StatusCode::UNAUTHORIZED);
    }
    let r = b.sign_in("anna", &pass).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "even the right passphrase waits");
    assert!(b.cookie.is_none());
    db.drop().await;
}

#[tokio::test]
async fn admin_pages_are_for_admins() {
    let Some(db) = common::Db::new().await else { return };
    let (_, pass) = accounts::create(&db.pool, "anna", "Anna", false).await.unwrap();
    let mut b = Browser::new(db.app());
    for path in ["/admin", "/admin/users", "/admin/libraries/1"] {
        assert_eq!(b.get(path).await.location().as_deref(), Some("/login"), "{path}");
    }
    b.sign_in("anna", &pass).await;
    for path in ["/admin", "/admin/users", "/admin/libraries/1"] {
        assert_eq!(b.get(path).await.status, StatusCode::FORBIDDEN, "{path}");
    }
    assert_eq!(b.post("/admin/users", &[("name", "eve"), ("display_name", "")]).await.status, StatusCode::FORBIDDEN);
    assert!(accounts::by_name(&db.pool, "eve").await.unwrap().is_none());
    db.drop().await;
}

#[tokio::test]
async fn accounts_from_the_admin_pages() {
    let Some(db) = common::Db::new().await else { return };
    let (mut root, _) = admin(&db).await;

    let r = root.post("/admin/users", &[("name", "Bea"), ("display_name", "Bea B")]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("cache-control").as_deref(), Some("no-store"));
    let pass = r.code().unwrap();
    let mut bea = Browser::new(db.app());
    assert_eq!(bea.sign_in("bea", &pass).await.status, StatusCode::SEE_OTHER);

    let r = root.post("/admin/users", &[("name", "bea"), ("display_name", "")]).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("taken"));
    let r = root.post("/admin/users", &[("name", "bad name"), ("display_name", "")]).await;
    assert!(r.body.contains("lowercase letters"));
    let r = root.post("/admin/users", &[("name", "x"), ("display_name", "<script>alert(1)</script>")]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!root.get("/admin/users").await.body.contains("<script>alert"), "names are escaped");

    // A new passphrase ends Bea's session.
    let bea_id = accounts::by_name(&db.pool, "bea").await.unwrap().unwrap().id;
    let r = root.post(&format!("/admin/users/{bea_id}/reset"), &[]).await;
    let new_pass = r.code().unwrap();
    assert_ne!(new_pass, pass);
    assert_eq!(bea.get("/").await.status, StatusCode::SEE_OTHER);
    assert_eq!(bea.sign_in("bea", &pass).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(bea.sign_in("bea", &new_pass).await.status, StatusCode::SEE_OTHER);

    // Disabling ends sessions and refuses sign-in.
    let r = root.post(&format!("/admin/users/{bea_id}/disabled"), &[("value", "on")]).await;
    assert_eq!(r.location().as_deref(), Some("/admin/users?done=disabled"));
    assert_eq!(bea.get("/").await.status, StatusCode::SEE_OTHER);
    assert_eq!(bea.sign_in("bea", &new_pass).await.status, StatusCode::UNAUTHORIZED);
    root.post(&format!("/admin/users/{bea_id}/disabled"), &[("value", "off")]).await;
    assert_eq!(bea.sign_in("bea", &new_pass).await.status, StatusCode::SEE_OTHER);

    // The last admin stays an admin, and nobody disables themselves.
    let root_id = accounts::by_name(&db.pool, "root").await.unwrap().unwrap().id;
    let r = root.post(&format!("/admin/users/{root_id}/admin"), &[("value", "off")]).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("last admin"));
    let r = root.post(&format!("/admin/users/{root_id}/disabled"), &[("value", "on")]).await;
    assert!(r.body.contains("your own account"));
    assert!(matches!(
        accounts::set_disabled(&db.pool, bea_id, root_id, true).await,
        Err(accounts::AccountError::LastAdmin)
    ));
    root.post(&format!("/admin/users/{bea_id}/admin"), &[("value", "on")]).await;
    assert!(accounts::set_admin(&db.pool, bea_id, root_id, false).await.is_ok(), "two admins: one may step down");
    db.drop().await;
}

#[tokio::test]
async fn changing_the_passphrase() {
    let Some(db) = common::Db::new().await else { return };
    let (_, pass) = accounts::create(&db.pool, "anna", "Anna", false).await.unwrap();
    let mut here = Browser::new(db.app());
    let mut there = Browser::new(db.app());
    here.sign_in("anna", &pass).await;
    there.sign_in("anna", &pass).await;

    let r = here
        .post(
            "/settings",
            &[("current", "nope"), ("new", "a long new passphrase"), ("confirm", "a long new passphrase")],
        )
        .await;
    assert!(r.body.contains("not right"));
    let r = here.post("/settings", &[("current", &pass), ("new", "short"), ("confirm", "short")]).await;
    assert!(r.body.contains("at least 12"));
    let r = here
        .post("/settings", &[("current", &pass), ("new", "a long new passphrase"), ("confirm", "different one!!")])
        .await;
    assert!(r.body.contains("do not match"));
    let r = here
        .post(
            "/settings",
            &[("current", &pass), ("new", "a long new passphrase"), ("confirm", "a long new passphrase")],
        )
        .await;
    assert!(r.body.contains("Passphrase changed"));
    assert_eq!(here.get("/").await.status, StatusCode::OK, "this session stays");
    assert_eq!(there.get("/").await.status, StatusCode::SEE_OTHER, "the other one ends");
    assert_eq!(there.sign_in("anna", "a long new passphrase").await.status, StatusCode::SEE_OTHER);
    db.drop().await;
}

#[tokio::test]
async fn libraries_owners_and_readers() {
    let Some(db) = common::Db::new().await else { return };
    let (mut root, _) = admin(&db).await;
    let (owner, owner_pass) = accounts::create(&db.pool, "olga", "Olga", false).await.unwrap();
    let (kid, kid_pass) = accounts::create(&db.pool, "kim", "Kim", false).await.unwrap();
    let (other, _) = accounts::create(&db.pool, "otto", "Otto", false).await.unwrap();
    let music = std::env::temp_dir().join(format!("cdrack-web-music-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&music).unwrap();

    let r = root.post("/admin", &[("name", "Family"), ("folders", "/definitely/not/here")]).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("not found"));
    assert!(r.body.contains("/definitely/not/here"), "the form keeps what was typed");

    let r = root.post("/admin", &[("name", "Family"), ("folders", music.to_str().unwrap())]).await;
    let to = r.location().unwrap();
    assert!(to.starts_with("/admin/libraries/") && to.ends_with("?done=library-created"), "{to}");
    let id: i64 = to["/admin/libraries/".len()..to.find('?').unwrap()].parse().unwrap();
    let page = root.get(&to).await;
    assert!(page.body.contains("Family") && page.body.contains("Library created"));

    root.post(&format!("/admin/libraries/{id}/owner"), &[("owner", &owner.id.to_string())]).await;
    root.post(&format!("/admin/libraries/{id}/grants"), &[("user", &kid.id.to_string())]).await;
    assert_eq!(libraries::readable(&db.pool, owner.id).await.unwrap(), [id]);
    assert_eq!(libraries::readable(&db.pool, kid.id).await.unwrap(), [id]);
    assert!(libraries::readable(&db.pool, other.id).await.unwrap().is_empty());
    let root_id = accounts::by_name(&db.pool, "root").await.unwrap().unwrap().id;
    assert!(libraries::readable(&db.pool, root_id).await.unwrap().is_empty(), "admins read only what they are given");

    // Granting the owner is a no-op; making a reader the owner drops the grant.
    libraries::grant(&db.pool, id, owner.id).await.unwrap();
    let grants: i64 = sqlx::query_scalar("SELECT count(*) FROM library_grants").fetch_one(&db.pool).await.unwrap();
    assert_eq!(grants, 1);
    libraries::set_owner(&db.pool, id, Some(kid.id)).await.unwrap();
    let grants: i64 = sqlx::query_scalar("SELECT count(*) FROM library_grants").fetch_one(&db.pool).await.unwrap();
    assert_eq!(grants, 0);
    libraries::set_owner(&db.pool, id, Some(owner.id)).await.unwrap();
    libraries::grant(&db.pool, id, kid.id).await.unwrap();

    let mut k = Browser::new(db.app());
    k.sign_in("kim", &kid_pass).await;
    assert!(k.get("/").await.body.contains("Recently added"), "a reader sees the library's shelves");
    root.post(&format!("/admin/libraries/{id}/grants/{}/revoke", kid.id), &[]).await;
    assert!(k.get("/").await.body.contains("No library is shared with you yet"));
    let mut o = Browser::new(db.app());
    o.sign_in("olga", &owner_pass).await;
    assert!(o.get("/").await.body.contains("Recently added"));

    let r = root.post(&format!("/admin/libraries/{id}/owner"), &[("owner", "not-a-number")]).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    std::fs::remove_dir_all(&music).unwrap();
    db.drop().await;
}

#[tokio::test]
async fn the_library_page_follows_scans_and_shows_what_is_missing() {
    let Some(db) = common::Db::new().await else { return };
    let (mut root, _) = admin(&db).await;
    let music = std::env::temp_dir().join(format!("cdrack-web-scan-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(music.join("A/Rec")).unwrap();
    for (n, seed) in [("01", 1), ("02", 2)] {
        let f = common::audio::flac(
            seed,
            4410,
            &[
                ("TITLE", &format!("Song {n}")),
                ("ARTIST", "A"),
                ("ALBUM", "Rec"),
                ("TRACKNUMBER", n),
                ("TRACKTOTAL", "3"),
            ],
            None,
        );
        std::fs::write(music.join(format!("A/Rec/{n}.flac")), f).unwrap();
    }
    let id =
        libraries::create(&db.pool, &db.state().scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();

    let r = root.post(&format!("/admin/libraries/{id}/scan"), &[]).await;
    assert_eq!(r.location(), Some(format!("/admin/libraries/{id}?done=scan")));
    let mut done = false;
    for _ in 0..100 {
        let state: Option<String> =
            sqlx::query_scalar("SELECT state FROM scans WHERE library_id = $1 ORDER BY id DESC LIMIT 1")
                .bind(id)
                .fetch_optional(&db.pool)
                .await
                .unwrap();
        if state.as_deref() == Some("done") {
            done = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(done, "the background scan finishes");
    let page = root.get(&format!("/admin/libraries/{id}")).await.body;
    assert!(page.contains("1 albums, 2 tracks"), "{page}");
    assert!(page.contains("misses tracks 3"), "album issues in words");

    std::fs::remove_file(music.join("A/Rec/02.flac")).unwrap();
    cdrack_server::scan::scan_library(&db.pool, id, &db.state().scan).await.unwrap();
    let page = root.get(&format!("/admin/libraries/{id}")).await.body;
    assert!(
        page.contains("Missing tracks (1)") && page.contains("A/Rec/02.flac") && page.contains("Song 02"),
        "{page}"
    );
    assert!(!page.contains("http-equiv=\"refresh\""), "no refresh when nothing runs");
    std::fs::remove_dir_all(&music).unwrap();
    db.drop().await;
}

#[tokio::test]
async fn the_shell_themes_errors_and_assets() {
    let Some(db) = common::Db::new().await else { return };
    let (_, pass) = accounts::create(&db.pool, "anna", "Anna", false).await.unwrap();
    let mut b = Browser::new(db.app());
    b.sign_in("anna", &pass).await;

    // The shell: boosted body, swapped #main, the player outside it.
    let home = b.get("/").await.body;
    for needle in
        ["hx-boost=\"true\"", "id=\"main\"", "hx-history-elt", "id=\"player\"", "class=\"tab-bar\"", "Hi, Anna"]
    {
        assert!(home.contains(needle), "{needle}");
    }
    assert!(home.find("id=\"player\"").unwrap() > home.find("</main>").unwrap(), "the player is outside #main");
    assert!(!home.contains("data-theme"), "system theme: no attribute");

    // Theme, and the greeting (phase 6 step 0): on by default, off when the
    // box is left unticked, back on when ticked.
    assert!(b.get("/settings").await.body.contains("name=\"greeting\" value=\"on\" checked"));
    let r = b.post("/settings/theme", &[("theme", "light")]).await;
    assert_eq!(r.location().as_deref(), Some("/settings?done=theme"));
    let page = b.get("/settings?done=theme").await.body;
    assert!(page.contains("data-theme=\"light\"") && page.contains("Look saved"));
    assert!(!page.contains("name=\"greeting\" value=\"on\" checked"));
    let home = b.get("/").await.body;
    assert!(!home.contains("Hi, Anna") && !home.contains("class=\"hero\""), "no greeting");
    let hidden: bool =
        sqlx::query_scalar("SELECT hide_greeting FROM users WHERE name = 'anna'").fetch_one(&db.pool).await.unwrap();
    assert!(hidden);
    b.post("/settings/theme", &[("theme", "light"), ("greeting", "on")]).await;
    assert!(b.get("/").await.body.contains("Hi, Anna"));
    assert_eq!(b.post("/settings/theme", &[("theme", "neon")]).await.status, StatusCode::UNPROCESSABLE_ENTITY);

    // The design reference.
    let d = b.get("/design").await;
    assert_eq!(d.status, StatusCode::OK);
    assert!(d.body.contains("data-role=\"accent-wash\"") && d.body.contains("data-accent=\"#b3261e\""));

    // Errors are whole pages, so a boosted swap finds #main.
    let r = b.get("/no/such/page").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(r.body.contains("id=\"main\"") && r.body.contains("Not here"));
    let r = b.get("/admin").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(r.body.contains("id=\"main\"") && r.body.contains("for admins"));

    // Assets: types, ETags, 304s.
    for (path, ty) in [
        ("/static/app.css", "text/css"),
        ("/static/app.js", "text/javascript"),
        ("/static/htmx.min.js", "text/javascript"),
    ] {
        let r = b.get(path).await;
        assert_eq!(r.status, StatusCode::OK, "{path}");
        assert!(r.header("content-type").unwrap().starts_with(ty), "{path}");
        assert!(r.header("etag").is_some(), "{path}");
    }

    // The issued-passphrase page stays out of htmx's history cache.
    let (_, root_pass) = accounts::create(&db.pool, "root", "Root", true).await.unwrap();
    let mut root = Browser::new(db.app());
    root.sign_in("root", &root_pass).await;
    let r = root.post("/admin/users", &[("name", "newbie"), ("display_name", "")]).await;
    assert!(r.body.contains("hx-history=\"false\""));
    db.drop().await;
}
