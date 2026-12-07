//! Black-box TCP HTTP coverage for the `lumid` binary.
//!
//! The process under test is `env!("CARGO_BIN_EXE_lumid")`. A local Axum upstream
//! stands in for capture pages, discovery HTML, and conditional GET. Nothing in
//! this file links `lumid` as a library.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode as MockStatus};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use reqwest::header::HeaderMap as RespHeaders;
use reqwest::StatusCode;
use serde_json::{json, Value};

const ALPHA_TITLE: &str = "Lumi capture alpha dispatch";
const BETA_TITLE: &str = "Lumi capture beta notes";
const CJK_TITLE: &str = "日本央行维持利率不变";
const CLIENT_RSSHUB_OVERRIDE: &str = "http://evil.example/m2-client-rsshub-override";
const SSRF_MESSAGE: &str = "Target URL is blocked by SSRF security policy";
const REDOS_PATTERN: &str = "(a{100}){100}";

const CAPTURE_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
<head><meta charset="utf-8"><title>M2 Capture Page</title></head>
<body>
<main>
<article class="card">
  <h2 class="title"><a href="https://example.com/m2/alpha">Lumi capture alpha dispatch</a></h2>
  <span class="author">Ada</span>
  <time datetime="2026-03-01T12:00:00Z">March 1</time>
  <p class="body">Alpha body sentence one. Alpha body sentence two anchors the reading coordinates.</p>
  <img src="https://cdn.example.org/m2/alpha.jpg" alt="alpha cover">
</article>
<article class="card">
  <h2 class="title"><a href="https://example.com/m2/beta">Lumi capture beta notes</a></h2>
  <span class="author">Bo</span>
  <time datetime="2026-03-02T12:00:00Z">March 2</time>
  <p class="body">Beta summary sentence for the second captured card.</p>
  <img src="https://cdn.example.org/m2/beta.jpg" alt="beta cover">
</article>
</main>
</body>
</html>
"#;

const PORTAL_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Lumi Portal</title>
  <link rel="alternate" type="application/rss+xml" title="Evil script" href="javascript:alert(1)">
  <link rel="alternate" type="application/rss+xml" title="Portal RSS" href="/portal.rss">
  <script type="application/ld+json">
  {
    "@context": "https://schema.org",
    "@type": "ItemList",
    "itemListElement": [
      {"@type": "ListItem", "position": 1, "name": "Portal alpha", "url": "https://example.com/portal/a"},
      {"@type": "ListItem", "position": 2, "name": "Portal beta", "url": "https://example.com/portal/b"}
    ]
  }
  </script>
</head>
<body>
  <article class="post">
    <h2><a href="https://example.com/portal/a">Portal alpha</a></h2>
    <p>First declarative sample for discovery.</p>
  </article>
  <article class="post">
    <h2><a href="https://example.com/portal/b">Portal beta</a></h2>
    <p>Second declarative sample for discovery.</p>
  </article>
</body>
</html>
"#;

const PORTAL_RSS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel>
<title>Portal RSS</title>
<link>https://example.com/portal</link>
<item>
<guid>portal-item-1</guid>
<title>Portal alternate item</title>
<link>https://example.com/portal/1</link>
<description>Verified alternate feed.</description>
</item>
</channel></rss>
"#;

const CATALOG_IDS: &[&str] = &[
    "hackernews",
    "lobsters",
    "github-trending",
    "arxiv-recent",
    "generic-photo-gallery",
    "generic-forum-thread",
];

#[derive(Clone)]
struct MockHits {
    hits: Arc<AtomicUsize>,
    conditional_hits: Arc<AtomicUsize>,
}

struct MockUpstream {
    port: u16,
    hits: Arc<AtomicUsize>,
    conditional_hits: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl MockUpstream {
    async fn spawn() -> Self {
        let hits = Arc::new(AtomicUsize::new(0));
        let conditional_hits = Arc::new(AtomicUsize::new(0));
        let state = MockHits {
            hits: Arc::clone(&hits),
            conditional_hits: Arc::clone(&conditional_hits),
        };
        let app = Router::new()
            .route("/capture-page", get(capture_page))
            .route("/portal", get(portal_page))
            .route("/portal.rss", get(portal_feed))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock upstream");
        let port = listener.local_addr().expect("mock port").port();
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .unwrap_or_else(|err| panic!("mock upstream stopped: {err}"));
        });
        Self {
            port,
            hits,
            conditional_hits,
            task,
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    fn conditional_hits(&self) -> usize {
        self.conditional_hits.load(Ordering::SeqCst)
    }

    async fn wait_ready(&self, client: &reqwest::Client) {
        let url = format!("http://127.0.0.1:{}/portal", self.port);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if client.get(&url).send().await.is_ok() {
                return;
            }
            if Instant::now() >= deadline {
                panic!("mock upstream did not accept connections on {}", self.port);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

impl Drop for MockUpstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn capture_page(State(state): State<MockHits>, headers: HeaderMap) -> Response {
    state.hits.fetch_add(1, Ordering::SeqCst);
    let conditional = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("cap-v1"));
    if conditional {
        state.conditional_hits.fetch_add(1, Ordering::SeqCst);
        return Response::builder()
            .status(MockStatus::NOT_MODIFIED)
            .header(header::ETAG, "\"cap-v1\"")
            .body(Body::empty())
            .expect("304 response");
    }
    html_response(CAPTURE_HTML, Some("\"cap-v1\""))
}

async fn portal_page() -> Response {
    html_response(PORTAL_HTML, None)
}

async fn portal_feed() -> Response {
    Response::builder()
        .status(MockStatus::OK)
        .header(header::CONTENT_TYPE, "application/rss+xml; charset=utf-8")
        .body(Body::from(PORTAL_RSS))
        .expect("rss response")
}

fn html_response(body: &'static str, etag: Option<&str>) -> Response {
    let mut builder = Response::builder()
        .status(MockStatus::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8");
    if let Some(etag) = etag {
        builder = builder.header(header::ETAG, etag);
    }
    builder.body(Body::from(body)).expect("html response")
}

struct LumidGuard {
    child: Option<Child>,
    stderr_thread: Option<JoinHandle<()>>,
    log: Arc<Mutex<String>>,
}

impl LumidGuard {
    fn spawn(port: u16, data_dir: &Path, mock_port: u16) -> Self {
        let log = Arc::new(Mutex::new(String::new()));
        let mut command = Command::new(env!("CARGO_BIN_EXE_lumid"));
        command
            .arg("serve")
            .arg("--bind")
            .arg(format!("127.0.0.1:{port}"))
            .arg("--data-dir")
            .arg(data_dir)
            .env("LUMID_SSRF_ALLOW_HOSTS", format!("127.0.0.1:{mock_port}"))
            .env(
                "LUMID_RSSHUB_BASE_URL",
                format!("http://127.0.0.1:{mock_port}/rsshub"),
            )
            .env("LUMID_POLL_INTERVAL_MS", "600000")
            .current_dir(data_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn lumid");
        let mut stderr = child.stderr.take().expect("lumid stderr");
        let log_for_thread = Arc::clone(&log);
        let stderr_thread = std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            loop {
                match stderr.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let text = String::from_utf8_lossy(&buf[..n]);
                        let mut guard = log_for_thread
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        push_log(&mut guard, &text);
                    }
                }
            }
        });
        Self {
            child: Some(child),
            stderr_thread: Some(stderr_thread),
            log,
        }
    }

    fn exited(&mut self) -> Option<ExitStatus> {
        let child = self.child.as_mut()?;
        match child.try_wait() {
            Ok(status) => status,
            Err(err) => panic!("lumid try_wait failed: {err}"),
        }
    }

    fn log_tail(&self) -> String {
        self.log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl Drop for LumidGuard {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

fn push_log(buf: &mut String, chunk: &str) {
    const MAX: usize = 64 * 1024;
    buf.push_str(chunk);
    if buf.len() <= MAX {
        return;
    }
    let mut start = buf.len() - MAX / 2;
    while start < buf.len() && !buf.is_char_boundary(start) {
        start += 1;
    }
    buf.drain(..start);
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve lumid port");
    listener.local_addr().expect("lumid port").port()
}

enum Auth<'a> {
    None,
    Bearer(&'a str),
    Cookie(&'a str),
}

struct Api {
    client: reqwest::Client,
    base: String,
    log: Arc<Mutex<String>>,
}

impl Api {
    fn new(port: u16, log: Arc<Mutex<String>>) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(240))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("reqwest client");
        Self {
            client,
            base: format!("http://127.0.0.1:{port}"),
            log,
        }
    }

    async fn wait_healthy(&self, lumid: &mut LumidGuard) {
        let deadline = Instant::now() + Duration::from_secs(30);
        let url = format!("{}/api/v1/health", self.base);
        loop {
            if let Some(status) = lumid.exited() {
                panic!("lumid exited {status}; stderr: {}", lumid.log_tail());
            }
            if let Ok(resp) = self.client.get(&url).send().await {
                if resp.status() == StatusCode::OK {
                    let headers = resp.headers().clone();
                    let text = resp.text().await.unwrap_or_default();
                    assert_no_referrer(&headers);
                    let body = parse_body(&text);
                    assert_eq!(body["status"].as_str(), Some("ok"), "{body}");
                    assert_eq!(body["service"].as_str(), Some("lumid"), "{body}");
                    return;
                }
            }
            if Instant::now() >= deadline {
                panic!("lumid health timed out; stderr: {}", lumid.log_tail());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn get(
        &self,
        path: &str,
        auth: Auth<'_>,
        query: Option<&Value>,
    ) -> (StatusCode, RespHeaders, Value) {
        let url = format!("{}{path}", self.base);
        let mut req = self.client.get(url);
        req = apply_auth(req, auth);
        if let Some(query) = query {
            req = req.query(query);
        }
        self.exchange(req, path).await
    }

    async fn post(
        &self,
        path: &str,
        auth: Auth<'_>,
        origin: Option<&str>,
        body: &Value,
    ) -> (StatusCode, RespHeaders, Value) {
        let url = format!("{}{path}", self.base);
        let mut req = self.client.post(url).json(body);
        req = apply_auth(req, auth);
        if let Some(origin) = origin {
            req = req.header(reqwest::header::ORIGIN, origin);
        }
        self.exchange(req, path).await
    }

    async fn exchange(
        &self,
        req: reqwest::RequestBuilder,
        what: &str,
    ) -> (StatusCode, RespHeaders, Value) {
        let resp = match req.send().await {
            Ok(resp) => resp,
            Err(err) => {
                let log = self
                    .log
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                panic!("{what} transport error: {err}; lumid stderr: {log}");
            }
        };
        let status = resp.status();
        let headers = resp.headers().clone();
        let text = resp.text().await.unwrap_or_default();
        (status, headers, parse_body(&text))
    }
}

fn apply_auth(req: reqwest::RequestBuilder, auth: Auth<'_>) -> reqwest::RequestBuilder {
    match auth {
        Auth::None => req,
        Auth::Bearer(token) => req.bearer_auth(token),
        Auth::Cookie(token) => req.header(reqwest::header::COOKIE, format!("lumi_session={token}")),
    }
}

fn parse_body(text: &str) -> Value {
    if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string()))
    }
}

fn assert_no_referrer(headers: &RespHeaders) {
    let value = headers
        .get(reqwest::header::REFERRER_POLICY)
        .and_then(|header| header.to_str().ok())
        .unwrap_or("");
    assert_eq!(value, "no-referrer");
}

fn expect_status(what: &str, status: StatusCode, expected: StatusCode, body: &Value) {
    assert_eq!(status, expected, "{what}: {body}");
}

fn as_array<'a>(value: &'a Value, key: &str) -> &'a Vec<Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{key} array missing in {value}"))
}

fn root_array(value: &Value) -> &[Value] {
    value
        .as_array()
        .unwrap_or_else(|| panic!("expected JSON array, got {value}"))
}

fn as_u64(value: &Value, key: &str) -> u64 {
    value
        .get(key)
        .and_then(Value::as_u64)
        .unwrap_or_else(|| panic!("{key} number missing in {value}"))
}

fn json_str<'a>(value: &'a Value, key: &str) -> &'a str {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("{key} string missing in {value}"))
}

struct Session {
    admin_token: String,
    member_token: String,
}

struct PageRun {
    ids: Vec<String>,
    total: u64,
    pages: usize,
}

#[derive(Clone, Copy)]
enum StreamFetch<'a> {
    Get(&'a [(&'a str, &'a str)]),
    Post {
        sort: &'a str,
        collapse: bool,
        limit: u64,
    },
}

#[tokio::test]
async fn m2_http_api_black_box_e2e() {
    let mock = MockUpstream::spawn().await;
    let data = tempfile::tempdir().expect("temp data dir");
    let port = free_port();
    let mut lumid = LumidGuard::spawn(port, data.path(), mock.port);
    let api = Api::new(port, Arc::clone(&lumid.log));
    mock.wait_ready(&api.client).await;
    api.wait_healthy(&mut lumid).await;

    let session = auth_csrf_and_tenants(&api).await;
    pause_onboarding(&api, &session.admin_token).await;
    pause_onboarding(&api, &session.member_token).await;

    assert_site_catalog(&api, &session.admin_token).await;
    assert_github_rsshub_bridge(&api, &session.admin_token, mock.port).await;
    assert_portal_discovery(&api, &session.admin_token, mock.port).await;
    assert_member_ssrf_blocked(&api, &session.member_token, &mock).await;
    assert_admin_capture_refresh(&api, &session.admin_token, &mock).await;
    assert_stream_cluster_and_detail(&api, &session).await;
    assert_rules_and_sync(&api, &session.admin_token).await;
}

async fn auth_csrf_and_tenants(api: &Api) -> Session {
    let (status, headers, body) = api
        .post(
            "/api/v1/auth/setup",
            Auth::None,
            None,
            &json!({
                "username": "zephyr",
                "password": "admin-password-123"
            }),
        )
        .await;
    expect_status("setup", status, StatusCode::OK, &body);
    assert_no_referrer(&headers);
    assert_eq!(body["user"]["role"].as_str(), Some("admin"), "{body}");
    let admin_token = json_str(&body, "session_token").to_string();
    assert!(!admin_token.is_empty());

    let (status, headers, body) = api
        .post(
            "/api/v1/admin/invites",
            Auth::Cookie(&admin_token),
            Some("https://evil.example"),
            &json!({"note": "evil-origin"}),
        )
        .await;
    expect_status("csrf", status, StatusCode::FORBIDDEN, &body);
    assert_no_referrer(&headers);
    assert_eq!(body["code"].as_str(), Some("forbidden"), "{body}");

    let (status, _, invites) = api
        .get("/api/v1/admin/invites", Auth::Bearer(&admin_token), None)
        .await;
    expect_status("list invites", status, StatusCode::OK, &invites);
    assert!(
        root_array(&invites)
            .iter()
            .all(|invite| invite["note"].as_str() != Some("evil-origin")),
        "cross-origin cookie mutation must not create an invite: {invites}"
    );

    let (status, _, body) = api
        .post(
            "/api/v1/admin/invites",
            Auth::Bearer(&admin_token),
            None,
            &json!({"note": "Alice Account", "expires_in_hours": 48}),
        )
        .await;
    expect_status("create invite", status, StatusCode::CREATED, &body);
    let invite_code = json_str(&body, "invite_code").to_string();
    assert!(!invite_code.is_empty(), "{body}");

    let (status, _, body) = api
        .post(
            "/api/v1/auth/activate",
            Auth::None,
            None,
            &json!({
                "invite_code": invite_code,
                "username": "alice",
                "password": "alice-password-123"
            }),
        )
        .await;
    expect_status("activate", status, StatusCode::OK, &body);
    assert_eq!(body["user"]["role"].as_str(), Some("member"), "{body}");
    let member_token = json_str(&body, "session_token").to_string();
    assert_ne!(member_token, admin_token);

    Session {
        admin_token,
        member_token,
    }
}

async fn pause_onboarding(api: &Api, token: &str) {
    let (status, _, body) = api
        .post(
            "/api/v1/events/commit",
            Auth::Bearer(token),
            None,
            &json!({
                "commands": [{
                    "op": "upsert_subscription",
                    "id": "sub_lumi_system",
                    "source_id": "src_lumi_system",
                    "folder": "精读导览",
                    "title_override": null,
                    "view_mode": "article",
                    "is_muted": false,
                    "is_paused": true,
                    "sort_order": 0
                }]
            }),
        )
        .await;
    expect_status("pause onboarding feed", status, StatusCode::OK, &body);
}

async fn assert_site_catalog(api: &Api, token: &str) {
    let (status, headers, body) = api
        .get("/api/v1/sources/catalog", Auth::Bearer(token), None)
        .await;
    expect_status("catalog", status, StatusCode::OK, &body);
    assert_no_referrer(&headers);
    let entries = root_array(&body);
    assert!(
        entries.len() >= 6,
        "built-in catalog should have at least 6 templates, got {}",
        entries.len()
    );
    let ids: HashSet<&str> = entries
        .iter()
        .filter_map(|entry| entry["id"].as_str())
        .collect();
    for id in CATALOG_IDS {
        assert!(ids.contains(id), "catalog missing {id}: {body}");
    }
}

async fn assert_github_rsshub_bridge(api: &Api, token: &str, mock_port: u16) {
    let (status, _, body) = api
        .post(
            "/api/v1/sources/discover",
            Auth::Bearer(token),
            None,
            &json!({
                "url": "https://github.com/rust-lang/rust",
                "rsshub_base_url": CLIENT_RSSHUB_OVERRIDE
            }),
        )
        .await;
    expect_status("github discover", status, StatusCode::OK, &body);
    let serialized = body.to_string();
    assert!(
        !serialized.contains(CLIENT_RSSHUB_OVERRIDE),
        "client RSSHub override must be ignored: {body}"
    );
    let base = format!("http://127.0.0.1:{mock_port}/rsshub/");
    let feeds: Vec<&str> = as_array(&body, "candidates")
        .iter()
        .filter(|candidate| candidate["method"].as_str() == Some("rsshub_bridge"))
        .filter_map(|candidate| candidate["feed_url"].as_str())
        .collect();
    assert!(
        feeds.len() >= 2,
        "expected RSSHub bridge candidates, got {body}"
    );
    for feed in &feeds {
        assert!(
            feed.starts_with(&base),
            "RSSHub feed {feed} must use LUMID_RSSHUB_BASE_URL ({base})"
        );
    }
    assert!(
        feeds
            .iter()
            .any(|feed| feed.contains("/rsshub/github/issue/rust-lang/rust")),
        "missing GitHub issues route: {feeds:?}"
    );
    assert!(
        feeds
            .iter()
            .any(|feed| feed.contains("/rsshub/github/pull/rust-lang/rust")),
        "missing GitHub pulls route: {feeds:?}"
    );
}

async fn assert_portal_discovery(api: &Api, token: &str, mock_port: u16) {
    let portal = format!("http://127.0.0.1:{mock_port}/portal");
    let (status, _, body) = api
        .post(
            "/api/v1/sources/discover",
            Auth::Bearer(token),
            None,
            &json!({ "url": portal }),
        )
        .await;
    expect_status("portal discover", status, StatusCode::OK, &body);
    let candidates = as_array(&body, "candidates");
    for candidate in candidates {
        let rendered = candidate.to_string();
        assert!(
            !rendered.to_ascii_lowercase().contains("javascript:"),
            "javascript: alternate leaked into discovery: {candidate}"
        );
    }
    assert!(
        candidates.iter().any(|candidate| {
            candidate["method"].as_str() == Some("html_alternate_link")
                && candidate["feed_url"]
                    .as_str()
                    .is_some_and(|url| url.ends_with("/portal.rss"))
        }),
        "missing rel=alternate feed: {body}"
    );
    assert!(
        candidates.iter().any(|candidate| {
            candidate["method"].as_str() == Some("json_ld")
                && candidate["capture_rule"]["use_json_ld"].as_bool() == Some(true)
        }),
        "missing JSON-LD capture candidate: {body}"
    );
    assert!(
        candidates.iter().any(|candidate| {
            candidate["method"].as_str() == Some("declarative_heuristic")
                && candidate["sample_count"].as_u64().unwrap_or(0) >= 2
        }),
        "missing declarative capture candidate: {body}"
    );
}

fn capture_rule(list_url: &str) -> Value {
    json!({
        "list_url": list_url,
        "item_selector": "article.card",
        "title_selector": "h2.title a",
        "link_selector": "h2.title a",
        "link_attr": "href",
        "summary_selector": "p.body",
        "author_selector": "span.author",
        "published_selector": "time",
        "published_attr": "datetime",
        "content_selector": "p.body",
        "image_selector": "img",
        "use_json_ld": false,
        "max_items": 10
    })
}

fn assert_ssrf_blocked(body: &Value, mock_port: u16) {
    assert_eq!(body["code"].as_str(), Some("ssrf_blocked"), "{body}");
    assert_eq!(body["message"].as_str(), Some(SSRF_MESSAGE), "{body}");
    let rendered = body.to_string();
    assert!(
        !rendered.contains("127.0.0.1"),
        "SSRF error leaked an internal address: {rendered}"
    );
    assert!(
        !rendered.contains(&mock_port.to_string()),
        "SSRF error leaked the upstream port: {rendered}"
    );
}

async fn assert_member_ssrf_blocked(api: &Api, token: &str, mock: &MockUpstream) {
    let list_url = format!("http://127.0.0.1:{}/capture-page", mock.port);
    let preview = json!({ "rule": capture_rule(&list_url) });
    let subscribe = json!({
        "rule": capture_rule(&list_url),
        "title": "Member must not capture",
        "folder": "Blocked",
        "view_mode": "article"
    });
    let before = mock.hits();
    let (status, headers, body) = api
        .post(
            "/api/v1/sources/preview-capture",
            Auth::Bearer(token),
            None,
            &preview,
        )
        .await;
    expect_status("member preview", status, StatusCode::FORBIDDEN, &body);
    assert_no_referrer(&headers);
    assert_ssrf_blocked(&body, mock.port);

    let (status, _, body) = api
        .post(
            "/api/v1/sources/subscribe-capture",
            Auth::Bearer(token),
            None,
            &subscribe,
        )
        .await;
    expect_status("member subscribe", status, StatusCode::FORBIDDEN, &body);
    assert_ssrf_blocked(&body, mock.port);
    assert_eq!(
        mock.hits(),
        before,
        "PublicOnly tenant must not fetch the operator allow-list"
    );
}

async fn assert_admin_capture_refresh(api: &Api, token: &str, mock: &MockUpstream) {
    let list_url = format!("http://127.0.0.1:{}/capture-page", mock.port);
    let (status, _, body) = api
        .post(
            "/api/v1/sources/preview-capture",
            Auth::Bearer(token),
            None,
            &json!({ "rule": capture_rule(&list_url) }),
        )
        .await;
    expect_status("admin preview", status, StatusCode::OK, &body);
    let titles: Vec<&str> = as_array(&body, "items")
        .iter()
        .filter_map(|item| item["title"].as_str())
        .collect();
    assert!(titles.contains(&ALPHA_TITLE), "{body}");
    assert!(titles.contains(&BETA_TITLE), "{body}");
    assert_eq!(mock.hits(), 1, "preview should fetch the capture page once");
    assert_eq!(mock.conditional_hits(), 0);

    let (status, _, body) = api
        .post(
            "/api/v1/sources/subscribe-capture",
            Auth::Bearer(token),
            None,
            &json!({
                "rule": capture_rule(&list_url),
                "title": "M2 Capture",
                "folder": "Capture",
                "view_mode": "gallery"
            }),
        )
        .await;
    expect_status("admin subscribe", status, StatusCode::OK, &body);
    assert_eq!(
        body["source"]["kind"].as_str(),
        Some("web_capture"),
        "{body}"
    );
    assert!(as_u64(&body["refresh"], "ingested_count") >= 2, "{body}");
    let source_id = json_str(&body["source"], "id").to_string();
    assert_eq!(mock.hits(), 2);

    let before_total = stream_total(api, token).await;
    let before_conditional = mock.conditional_hits();
    // `force: true` drops the stored ETag in `list_refresh_targets`, so the
    // conditional 304 path is the validator-preserving manual refresh.
    let (status, _, body) = api
        .post(
            "/api/v1/sources/refresh",
            Auth::Bearer(token),
            None,
            &json!({
                "source_ids": [source_id],
                "force": false
            }),
        )
        .await;
    expect_status("refresh", status, StatusCode::OK, &body);
    let outcomes = as_array(&body, "outcomes");
    assert_eq!(outcomes.len(), 1, "{body}");
    assert_eq!(
        outcomes[0]["outcome"].as_str(),
        Some("not_modified"),
        "{body}"
    );
    assert_eq!(outcomes[0]["http_status"].as_u64(), Some(304), "{body}");
    assert_eq!(outcomes[0]["ingested_count"].as_u64(), Some(0), "{body}");
    let not_modified = outcomes
        .iter()
        .filter(|outcome| outcome["outcome"].as_str() == Some("not_modified"))
        .count();
    let ingested_documents = as_u64(&body, "total_ingested");
    assert_eq!(not_modified, 1, "{body}");
    assert_eq!(ingested_documents, 0, "{body}");
    assert!(
        mock.conditional_hits() > before_conditional,
        "refresh must send If-None-Match: cap-v1"
    );
    assert_eq!(stream_total(api, token).await, before_total);
}

async fn stream_total(api: &Api, token: &str) -> u64 {
    let query = json!({ "limit": "1" });
    let (status, _, body) = api
        .get(
            "/api/v1/documents/stream",
            Auth::Bearer(token),
            Some(&query),
        )
        .await;
    expect_status("stream total", status, StatusCode::OK, &body);
    as_u64(&body, "total_matching")
}

async fn assert_stream_cluster_and_detail(api: &Api, session: &Session) {
    seed_cross_source_stories(api, &session.admin_token).await;

    let chrono_pairs = [
        ("limit", "2"),
        ("sort_mode", "chronological"),
        ("collapse_stories", "false"),
        ("filter", "all"),
    ];
    let get_run = drain_stream(api, &session.admin_token, &StreamFetch::Get(&chrono_pairs)).await;
    assert!(
        get_run.pages >= 2,
        "GET stream did not expose a second page"
    );
    assert_eq!(get_run.ids.len() as u64, get_run.total);
    assert_eq!(get_run.total, 6, "welcome + 2 captures + 3 CJK stories");

    let post_run = drain_stream(
        api,
        &session.admin_token,
        &StreamFetch::Post {
            sort: "chronological",
            collapse: false,
            limit: 2,
        },
    )
    .await;
    assert_eq!(post_run.ids, get_run.ids, "GET and POST cursors diverged");
    assert_eq!(post_run.total, get_run.total);

    let anti_pairs = [
        ("limit", "2"),
        ("sort_mode", "anti_bubble"),
        ("collapse_stories", "false"),
        ("filter", "all"),
    ];
    let anti_run = drain_stream(api, &session.admin_token, &StreamFetch::Get(&anti_pairs)).await;
    assert!(anti_run.pages >= 2, "anti-bubble stream did not paginate");
    assert_eq!(anti_run.total, get_run.total);
    assert_eq!(id_set(&anti_run.ids), id_set(&get_run.ids));

    let first_rank = anti_bubble_ids(api, &session.admin_token).await;
    let second_rank = anti_bubble_ids(api, &session.admin_token).await;
    assert_eq!(first_rank, second_rank, "anti-bubble order was not stable");
    assert_eq!(first_rank.len() as u64, get_run.total);

    assert_gallery_filter(api, &session.admin_token).await;
    assert_story_collapse(api, &session.admin_token).await;
    assert_multimodal_kinds(api, &session.admin_token).await;

    let alpha_id = document_id_by_title(api, &session.admin_token, ALPHA_TITLE).await;
    assert_document_detail(api, &session.admin_token, &alpha_id).await;

    let (status, _, body) = api
        .get(
            "/api/v1/documents/detail",
            Auth::Bearer(&session.member_token),
            Some(&json!({ "id": alpha_id })),
        )
        .await;
    expect_status("member detail", status, StatusCode::NOT_FOUND, &body);
    assert_eq!(body["code"].as_str(), Some("not_found"), "{body}");
    let member_ids = all_stream_ids(api, &session.member_token).await;
    assert!(
        !member_ids.iter().any(|id| id == &alpha_id),
        "member stream leaked an admin document"
    );
}

async fn seed_cross_source_stories(api: &Api, token: &str) {
    let (status, _, body) = api
        .post(
            "/api/v1/events/commit",
            Auth::Bearer(token),
            None,
            &json!({
                "commands": [
                    source_cmd("src_m2_asahi", "Asahi Wire", "https://asahi.example"),
                    source_cmd("src_m2_nhk", "NHK Wire", "https://nhk.example"),
                    source_cmd("src_m2_reuters", "Reuters Wire", "https://reuters.example"),
                    story_cmd(
                        "doc_m2_cjk_a",
                        "src_m2_asahi",
                        "https://asahi.example/cjk",
                        "Asahi",
                        "音频简报同步发布。",
                        1_770_000_000_000_i64,
                        attachment(
                            "https://cdn.example.org/m2/brief.mp3",
                            "audio/mpeg",
                            "audio",
                            "Morning brief"
                        )
                    ),
                    story_cmd(
                        "doc_m2_cjk_b",
                        "src_m2_nhk",
                        "https://nhk.example/cjk",
                        "NHK",
                        "配图说明同步发布。",
                        1_770_000_060_000_i64,
                        attachment(
                            "https://cdn.example.org/m2/still.jpg",
                            "image/jpeg",
                            "image",
                            "Still frame"
                        )
                    ),
                    story_cmd(
                        "doc_m2_cjk_c",
                        "src_m2_reuters",
                        "https://reuters.example/cjk",
                        "Reuters",
                        "视频片段同步发布。",
                        1_770_000_120_000_i64,
                        attachment(
                            "https://cdn.example.org/m2/clip.mp4",
                            "video/mp4",
                            "video",
                            "Desk clip"
                        )
                    )
                ]
            }),
        )
        .await;
    expect_status("seed stories", status, StatusCode::OK, &body);
}

fn source_cmd(id: &str, title: &str, site: &str) -> Value {
    json!({
        "op": "upsert_source",
        "id": id,
        "kind": "rss",
        "title": title,
        "site_url": site,
        "feed_url": null
    })
}

fn attachment(url: &str, mime: &str, kind: &str, title: &str) -> Value {
    json!({
        "url": url,
        "mime_type": mime,
        "kind": kind,
        "title": title,
        "duration_secs": 42,
        "byte_length": 1024,
        "width": null,
        "height": null,
        "thumbnail_url": null
    })
}

fn story_cmd(
    id: &str,
    source_id: &str,
    url: &str,
    author: &str,
    sentence: &str,
    published_at: i64,
    media: Value,
) -> Value {
    let plain = format!("{CJK_TITLE}。{sentence}");
    let html = format!("<p>{plain}</p>");
    json!({
        "op": "ingest_document",
        "id": id,
        "source_id": source_id,
        "kind": "stream_item",
        "canonical_url": url,
        "title": CJK_TITLE,
        "author": author,
        "summary": sentence,
        "content_html": html,
        "plain_text": plain,
        "published_at": published_at,
        "attachments": [media]
    })
}

async fn drain_stream(api: &Api, token: &str, mode: &StreamFetch<'_>) -> PageRun {
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    let mut cursor: Option<Value> = None;
    let mut seen_cursors = HashSet::new();
    let mut total = 0u64;
    let mut pages = 0usize;
    loop {
        let (status, _, body) = match *mode {
            StreamFetch::Get(pairs) => {
                let query = query_object(pairs, cursor.as_ref());
                api.get(
                    "/api/v1/documents/stream",
                    Auth::Bearer(token),
                    Some(&query),
                )
                .await
            }
            StreamFetch::Post {
                sort,
                collapse,
                limit,
            } => {
                let payload = stream_body(limit, sort, collapse, None, cursor.as_ref());
                api.post(
                    "/api/v1/documents/stream",
                    Auth::Bearer(token),
                    None,
                    &payload,
                )
                .await
            }
        };
        expect_status("stream page", status, StatusCode::OK, &body);
        let page_total = as_u64(&body, "total_matching");
        if pages == 0 {
            total = page_total;
        } else {
            assert_eq!(
                page_total, total,
                "total_matching drifted across pages: {body}"
            );
        }
        let page_ids = item_ids(as_array(&body, "items"));
        assert!(!page_ids.is_empty(), "empty stream page {pages}: {body}");
        for id in &page_ids {
            assert!(
                seen.insert(id.clone()),
                "document {id} overlapped an earlier page"
            );
        }
        ids.extend(page_ids);
        pages += 1;
        if pages > 12 {
            panic!("stream pagination did not finish: {body}");
        }
        if cursor_absent(&body) {
            break;
        }
        let key = body["next_cursor"].to_string();
        assert!(
            seen_cursors.insert(key),
            "next_cursor did not advance: {}",
            body["next_cursor"]
        );
        cursor = Some(body["next_cursor"].clone());
    }
    PageRun { ids, total, pages }
}

fn query_object(pairs: &[(&str, &str)], cursor: Option<&Value>) -> Value {
    let mut map = serde_json::Map::new();
    for (key, value) in pairs {
        map.insert((*key).to_string(), Value::String((*value).to_string()));
    }
    if let Some(cursor) = cursor {
        if let Some(published_at) = cursor.get("published_at").and_then(Value::as_i64) {
            map.insert(
                "cursor_published_at".to_string(),
                Value::String(published_at.to_string()),
            );
        }
        if let Some(document_id) = cursor.get("document_id").and_then(Value::as_str) {
            map.insert(
                "cursor_document_id".to_string(),
                Value::String(document_id.to_string()),
            );
        }
        if let Some(offset) = cursor.get("offset").and_then(Value::as_u64) {
            map.insert(
                "cursor_offset".to_string(),
                Value::String(offset.to_string()),
            );
        }
    }
    Value::Object(map)
}

fn stream_body(
    limit: u64,
    sort: &str,
    collapse: bool,
    view_mode: Option<&str>,
    cursor: Option<&Value>,
) -> Value {
    let mut body = serde_json::Map::new();
    body.insert("limit".to_string(), json!(limit));
    body.insert("sort_mode".to_string(), json!(sort));
    body.insert("collapse_stories".to_string(), json!(collapse));
    body.insert("filter".to_string(), json!("all"));
    if let Some(mode) = view_mode {
        body.insert("view_mode".to_string(), json!(mode));
    }
    if let Some(cursor) = cursor {
        body.insert("cursor".to_string(), cursor.clone());
    }
    Value::Object(body)
}

fn item_ids(items: &[Value]) -> Vec<String> {
    items
        .iter()
        .map(|item| json_str(item, "id").to_string())
        .collect()
}

fn id_set(ids: &[String]) -> HashSet<&str> {
    ids.iter().map(String::as_str).collect()
}

async fn anti_bubble_ids(api: &Api, token: &str) -> Vec<String> {
    let (status, _, body) = api
        .post(
            "/api/v1/documents/stream",
            Auth::Bearer(token),
            None,
            &stream_body(50, "anti_bubble", false, None, None),
        )
        .await;
    expect_status("anti-bubble", status, StatusCode::OK, &body);
    let items = as_array(&body, "items");
    assert!(!items.is_empty(), "{body}");
    for item in items {
        assert!(
            item["rerank_score"].as_f64().is_some(),
            "anti-bubble item missing rerank_score: {item}"
        );
    }
    item_ids(items)
}

async fn assert_gallery_filter(api: &Api, token: &str) {
    let query = json!({
        "limit": "20",
        "view_mode": "gallery",
        "filter": "all"
    });
    let (status, _, body) = api
        .get(
            "/api/v1/documents/stream",
            Auth::Bearer(token),
            Some(&query),
        )
        .await;
    expect_status("gallery stream", status, StatusCode::OK, &body);
    let items = as_array(&body, "items");
    assert_eq!(as_u64(&body, "total_matching"), 2, "{body}");
    assert_eq!(items.len(), 2, "{body}");
    let mut titles = HashSet::new();
    for item in items {
        assert_eq!(
            item["effective_view_mode"].as_str(),
            Some("gallery"),
            "{item}"
        );
        titles.insert(json_str(item, "title").to_string());
    }
    assert!(titles.contains(ALPHA_TITLE) && titles.contains(BETA_TITLE));
}

async fn assert_story_collapse(api: &Api, token: &str) {
    let (status, _, body) = api
        .post(
            "/api/v1/documents/stream",
            Auth::Bearer(token),
            None,
            &stream_body(50, "chronological", true, None, None),
        )
        .await;
    expect_status("collapsed stream", status, StatusCode::OK, &body);
    let items = as_array(&body, "items");
    let total = as_u64(&body, "total_matching");
    let mut hidden = 0u64;
    let mut clustered = false;
    for item in items {
        let count = item["story_cluster"]["duplicate_count"]
            .as_u64()
            .unwrap_or(0);
        if count == 0 {
            continue;
        }
        hidden += count;
        if item["title"].as_str() != Some(CJK_TITLE) {
            continue;
        }
        let story_cluster_size = 1 + count;
        assert!(story_cluster_size > 1, "{item}");
        assert!(count > 1, "expected a 3-document CJK cluster: {item}");
        let duplicates = as_array(&item["story_cluster"], "duplicates");
        assert_eq!(duplicates.len() as u64, count, "{item}");
        for duplicate in duplicates {
            assert_eq!(duplicate["title"].as_str(), Some(CJK_TITLE), "{duplicate}");
        }
        clustered = true;
    }
    assert!(
        clustered,
        "collapse_stories did not cluster cross-source CJK copy: {body}"
    );
    assert_eq!(items.len() as u64 + hidden, total, "{body}");
}

async fn assert_multimodal_kinds(api: &Api, token: &str) {
    let ids = all_stream_items(api, token).await;
    let mut kinds = HashSet::new();
    for item in ids {
        let Some(attachments) = item.get("attachments").and_then(Value::as_array) else {
            continue;
        };
        for attachment in attachments {
            if let Some(kind) = attachment["kind"].as_str() {
                kinds.insert(kind.to_string());
            }
        }
    }
    for kind in ["audio", "image", "video"] {
        assert!(
            kinds.contains(kind),
            "stream missing {kind} attachment: {kinds:?}"
        );
    }
}

async fn all_stream_items(api: &Api, token: &str) -> Vec<Value> {
    let (status, _, body) = api
        .post(
            "/api/v1/documents/stream",
            Auth::Bearer(token),
            None,
            &stream_body(50, "chronological", false, None, None),
        )
        .await;
    expect_status("full stream", status, StatusCode::OK, &body);
    as_array(&body, "items").clone()
}

async fn all_stream_ids(api: &Api, token: &str) -> Vec<String> {
    item_ids(&all_stream_items(api, token).await)
}

async fn document_id_by_title(api: &Api, token: &str, title: &str) -> String {
    let items = all_stream_items(api, token).await;
    items
        .iter()
        .find(|item| item["title"].as_str() == Some(title))
        .map(|item| json_str(item, "id").to_string())
        .unwrap_or_else(|| panic!("missing document titled {title}"))
}

async fn assert_document_detail(api: &Api, token: &str, doc_id: &str) {
    let (status, _, body) = api
        .get(
            "/api/v1/documents/detail",
            Auth::Bearer(token),
            Some(&json!({ "id": doc_id })),
        )
        .await;
    expect_status("detail", status, StatusCode::OK, &body);
    let html = json_str(&body, "content_html");
    assert!(
        html.contains("Alpha body sentence one"),
        "detail HTML missing captured body: {body}"
    );
    assert!(
        html.contains("reading coordinates"),
        "detail HTML missing the second sentence: {body}"
    );
    let sentences = body["coordinates"]["sentence_offsets"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    assert!(sentences >= 2, "coordinates missing sentences: {body}");
    assert!(
        body["coordinates"]["block_offsets"]
            .as_array()
            .is_some_and(|blocks| !blocks.is_empty()),
        "coordinates missing blocks: {body}"
    );
    let attachments = as_array(&body, "attachments");
    assert!(
        attachments.iter().any(|item| {
            item["kind"].as_str() == Some("image")
                && item["url"]
                    .as_str()
                    .is_some_and(|url| url.contains("alpha.jpg"))
        }),
        "detail missing image attachment: {body}"
    );
}

async fn assert_rules_and_sync(api: &Api, token: &str) {
    let redos = filter_rule_cmd(
        "rule_redos",
        "ReDoS boundary",
        REDOS_PATTERN,
        "matches_regex",
    );
    let (status, _, body) = api
        .post(
            "/api/v1/events/commit",
            Auth::Bearer(token),
            None,
            &json!({ "commands": [redos] }),
        )
        .await;
    expect_status("redos rule", status, StatusCode::BAD_REQUEST, &body);
    assert_eq!(body["code"].as_str(), Some("validation_failed"), "{body}");

    let oversized = "a".repeat(513);
    let huge = filter_rule_cmd(
        "rule_oversized",
        "Oversized pattern",
        &oversized,
        "matches_regex",
    );
    let (status, _, body) = api
        .post(
            "/api/v1/events/commit",
            Auth::Bearer(token),
            None,
            &json!({ "commands": [huge] }),
        )
        .await;
    expect_status("oversized rule", status, StatusCode::BAD_REQUEST, &body);
    assert_eq!(body["code"].as_str(), Some("validation_failed"), "{body}");

    let listed = list_rules(api, token).await;
    assert!(
        listed.iter().all(|rule| {
            let id = rule["id"].as_str().unwrap_or("");
            id != "rule_redos" && id != "rule_oversized"
        }),
        "rejected rules were persisted: {listed:?}"
    );

    let valid = json!({
        "op": "upsert_filter_rule",
        "id": "rule_m2_auto",
        "name": "m2-auto",
        "enabled": true,
        "priority": 20,
        "scope": { "kind": "all" },
        "match_mode": "all",
        "conditions": [{
            "field": "title",
            "operator": "contains",
            "value": "央行",
            "case_sensitive": false
        }],
        "actions": { "star": true }
    });
    let (status, _, body) = api
        .post(
            "/api/v1/events/commit",
            Auth::Bearer(token),
            None,
            &json!({ "commands": [valid] }),
        )
        .await;
    expect_status("valid rule", status, StatusCode::OK, &body);

    let listed = list_rules(api, token).await;
    let rule = listed
        .iter()
        .find(|rule| rule["id"].as_str() == Some("rule_m2_auto"))
        .unwrap_or_else(|| panic!("m2-auto rule missing: {listed:?}"));
    assert_eq!(rule["name"].as_str(), Some("m2-auto"));
    assert_eq!(rule["enabled"].as_bool(), Some(true), "{rule}");
    assert_eq!(rule["validation_state"].as_str(), Some("valid"), "{rule}");
    assert_eq!(rule["actions"]["star"].as_bool(), Some(true), "{rule}");

    let (status, _, body) = api
        .post("/api/v1/rules/apply", Auth::Bearer(token), None, &json!({}))
        .await;
    expect_status("apply rules", status, StatusCode::OK, &body);
    assert!(as_u64(&body, "matched_documents") >= 3, "{body}");
    assert!(as_u64(&body, "applied_commands") >= 3, "{body}");

    let starred = starred_ids(api, token).await;
    for id in ["doc_m2_cjk_a", "doc_m2_cjk_b", "doc_m2_cjk_c"] {
        assert!(
            starred.iter().any(|found| found == id),
            "missing starred {id}: {starred:?}"
        );
    }
    assert!(
        !starred.iter().any(|id| id == "doc_welcome_m0"),
        "welcome document was starred: {starred:?}"
    );

    let (status, _, body) = api
        .post("/api/v1/rules/apply", Auth::Bearer(token), None, &json!({}))
        .await;
    expect_status("reapply rules", status, StatusCode::OK, &body);
    let applied_actions = as_u64(&body, "applied_commands");
    assert_eq!(
        applied_actions, 0,
        "second apply must be idempotent: {body}"
    );
    assert!(as_u64(&body, "matched_documents") >= 3, "{body}");

    let (status, _, detail) = api
        .get(
            "/api/v1/documents/detail",
            Auth::Bearer(token),
            Some(&json!({ "id": "doc_m2_cjk_a" })),
        )
        .await;
    expect_status("starred detail", status, StatusCode::OK, &detail);
    assert_eq!(
        detail["state"]["is_starred"].as_bool(),
        Some(true),
        "{detail}"
    );

    let (status, headers, body) = api
        .post(
            "/api/v1/sync/push",
            Auth::Bearer(token),
            None,
            &json!({ "protocol_version": 1, "events": [] }),
        )
        .await;
    expect_status(
        "old sync protocol",
        status,
        StatusCode::UPGRADE_REQUIRED,
        &body,
    );
    assert_no_referrer(&headers);
    assert_eq!(body["code"].as_str(), Some("upgrade_required"), "{body}");

    let (status, _, body) = api
        .post(
            "/api/v1/sync/push",
            Auth::Bearer(token),
            None,
            &json!({ "protocol_version": 2, "events": [] }),
        )
        .await;
    expect_status("current sync protocol", status, StatusCode::OK, &body);
    assert_eq!(body["accepted"].as_u64(), Some(0), "{body}");
}

fn filter_rule_cmd(id: &str, name: &str, pattern: &str, operator: &str) -> Value {
    json!({
        "op": "upsert_filter_rule",
        "id": id,
        "name": name,
        "enabled": true,
        "priority": 1,
        "scope": { "kind": "all" },
        "match_mode": "all",
        "conditions": [{
            "field": "title",
            "operator": operator,
            "value": pattern,
            "case_sensitive": true
        }],
        "actions": { "star": true }
    })
}

async fn list_rules(api: &Api, token: &str) -> Vec<Value> {
    let (status, _, body) = api.get("/api/v1/rules", Auth::Bearer(token), None).await;
    expect_status("list rules", status, StatusCode::OK, &body);
    root_array(&body).to_vec()
}

async fn starred_ids(api: &Api, token: &str) -> Vec<String> {
    let query = json!({ "limit": "50", "filter": "starred" });
    let (status, _, body) = api
        .get(
            "/api/v1/documents/stream",
            Auth::Bearer(token),
            Some(&query),
        )
        .await;
    expect_status("starred stream", status, StatusCode::OK, &body);
    item_ids(as_array(&body, "items"))
}

fn cursor_absent(body: &Value) -> bool {
    body.get("next_cursor").is_none_or(Value::is_null)
}
