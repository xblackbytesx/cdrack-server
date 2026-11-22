//! Last.fm end to end against a stand-in (phase 3 step 6): connecting
//! through the sign-in round trip (state checked, used once, per account),
//! listens made while connected sent in signed batches with the catalog's
//! facts, ignored ones marked, old ones kept unsent, back-off on an outage,
//! a refused session waiting for a reconnect, now playing, disconnecting.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Form, State};
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use cdrack_server::lastfm::{self, Lastfm};
use cdrack_server::scan::{self, Outcome, Settings};
use cdrack_server::{accounts, libraries};
use common::audio;
use common::web::Browser;
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

const SECRET: &str = "sekrit";

#[derive(Default)]
struct Fake {
    calls: Vec<HashMap<String, String>>,
    /// The session key Last.fm currently accepts.
    key: String,
    down: bool,
}

type Shared = Arc<Mutex<Fake>>;

async fn fake_api(State(f): State<Shared>, Form(p): Form<HashMap<String, String>>) -> axum::response::Response {
    let mut f = f.lock().unwrap();
    f.calls.push(p.clone());
    let json = |v: serde_json::Value| axum::Json(v).into_response();
    let signed: Vec<(&str, String)> =
        p.iter().filter(|(k, _)| *k != "api_sig").map(|(k, v)| (k.as_str(), v.clone())).collect();
    if p.get("api_sig") != Some(&lastfm::sign(&signed, SECRET)) || p.get("api_key").map(String::as_str) != Some("KEY") {
        return json(serde_json::json!({ "error": 13, "message": "Invalid method signature supplied" }));
    }
    match p["method"].as_str() {
        "auth.getSession" if p["token"] == "good" => {
            json(serde_json::json!({ "session": { "name": "kimfm", "key": f.key, "subscriber": 0 } }))
        }
        "auth.getSession" => json(serde_json::json!({ "error": 14, "message": "Unauthorized Token" })),
        _ if p.get("sk") != Some(&f.key) => {
            (StatusCode::FORBIDDEN, axum::Json(serde_json::json!({ "error": 9, "message": "Invalid session key" })))
                .into_response()
        }
        _ if f.down => (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(serde_json::json!({ "error": 16, "message": "Temporarily unavailable" })),
        )
            .into_response(),
        "track.updateNowPlaying" => json(serde_json::json!({ "nowplaying": {} })),
        "track.scrobble" => {
            let items: Vec<serde_json::Value> = (0..50)
                .take_while(|i| p.contains_key(&format!("track[{i}]")))
                .map(|i| {
                    let ignored = p[&format!("track[{i}]")].contains("Ignore");
                    serde_json::json!({
                        "track": { "#text": p[&format!("track[{i}]")] },
                        "ignoredMessage": { "code": if ignored { "1" } else { "0" }, "#text": if ignored { "Artist was ignored" } else { "" } }
                    })
                })
                .collect();
            let accepted = items.iter().filter(|i| i["ignoredMessage"]["code"] == "0").count();
            let list = if items.len() == 1 { items[0].clone() } else { serde_json::Value::Array(items.clone()) };
            json(serde_json::json!({ "scrobbles": { "scrobble": list,
                "@attr": { "accepted": accepted, "ignored": items.len() - accepted } } }))
        }
        _ => json(serde_json::json!({ "error": 3, "message": "Invalid Method" })),
    }
}

async fn post_json(b: &Browser, path: &str, body: &serde_json::Value) -> StatusCode {
    let mut req = Request::builder()
        .method("POST")
        .uri(path)
        .header("host", "music.example")
        .header("origin", "https://music.example")
        .header("content-type", "application/json");
    if let Some(c) = &b.cookie {
        req = req.header("cookie", c);
    }
    let res = b.app.clone().oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
    let status = res.status();
    let _ = res.into_body().collect().await;
    status
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

fn listen(track: i64, ago_ms: i64) -> serde_json::Value {
    serde_json::json!({ "id": uuid::Uuid::new_v4().to_string(), "track": track,
        "started_at": now_ms() - ago_ms, "played_ms": 200_000 })
}

/// The state of each listen of this account, oldest first.
async fn states(db: &common::Db, user: i64) -> Vec<(String, Option<String>)> {
    sqlx::query_as("SELECT scrobble, scrobble_note FROM listens WHERE user_id = $1 ORDER BY started_at, id")
        .bind(user)
        .fetch_all(&db.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn connect_scrobble_and_recover() {
    let Some(db) = common::Db::new().await else { return };
    let fake: Shared = Arc::new(Mutex::new(Fake { key: "SK1".into(), ..Fake::default() }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}/2.0/", listener.local_addr().unwrap());
    let stand_in = axum::Router::new().route("/2.0/", axum::routing::post(fake_api)).with_state(fake.clone());
    tokio::spawn(async move { axum::serve(listener, stand_in).await.unwrap() });

    let lf = Lastfm::new(lastfm::Settings {
        key: "KEY".into(),
        secret: SECRET.into(),
        public_url: "https://music.example".into(),
        api_url: api,
        auth_url: "https://auth.example/api/auth/".into(),
    })
    .unwrap();
    let state = cdrack_server::AppState { lastfm: Some(lf.clone()), ..db.state() };
    let app = cdrack_server::router(state);

    let base = std::env::temp_dir().join(format!("cdrack-lastfm-{}", uuid::Uuid::new_v4().simple()));
    let music = base.join("music");
    std::fs::create_dir_all(music.join("A")).unwrap();
    std::fs::create_dir_all(base.join("cache")).unwrap();
    for (n, title, artist) in [("1", "Song One", "Band"), ("2", "Ignore Me", "Band"), ("3", "Three", "Band")] {
        let tags = [
            ("TITLE", title),
            ("ARTIST", artist),
            ("ALBUM", "Rec"),
            ("ALBUMARTIST", "Various Band"),
            ("TRACKNUMBER", n),
        ];
        std::fs::write(music.join(format!("A/0{n}.flac")), audio::flac(n.parse().unwrap(), 4_410, &tags, None))
            .unwrap();
    }
    let library =
        libraries::create(&db.pool, &db.state().scan.cache_dir, "Music", &[music.to_str().unwrap()]).await.unwrap();
    let settings = Settings { cache_dir: base.join("cache"), workers: 2 };
    assert!(matches!(scan::scan_library(&db.pool, library, &settings).await.unwrap(), Outcome::Done(_)));
    // Long enough to be a listen (the rule reads the catalog's length).
    sqlx::query("UPDATE tracks SET duration_ms = 200000").execute(&db.pool).await.unwrap();
    let tracks: Vec<i64> = sqlx::query_scalar("SELECT id FROM tracks ORDER BY path").fetch_all(&db.pool).await.unwrap();

    let mut people = Vec::new();
    for name in ["kim", "sam"] {
        let (u, pass) = accounts::create(&db.pool, name, name, false).await.unwrap();
        libraries::grant(&db.pool, library, u.id).await.unwrap();
        let mut b = Browser::new(app.clone());
        b.sign_in(name, &pass).await;
        people.push((u.id, b));
    }
    let (sam_id, mut sam) = people.pop().unwrap();
    let (kim, mut b) = people.pop().unwrap();
    let _ = sam_id;

    // Before connecting: offered; a listen is not for Last.fm.
    assert!(b.get("/settings").await.body.contains("Connect Last.fm"));
    assert_eq!(
        post_json(&b, "/api/listens", &serde_json::json!({ "listens": [listen(tracks[0], 3_600_000)] })).await,
        StatusCode::OK
    );
    assert_eq!(states(&db, kim).await, [("none".to_string(), None)]);

    // The sign-in round trip: Last.fm's page, back to our callback.
    let connect = |b: &mut Browser| {
        let mut b2 = Browser { app: b.app.clone(), cookie: b.cookie.clone() };
        async move {
            let r = b2.get("/settings/lastfm/connect").await;
            let to = r.location().unwrap_or_else(|| panic!("{} {}", r.status, r.body));
            let url = reqwest::Url::parse(&to).unwrap();
            assert_eq!(url.host_str(), Some("auth.example"));
            let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
            assert_eq!(q["api_key"], "KEY");
            let cb = reqwest::Url::parse(&q["cb"]).unwrap();
            assert!(q["cb"].starts_with("https://music.example/settings/lastfm/callback?state="), "{}", q["cb"]);
            cb.query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned()
        }
    };
    let state = connect(&mut b).await;
    // Someone else's state, a made-up one, a refused token (used up).
    assert_eq!(
        sam.get(&format!("/settings/lastfm/callback?state={state}&token=good")).await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(b.get("/settings/lastfm/callback?state=forged&token=good").await.status, StatusCode::BAD_REQUEST);
    let r = b.get(&format!("/settings/lastfm/callback?state={state}&token=bad")).await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY);
    assert!(r.body.contains("Unauthorized Token"), "{}", r.body);
    assert_eq!(
        b.get(&format!("/settings/lastfm/callback?state={state}&token=good")).await.status,
        StatusCode::BAD_REQUEST,
        "used once"
    );
    let state = connect(&mut b).await;
    let r = b.get(&format!("/settings/lastfm/callback?state={state}&token=good")).await;
    assert_eq!(r.location().as_deref(), Some("/settings?done=lastfm"));
    let page = b.get("/settings").await.body;
    assert!(page.contains("Scrobbling as <strong>kimfm</strong>") && page.contains("data-lastfm=\"on\""), "{page}");

    // Listens now wait for Last.fm; a 20-day-old one is too old.
    let batch = [
        listen(tracks[1], 20 * 86_400_000),
        listen(tracks[0], 600_000),
        listen(tracks[1], 400_000),
        listen(tracks[2], 200_000),
    ];
    post_json(&b, "/api/listens", &serde_json::json!({ "listens": batch })).await;
    fake.lock().unwrap().calls.clear();
    assert!(lastfm::send_next(&db.pool, &lf).await.unwrap());
    let got: Vec<(String, Option<String>)> = states(&db, kim).await;
    assert_eq!(
        got,
        [
            ("too_old".into(), None),
            ("none".into(), None),
            ("sent".into(), None),
            ("failed".into(), Some("ignored by Last.fm: Artist was ignored".into())),
            ("sent".into(), None),
        ]
    );
    {
        let f = fake.lock().unwrap();
        assert_eq!(f.calls.len(), 1);
        let c = &f.calls[0];
        assert_eq!((c["method"].as_str(), c["sk"].as_str()), ("track.scrobble", "SK1"));
        assert_eq!(
            (c["artist[0]"].as_str(), c["track[0]"].as_str(), c["album[0]"].as_str()),
            ("Band", "Song One", "Rec")
        );
        assert_eq!(
            (c["albumArtist[0]"].as_str(), c["trackNumber[0]"].as_str(), c["duration[0]"].as_str()),
            ("Various Band", "1", "200")
        );
        assert!(!c.contains_key("track[3]"), "the old one is not sent");
        let ts: i64 = c["timestamp[0]"].parse().unwrap();
        assert!((ts - (now_ms() - 600_000) / 1000).abs() < 30, "the start time");
    }
    assert!(!lastfm::send_next(&db.pool, &lf).await.unwrap(), "nothing left");

    // Now playing, sent in the background.
    assert_eq!(
        post_json(&b, "/api/now-playing", &serde_json::json!({ "track": tracks[2] })).await,
        StatusCode::NO_CONTENT
    );
    let mut seen = false;
    for _ in 0..50 {
        if fake.lock().unwrap().calls.iter().any(|c| c["method"] == "track.updateNowPlaying" && c["track"] == "Three") {
            seen = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(seen, "now playing reached Last.fm");

    // An outage: the listen waits, the account backs off a minute.
    fake.lock().unwrap().down = true;
    post_json(&b, "/api/listens", &serde_json::json!({ "listens": [listen(tracks[2], 1_000)] })).await;
    assert!(lastfm::send_next(&db.pool, &lf).await.unwrap());
    let (failures, wait): (i32, f64) = sqlx::query_as(
        "SELECT failures, extract(epoch FROM retry_after - now())::float8 FROM lastfm_accounts WHERE user_id = $1",
    )
    .bind(kim)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(failures == 1 && (50.0..=61.0).contains(&wait), "{failures} {wait}");
    assert_eq!(states(&db, kim).await.last().unwrap().0, "pending");
    assert!(!lastfm::send_next(&db.pool, &lf).await.unwrap(), "backing off");
    assert!(b.get("/settings").await.body.contains("Trying again later: Last.fm error 16"));
    fake.lock().unwrap().down = false;
    sqlx::query("UPDATE lastfm_accounts SET retry_after = now() - interval '1 second'")
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(lastfm::send_next(&db.pool, &lf).await.unwrap());
    assert_eq!(states(&db, kim).await.last().unwrap().0, "sent");

    // More than a batch: 50, then the rest.
    sqlx::query(
        "INSERT INTO listens (user_id, track_id, client_id, started_at, played_ms, source, title, artist, scrobble) \
         SELECT $1, $2, gen_random_uuid(), now() - (i || ' minutes')::interval, 200000, 'web', 'T' || i, 'Band', 'pending' \
         FROM generate_series(1, 60) i",
    )
    .bind(kim)
    .bind(tracks[0])
    .execute(&db.pool)
    .await
    .unwrap();
    fake.lock().unwrap().calls.clear();
    assert!(lastfm::send_next(&db.pool, &lf).await.unwrap());
    assert!(lastfm::send_next(&db.pool, &lf).await.unwrap());
    let sizes: Vec<usize> =
        fake.lock().unwrap().calls.iter().map(|c| c.keys().filter(|k| k.starts_with("track[")).count()).collect();
    assert_eq!(sizes, [50, 10]);

    // Last.fm revokes the session: the account waits for a reconnect.
    fake.lock().unwrap().key = "SK2".into();
    post_json(&b, "/api/listens", &serde_json::json!({ "listens": [listen(tracks[0], 1_000)] })).await;
    assert!(lastfm::send_next(&db.pool, &lf).await.unwrap());
    let page = b.get("/settings").await.body;
    assert!(page.contains("Last.fm no longer accepts this connection") && page.contains("Connect again"), "{page}");
    assert!(!page.contains("data-lastfm"), "no now playing while broken");
    assert!(!lastfm::send_next(&db.pool, &lf).await.unwrap(), "nothing sent while broken");
    let state = connect(&mut b).await;
    b.get(&format!("/settings/lastfm/callback?state={state}&token=good")).await;
    assert!(lastfm::send_next(&db.pool, &lf).await.unwrap());
    assert_eq!(states(&db, kim).await.last().unwrap().0, "sent", "sent after reconnecting");

    // Disconnect: the key is gone; what waits is no longer for Last.fm.
    post_json(&b, "/api/listens", &serde_json::json!({ "listens": [listen(tracks[0], 500)] })).await;
    assert_eq!(
        b.post("/settings/lastfm/disconnect", &[]).await.location().as_deref(),
        Some("/settings?done=lastfm-off")
    );
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM lastfm_accounts").fetch_one(&db.pool).await.unwrap();
    assert_eq!(left, 0);
    assert_eq!(states(&db, kim).await.last().unwrap().0, "none");
    assert!(b.get("/settings").await.body.contains("Connect Last.fm"));

    let _ = std::fs::remove_dir_all(&base);
    db.drop().await;
}
