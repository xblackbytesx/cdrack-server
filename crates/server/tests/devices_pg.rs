//! Devices and pairing end to end (phase 4 step 1, decision 61): a phone
//! asks for a code, the person approves it on the web, the phone's poll
//! collects its token once; expiry, reuse, refusal, throttles, revocation
//! on the next request, accounts disabled or reset, cookies refused on
//! `/api/v1`.

mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use cdrack_server::accounts;
use common::web::Browser;
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tower::ServiceExt as _;

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    json: Value,
}

/// A phone's request: no Origin, no cookie unless given.
async fn v1(
    app: &Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    cookie: Option<&str>,
    body: Option<&str>,
) -> Answer {
    let mut b = Request::builder().method(method).uri(path).header("host", common::web::HOST);
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    if let Some(c) = cookie {
        b = b.header("cookie", c);
    }
    let req = match body {
        Some(j) => b.header("content-type", "application/json").body(Body::from(j.to_string())),
        None => b.body(Body::empty()),
    }
    .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    Answer { status, headers, json: serde_json::from_slice(&bytes).unwrap_or(Value::Null) }
}

async fn ask(app: &Router, name: &str) -> (String, String) {
    let a = v1(app, "POST", "/api/v1/pairings", None, None, Some(&json!({ "device_name": name }).to_string())).await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.json);
    assert_eq!(a.json["expires_in_s"], 600);
    assert_eq!(a.headers.get("cache-control").unwrap(), "no-store");
    (a.json["code"].as_str().unwrap().to_string(), a.json["poll"].as_str().unwrap().to_string())
}

async fn poll(app: &Router, poll: &str) -> Value {
    let a = v1(app, "POST", "/api/v1/pairings/poll", None, None, Some(&json!({ "poll": poll }).to_string())).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.json);
    a.json
}

async fn me(app: &Router, token: &str) -> StatusCode {
    v1(app, "GET", "/api/v1/me", Some(token), None, None).await.status
}

async fn signed_in(db: &common::Db, name: &str) -> Browser {
    let (_, pass) = accounts::create(&db.pool, name, &name.to_uppercase(), false).await.unwrap();
    let mut b = Browser::new(db.app());
    b.sign_in(name, &pass).await;
    b
}

/// Ask, approve, collect: the token.
async fn pair(phone: &Router, b: &mut Browser, name: &str) -> String {
    let (code, p) = ask(phone, name).await;
    let r = b.post("/settings/devices/answer", &[("code", &code), ("name", name), ("answer", "approve")]).await;
    assert_eq!(r.location().as_deref(), Some("/settings/devices?done=approved"), "{}", r.body);
    poll(phone, &p).await["token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn pairing_flow() {
    let Some(db) = common::Db::new().await else { return };
    let phone = db.app();
    let mut kim = signed_in(&db, "kim").await;
    let mut sam = signed_in(&db, "sam").await;

    // The phone asks; the code is XXXX-XXXX and waits.
    let (code, p) = ask(&phone, "Pixel 10 Pro").await;
    assert_eq!(code.len(), 9, "{code}");
    assert_eq!(poll(&phone, &p).await, json!({ "state": "waiting" }));

    // A QR link fills the field in; the code typed in any case and spacing.
    let page = kim.get(&format!("/settings/devices?code={code}")).await;
    assert!(page.body.contains(&format!("value=\"{code}\"")), "{}", page.body);
    assert_eq!(page.header("cache-control").as_deref(), Some("no-store"));
    let typed = code.to_lowercase().replace('-', " ");
    let r = kim.post("/settings/devices/code", &[("code", &typed)]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Pair this device?") && r.body.contains("Pixel 10 Pro"), "{}", r.body);

    // Approve under a new name; the poll gets the token once.
    let r =
        kim.post("/settings/devices/answer", &[("code", &typed), ("name", " Kim phone "), ("answer", "approve")]).await;
    assert_eq!(r.location().as_deref(), Some("/settings/devices?done=approved"));
    let a = poll(&phone, &p).await;
    assert_eq!(a["state"], "approved");
    assert_eq!(a["me"]["account"]["name"], "kim");
    assert_eq!(a["me"]["device"]["name"], "Kim phone");
    let token = a["token"].as_str().unwrap().to_string();
    assert_eq!(poll(&phone, &p).await, json!({ "state": "expired" }), "collected once");
    let r = kim.post("/settings/devices/code", &[("code", &code)]).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "a used code is gone");

    // The token works; the use is noted.
    let a = v1(&phone, "GET", "/api/v1/me", Some(&token), None, None).await;
    assert_eq!(a.status, StatusCode::OK);
    assert_eq!(a.json["account"]["display_name"], "KIM");
    assert_eq!(a.json["device"]["name"], "Kim phone");
    assert_eq!(a.json["hide_greeting"], false, "greeted by default");
    sqlx::query("UPDATE users SET hide_greeting = true").execute(&db.pool).await.unwrap();
    let a = v1(&phone, "GET", "/api/v1/me", Some(&token), None, None).await;
    assert_eq!(a.json["hide_greeting"], true, "the phone follows the web's setting");
    let used: Option<String> =
        sqlx::query_scalar("SELECT last_used_at::text FROM devices").fetch_one(&db.pool).await.unwrap();
    assert!(used.is_some());
    let stored: Vec<u8> = sqlx::query_scalar("SELECT token_sha256 FROM devices").fetch_one(&db.pool).await.unwrap();
    assert_ne!(stored, token.as_bytes(), "only the hash is kept");
    assert_eq!(stored.len(), 32);

    // Cookies do not work on v1; nor does the Origin check apply there.
    let cookie = kim.cookie.clone().unwrap();
    let a = v1(&phone, "GET", "/api/v1/me", None, Some(&cookie), None).await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);
    assert_eq!(a.headers.get("www-authenticate").unwrap(), "Bearer");
    assert_eq!(a.json["error"], "unauthorized");
    assert_eq!(
        v1(&phone, "POST", "/api/v1/me/unpair", None, Some(&cookie), None).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(v1(&phone, "GET", "/api/v1/me", Some("x"), None, None).await.status, StatusCode::UNAUTHORIZED);

    // The device is listed for Kim only; Sam cannot touch it.
    let page = kim.get("/settings/devices").await.body;
    assert!(page.contains("value=\"Kim phone\"") && page.contains("last used"), "{page}");
    assert!(!sam.get("/settings/devices").await.body.contains("Kim phone"));
    let id: i64 = sqlx::query_scalar("SELECT id FROM devices").fetch_one(&db.pool).await.unwrap();
    assert_eq!(
        sam.post(&format!("/settings/devices/{id}/rename"), &[("name", "mine")]).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(sam.post(&format!("/settings/devices/{id}/revoke"), &[]).await.status, StatusCode::NOT_FOUND);
    assert_eq!(me(&phone, &token).await, StatusCode::OK);

    // Rename; a bad name is refused with the reason.
    let r = kim.post(&format!("/settings/devices/{id}/rename"), &[("name", "  ")]).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("1 to 64 characters"));
    assert_eq!(
        kim.post(&format!("/settings/devices/{id}/rename"), &[("name", "Pixel")]).await.location().as_deref(),
        Some("/settings/devices?done=renamed")
    );
    assert_eq!(v1(&phone, "GET", "/api/v1/me", Some(&token), None, None).await.json["device"]["name"], "Pixel");

    // Revoked: the very next request is refused.
    assert_eq!(
        kim.post(&format!("/settings/devices/{id}/revoke"), &[]).await.location().as_deref(),
        Some("/settings/devices?done=removed")
    );
    assert_eq!(me(&phone, &token).await, StatusCode::UNAUTHORIZED);

    // The phone can unpair itself.
    let t2 = pair(&phone, &mut kim, "Tablet").await;
    assert_eq!(v1(&phone, "POST", "/api/v1/me/unpair", Some(&t2), None, None).await.status, StatusCode::NO_CONTENT);
    assert_eq!(me(&phone, &t2).await, StatusCode::UNAUTHORIZED);

    // Refused: the phone is told once, then the pairing is gone.
    let (code, p) = ask(&phone, "Unknown phone").await;
    let r = sam.post("/settings/devices/answer", &[("code", &code), ("name", ""), ("answer", "refuse")]).await;
    assert_eq!(r.location().as_deref(), Some("/settings/devices?done=refused"));
    assert_eq!(poll(&phone, &p).await, json!({ "state": "refused" }));
    assert_eq!(poll(&phone, &p).await, json!({ "state": "expired" }));

    // Expired before an answer, and approved but expired before collection.
    let (code, p) = ask(&phone, "Slow phone").await;
    sqlx::query("UPDATE pairings SET expires_at = now() - interval '1 second'").execute(&db.pool).await.unwrap();
    assert_eq!(poll(&phone, &p).await["state"], "expired");
    assert_eq!(kim.post("/settings/devices/code", &[("code", &code)]).await.status, StatusCode::UNPROCESSABLE_ENTITY);
    let (code, p) = ask(&phone, "Late phone").await;
    kim.post("/settings/devices/answer", &[("code", &code), ("name", "Late"), ("answer", "approve")]).await;
    sqlx::query("UPDATE pairings SET expires_at = now() - interval '1 second'").execute(&db.pool).await.unwrap();
    assert_eq!(poll(&phone, &p).await, json!({ "state": "expired" }));
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM devices").fetch_one(&db.pool).await.unwrap();
    assert_eq!(n, 0, "no device from an expired approval");

    // Unknown or malformed poll secrets look the same as expired ones.
    assert_eq!(poll(&phone, "nonsense").await["state"], "expired");
    assert_eq!(poll(&phone, &"A".repeat(43)).await["state"], "expired");

    db.drop().await;
}

#[tokio::test]
async fn accounts_disabled_or_reset_lose_their_devices() {
    let Some(db) = common::Db::new().await else { return };
    let phone = db.app();
    let mut kim = signed_in(&db, "kim").await;
    let (admin, _) = accounts::create(&db.pool, "root", "", true).await.unwrap();
    let kim_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE name = 'kim'").fetch_one(&db.pool).await.unwrap();

    let token = pair(&phone, &mut kim, "Phone").await;
    assert_eq!(me(&phone, &token).await, StatusCode::OK);
    let pass = accounts::reset_passphrase(&db.pool, kim_id).await.unwrap();
    assert_eq!(me(&phone, &token).await, StatusCode::UNAUTHORIZED, "a reset ends devices");

    let mut kim = Browser::new(db.app());
    kim.sign_in("kim", &pass).await;
    let token = pair(&phone, &mut kim, "Phone").await;
    // Approved but not collected when the account is disabled.
    let (code, p) = ask(&phone, "Other").await;
    kim.post("/settings/devices/answer", &[("code", &code), ("name", "Other"), ("answer", "approve")]).await;
    accounts::set_disabled(&db.pool, admin.id, kim_id, true).await.unwrap();
    assert_eq!(me(&phone, &token).await, StatusCode::UNAUTHORIZED, "disabling ends devices");
    assert_eq!(poll(&phone, &p).await["state"], "expired");
    // Enabling again does not bring them back.
    accounts::set_disabled(&db.pool, admin.id, kim_id, false).await.unwrap();
    assert_eq!(me(&phone, &token).await, StatusCode::UNAUTHORIZED);

    db.drop().await;
}

#[tokio::test]
async fn throttles_and_refusals() {
    let Some(db) = common::Db::new().await else { return };
    let phone = db.app();

    // Malformed requests get JSON reasons.
    let a = v1(&phone, "POST", "/api/v1/pairings", None, None, Some("{")).await;
    assert_eq!(a.status, StatusCode::BAD_REQUEST);
    assert_eq!(a.json["error"], "bad_request");
    let a = v1(&phone, "POST", "/api/v1/pairings", None, None, Some(r#"{"device_name":" "}"#)).await;
    assert_eq!(a.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(a.json["error"], "bad_name");
    let a = v1(&phone, "GET", "/api/v1/nothing", None, None, None).await;
    assert_eq!(a.status, StatusCode::NOT_FOUND);
    assert_eq!(a.json["error"], "not_found");

    // Asking for codes: 10 per address per window (the bad name counted).
    for i in 0..9 {
        let a = v1(&phone, "POST", "/api/v1/pairings", None, None, Some(r#"{"device_name":"P"}"#)).await;
        assert_eq!(a.status, StatusCode::CREATED, "{i}");
    }
    let a = v1(&phone, "POST", "/api/v1/pairings", None, None, Some(r#"{"device_name":"P"}"#)).await;
    assert_eq!(a.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(a.json["error"], "throttled");

    // Entering codes: 10 wrong ones per account, then even a right one waits.
    let (code, _) = ask(&db.app(), "Right").await;
    let mut kim = signed_in(&db, "kim").await;
    for _ in 0..10 {
        let r = kim.post("/settings/devices/code", &[("code", "AAAA-AAAA")]).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(r.body.contains("No device is waiting with that code"));
    }
    let r = kim.post("/settings/devices/code", &[("code", &code)]).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    let r = kim.post("/settings/devices/answer", &[("code", &code), ("name", "x"), ("answer", "approve")]).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "answering is throttled too");
    // Another account on another app (address) is not held up.
    let mut sam = signed_in(&db, "sam").await;
    assert_eq!(sam.post("/settings/devices/code", &[("code", &code)]).await.status, StatusCode::OK);

    // The settings page links to devices; a signed-out visit goes to login.
    assert!(kim.get("/settings").await.body.contains("href=\"/settings/devices\""));
    let mut anon = Browser::new(db.app());
    assert_eq!(anon.get("/settings/devices").await.location().as_deref(), Some("/login"));

    db.drop().await;
}
