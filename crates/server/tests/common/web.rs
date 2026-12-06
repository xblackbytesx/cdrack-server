//! A tiny browser for the router: keeps the session cookie, sends forms
//! with a same-origin `Origin` like a real browser.
#![allow(dead_code)]

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

pub const HOST: &str = "music.test";

pub struct Reply {
    pub status: StatusCode,
    pub headers: axum::http::HeaderMap,
    pub body: String,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string)
    }

    pub fn location(&self) -> Option<String> {
        self.header("location")
    }

    /// The text of the first `<code>` element (an issued passphrase).
    pub fn code(&self) -> Option<String> {
        let start = self.body.find("<code>")? + 6;
        let end = self.body[start..].find("</code>")? + start;
        Some(self.body[start..end].to_string())
    }
}

pub fn form(pairs: &[(&str, &str)]) -> String {
    let enc = |s: &str| {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
                b' ' => "+".into(),
                _ => format!("%{b:02X}"),
            })
            .collect::<String>()
    };
    pairs.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect::<Vec<_>>().join("&")
}

pub struct Browser {
    pub app: Router,
    pub cookie: Option<String>,
}

impl Browser {
    pub fn new(app: Router) -> Self {
        Browser { app, cookie: None }
    }

    async fn send(&mut self, req: Request<Body>) -> Reply {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        if let Some(set) = headers.get("set-cookie").and_then(|v| v.to_str().ok()) {
            let pair = set.split(';').next().unwrap_or("");
            self.cookie = match pair.split_once('=') {
                Some((_, "")) | None => None,
                Some(_) => Some(pair.to_string()),
            };
        }
        let body = res.into_body().collect().await.unwrap().to_bytes();
        Reply { status, headers, body: String::from_utf8_lossy(&body).into_owned() }
    }

    fn builder(&self, method: &str, path: &str) -> axum::http::request::Builder {
        let mut b = Request::builder().method(method).uri(path).header("host", HOST);
        if let Some(c) = &self.cookie {
            b = b.header("cookie", c);
        }
        b
    }

    /// A GET with extra headers, the body as bytes (audio, images).
    pub async fn get_raw(
        &mut self,
        path: &str,
        headers: &[(&str, &str)],
    ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let mut b = self.builder("GET", path);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let res = self.app.clone().oneshot(b.body(Body::empty()).unwrap()).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        (status, headers, body)
    }

    pub async fn get(&mut self, path: &str) -> Reply {
        let req = self.builder("GET", path).body(Body::empty()).unwrap();
        self.send(req).await
    }

    /// A form post from our own page.
    pub async fn post(&mut self, path: &str, pairs: &[(&str, &str)]) -> Reply {
        self.post_from(path, pairs, Some(&format!("https://{HOST}"))).await
    }

    /// A form post that starts a write run (decision 99): a redirect to the
    /// page following it, polled until the run ends; that page comes back.
    /// Anything but a redirect (a refusal) comes back as it is.
    #[allow(dead_code)]
    pub async fn post_run(&mut self, path: &str, pairs: &[(&str, &str)]) -> Reply {
        let r = self.post(path, pairs).await;
        if r.status != StatusCode::SEE_OTHER {
            return r;
        }
        let to = r.headers["location"].to_str().unwrap().to_string();
        for _ in 0..600 {
            let page = self.get(&to).await;
            if !page.body.contains("hx-trigger=\"every 2s\"") {
                return page;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("the run at {to} did not end");
    }

    /// A form post with a chosen `Origin` (None: no Origin header at all).
    pub async fn post_from(&mut self, path: &str, pairs: &[(&str, &str)], origin: Option<&str>) -> Reply {
        let mut b = self.builder("POST", path).header("content-type", "application/x-www-form-urlencoded");
        if let Some(o) = origin {
            b = b.header("origin", o);
        }
        let req = b.body(Body::from(form(pairs))).unwrap();
        self.send(req).await
    }

    /// A form post as htmx sends it (`HX-Request: true`).
    pub async fn post_htmx(&mut self, path: &str, pairs: &[(&str, &str)]) -> Reply {
        let req = self
            .builder("POST", path)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("origin", format!("https://{HOST}"))
            .header("hx-request", "true")
            .body(Body::from(form(pairs)))
            .unwrap();
        self.send(req).await
    }

    /// A multipart form post with one file field, as a browser sends it.
    pub async fn post_file(&mut self, path: &str, field: &str, file_name: &str, bytes: &[u8]) -> Reply {
        let boundary = "cdrack-test-boundary-7d9f";
        let mut body = Vec::new();
        body.extend(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{file_name}\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes());
        body.extend(bytes);
        body.extend(format!("\r\n--{boundary}--\r\n").as_bytes());
        let req = self
            .builder("POST", path)
            .header("content-type", format!("multipart/form-data; boundary={boundary}"))
            .header("origin", format!("https://{HOST}"))
            .body(Body::from(body))
            .unwrap();
        self.send(req).await
    }

    pub async fn sign_in(&mut self, name: &str, passphrase: &str) -> Reply {
        self.post("/login", &[("name", name), ("passphrase", passphrase)]).await
    }
}
