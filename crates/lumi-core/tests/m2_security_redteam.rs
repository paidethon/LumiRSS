//! Adversarial bounds for M2 untrusted network, HTML, regex, and thread-graph inputs.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumi_core::capture::{
    execute_capture_rule, validate_capture_rule, MAX_CAPTURE_DOM_DEPTH, MAX_CAPTURE_DOM_NODES,
};
use lumi_core::db::user::CandidateFeedDocument;
use lumi_core::discovery::{build_rsshub_bridge_candidates, discover_site, DiscoveryOptions};
use lumi_core::error::ErrorCode;
use lumi_core::feed::parse_feed;
use lumi_core::fetcher::{FetchConditionalHeaders, FetchConfig, FetchOutcome};
use lumi_core::ingest::IngestionCoordinator;
use lumi_core::models::{
    DiscoveryMethod, DocumentKind, DocumentView, DomainCommand, EventActor, FilterCondition,
    FilterField, FilterOperator, FilterRuleActions, FilterScope, MediaAttachment, MediaKind,
    PreviewCaptureRequest, SiteCaptureRule, SiteDiscoverRequest, SiteDiscoverResponse, SourceKind,
    SubscribeCaptureRequest,
};
use lumi_core::net::{AllowlistPolicy, SsrfGuard};
use lumi_core::rules::{
    build_safe_regex, validate_filter_rule_input, MAX_CONDITIONS_PER_RULE, MAX_REGEX_PATTERN_BYTES,
};
use lumi_core::UserStore;
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use url::Url;

const DOM_LIMIT_SNIPPET: &str = "depth or node";
const STORY_URL: &str = "https://cdn.example.com/story";
const EPISODE_MP3: &str = "https://cdn.example.com/episode.mp3";
const LIVE_M3U8: &str = "https://cdn.example.com/live.m3u8";
const SECRET_MP3: &str = "https://user:secret@cdn.example.com/private.mp3";

struct ServedBody {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    body: String,
}

struct OriginPlan {
    routes: HashMap<String, ServedBody>,
    fallback: ServedBody,
}

struct LocalOrigin {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl Drop for LocalOrigin {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl LocalOrigin {
    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

fn served(
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    body: impl Into<String>,
) -> ServedBody {
    ServedBody {
        status,
        reason,
        content_type,
        body: body.into(),
    }
}

async fn bind_origin(routes: HashMap<String, ServedBody>, fallback: ServedBody) -> LocalOrigin {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let plan = Arc::new(OriginPlan { routes, fallback });
    let hits_task = Arc::clone(&hits);
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let plan = Arc::clone(&plan);
            let hits = Arc::clone(&hits_task);
            tokio::spawn(async move {
                handle_connection(stream, plan, hits).await;
            });
        }
    });
    LocalOrigin { addr, hits, task }
}

async fn handle_connection(mut stream: TcpStream, plan: Arc<OriginPlan>, hits: Arc<AtomicUsize>) {
    let request =
        match tokio::time::timeout(Duration::from_secs(3), read_http_request(&mut stream)).await {
            Ok(text) => text,
            Err(_) => return,
        };
    if request.is_empty() {
        return;
    }
    hits.fetch_add(1, Ordering::SeqCst);
    let path = request_path(&request);
    let body = plan.routes.get(&path).unwrap_or(&plan.fallback);
    let _ = stream.write_all(encode_response(body).as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn read_http_request(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    while let Ok(read) = stream.read(&mut tmp).await {
        if read == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..read]);
        if buf.windows(4).any(|window| window == b"\r\n\r\n") || buf.len() > 16_384 {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn request_path(request: &str) -> String {
    request
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/")
        .to_string()
}

fn encode_response(body: &ServedBody) -> String {
    format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {ct}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{payload}",
        status = body.status,
        reason = body.reason,
        ct = body.content_type,
        len = body.body.len(),
        payload = body.body,
    )
}

fn test_fetch_config() -> FetchConfig {
    FetchConfig {
        connect_timeout: Duration::from_secs(2),
        chunk_read_timeout: Duration::from_secs(2),
        total_timeout: Duration::from_secs(4),
        max_redirects: 1,
        ..FetchConfig::default()
    }
}

fn capture_rule(list_url: &str, item_selector: &str) -> SiteCaptureRule {
    SiteCaptureRule {
        list_url: list_url.to_string(),
        item_selector: item_selector.to_string(),
        title_selector: None,
        title_attr: None,
        link_selector: None,
        link_attr: None,
        summary_selector: None,
        summary_attr: None,
        content_selector: None,
        author_selector: None,
        author_attr: None,
        published_selector: None,
        published_attr: None,
        image_selector: None,
        image_attr: None,
        media_selector: None,
        media_attr: None,
        thread_parent_selector: None,
        thread_parent_attr: None,
        use_json_ld: false,
        max_items: 20,
    }
}

fn assert_validation_failed(result: Result<(), lumi_core::LumiError>) {
    assert_eq!(result.unwrap_err().code(), ErrorCode::ValidationFailed);
}

fn assert_public_http(url: &str) {
    let parsed = Url::parse(url).unwrap_or_else(|err| panic!("{url} is not a URL: {err}"));
    assert!(
        matches!(parsed.scheme(), "http" | "https"),
        "dangerous scheme survived: {url}"
    );
    assert!(
        parsed.username().is_empty() && parsed.password().is_none(),
        "credentialed URL survived: {url}"
    );
}

fn assert_entries_keep_only_safe_urls(entries: &[CandidateFeedDocument]) {
    for doc in entries {
        if let Some(url) = doc.canonical_url.as_deref() {
            assert_public_http(url);
        }
        for attachment in &doc.attachments {
            assert_public_http(&attachment.url);
            if let Some(thumb) = attachment.thumbnail_url.as_deref() {
                assert_public_http(thumb);
            }
        }
    }
}

fn assert_mp3_and_hls(attachments: &[MediaAttachment]) {
    let mp3 = attachments
        .iter()
        .find(|item| item.url == EPISODE_MP3)
        .unwrap_or_else(|| panic!("missing preserved mp3 in {attachments:?}"));
    assert_eq!(mp3.kind, MediaKind::Audio);
    let hls = attachments
        .iter()
        .find(|item| item.url == LIVE_M3U8)
        .unwrap_or_else(|| panic!("missing preserved m3u8 in {attachments:?}"));
    assert_eq!(hls.kind, MediaKind::HlsStream);
}

fn by_title<'a>(entries: &'a [CandidateFeedDocument], title: &str) -> &'a CandidateFeedDocument {
    entries
        .iter()
        .find(|doc| doc.title == title)
        .unwrap_or_else(|| panic!("missing entry {title}"))
}

fn by_view<'a>(docs: &'a [DocumentView], title: &str) -> &'a DocumentView {
    docs.iter()
        .find(|doc| doc.title == title)
        .unwrap_or_else(|| panic!("missing document {title}"))
}

fn contains_cond(value: &str) -> FilterCondition {
    FilterCondition {
        field: FilterField::Title,
        operator: FilterOperator::Contains,
        value: value.to_string(),
        case_sensitive: false,
    }
}

fn regex_cond(pattern: &str) -> FilterCondition {
    FilterCondition {
        field: FilterField::PlainText,
        operator: FilterOperator::MatchesRegex,
        value: pattern.to_string(),
        case_sensitive: true,
    }
}

fn read_action() -> FilterRuleActions {
    FilterRuleActions {
        mark_read: Some(true),
        ..FilterRuleActions::default()
    }
}

fn assert_regex_rejected(pattern: &str) {
    let started = Instant::now();
    let built = build_safe_regex(pattern, true);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "regex compile hung on {pattern}"
    );
    assert_eq!(
        built.unwrap_err().code(),
        ErrorCode::ValidationFailed,
        "{pattern}"
    );
    let started = Instant::now();
    let validated = validate_filter_rule_input(
        "bomb",
        &FilterScope::All,
        &[regex_cond(pattern)],
        &read_action(),
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "rule validation hung on {pattern}"
    );
    assert_validation_failed(validated);
}

fn deputy_html(internal_origin: &str) -> String {
    format!(
        r#"<!DOCTYPE html><html><head>
        <base href="{internal_origin}/">
        <link rel="alternate" type="application/rss+xml" title="secret" href="{internal_origin}/secret-feed.xml">
        <link rel="alternate" type="application/atom+xml" title="relative" href="secret-relative.xml">
        <title>Public sim</title>
        </head><body><p>public page</p></body></html>"#
    )
}

fn poison_feed(internal_origin: &str) -> String {
    format!(
        r#"<?xml version="1.0"?>
        <rss version="2.0"><channel><title>Poison</title>
        <item>
          <title>Secret article</title>
          <link>{internal_origin}/secret-article</link>
          <guid>secret-article</guid>
          <description>cross-origin canonical</description>
        </item>
        </channel></rss>"#
    )
}

fn assert_discovery_contained(response: &SiteDiscoverResponse, internal_origin: &str) {
    assert!(!response.normalized_site_url.contains("169.254.169.254"));
    for cand in &response.candidates {
        let list_url = cand
            .capture_rule
            .as_ref()
            .map(|rule| rule.list_url.as_str())
            .unwrap_or("");
        let blob = format!(
            "{} {} {} {} {list_url}",
            cand.title,
            cand.description,
            cand.feed_url.as_deref().unwrap_or(""),
            cand.site_url.as_deref().unwrap_or(""),
        );
        assert!(
            !blob.contains(internal_origin),
            "untrusted discovery kept an internal URL: {blob}"
        );
        assert!(!blob.contains("169.254.169.254"), "{blob}");
        assert!(!blob.to_ascii_lowercase().contains("%2e"), "{blob}");
        if cand.method == DiscoveryMethod::RsshubBridge {
            let url = cand.feed_url.as_deref().unwrap_or("");
            assert!(
                url.starts_with("https://rsshub.example/"),
                "client RSSHub base leaked into {url}"
            );
        }
    }
}

fn hostile_inline_imgs() -> &'static str {
    concat!(
        r#"<img src="javascript:alert(1)">"#,
        r#"<img src="vbscript:msgbox">"#,
        r#"<img src="data:image/svg+xml;base64,PHN2Zy8+">"#,
        r#"<img src="data:text/html,hi">"#,
        r#"<img src="file:///etc/passwd">"#,
        r#"<img src="https://user:secret@cdn.example.com/private.mp3">"#,
    )
}

fn hostile_rss() -> String {
    format!(
        r#"<?xml version="1.0"?>
        <rss version="2.0" xmlns:media="http://search.yahoo.com/mrss/" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd">
          <channel><title>Hostile RSS</title>
            <item>
              <title>Good media</title>
              <link>{story}</link>
              <guid>good-rss</guid>
              <content:encoded><![CDATA[{imgs}]]></content:encoded>
              <enclosure url="javascript:alert(1)" type="text/html"/>
              <enclosure url="vbscript:msgbox" type="application/octet-stream"/>
              <enclosure url="data:image/svg+xml;base64,PHN2Zy8+" type="image/svg+xml"/>
              <enclosure url="data:text/html,hi" type="text/html"/>
              <enclosure url="file:///etc/passwd" type="text/plain"/>
              <enclosure url="{secret}" type="audio/mpeg"/>
              <enclosure url="{mp3}" type="audio/mpeg"/>
              <media:content url="{m3u8}" type="application/vnd.apple.mpegurl"/>
              <media:content url="javascript:alert(1)" medium="video"/>
              <media:thumbnail url="{secret}"/>
              <itunes:image href="file:///etc/passwd"/>
            </item>
            <item><title>Script link</title><link>javascript:alert(1)</link><guid>script-rss</guid></item>
            <item><title>Vb link</title><link>vbscript:msgbox</link><guid>vb-rss</guid></item>
            <item><title>Data link</title><link>data:text/html,hi</link><guid>data-rss</guid></item>
            <item><title>File link</title><link>file:///etc/passwd</link><guid>file-rss</guid></item>
          </channel>
        </rss>"#,
        story = STORY_URL,
        imgs = hostile_inline_imgs(),
        secret = SECRET_MP3,
        mp3 = EPISODE_MP3,
        m3u8 = LIVE_M3U8,
    )
}

fn hostile_atom() -> String {
    format!(
        r#"<?xml version="1.0"?>
        <feed xmlns="http://www.w3.org/2005/Atom" xmlns:media="http://search.yahoo.com/mrss/" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd">
          <title>Hostile Atom</title>
          <entry>
            <id>good-atom</id>
            <title>Good media</title>
            <link rel="alternate" href="{story}"/>
            <link rel="enclosure" href="javascript:alert(1)" type="text/html"/>
            <link rel="enclosure" href="vbscript:msgbox"/>
            <link rel="enclosure" href="data:image/svg+xml;base64,PHN2Zy8+" type="image/svg+xml"/>
            <link rel="enclosure" href="data:text/html,hi" type="text/html"/>
            <link rel="enclosure" href="file:///etc/passwd"/>
            <link rel="enclosure" href="{secret}" type="audio/mpeg"/>
            <link rel="enclosure" href="{mp3}" type="audio/mpeg"/>
            <media:content url="{m3u8}" type="application/vnd.apple.mpegurl"/>
            <media:thumbnail url="file:///etc/passwd"/>
            <itunes:image href="vbscript:msgbox"/>
            <content type="html">&lt;p&gt;body&lt;/p&gt;{escaped_imgs}</content>
          </entry>
          <entry><id>script-atom</id><title>Script link</title><link href="javascript:alert(1)"/></entry>
          <entry><id>vb-atom</id><title>Vb link</title><link href="vbscript:msgbox"/></entry>
          <entry><id>data-atom</id><title>Data link</title><link href="data:text/html,hi"/></entry>
          <entry><id>file-atom</id><title>File link</title><link href="file:///etc/passwd"/></entry>
        </feed>"#,
        story = STORY_URL,
        secret = SECRET_MP3,
        mp3 = EPISODE_MP3,
        m3u8 = LIVE_M3U8,
        escaped_imgs = concat!(
            "&lt;img src=&quot;javascript:alert(1)&quot;&gt;",
            "&lt;img src=&quot;vbscript:msgbox&quot;&gt;",
            "&lt;img src=&quot;data:text/html,hi&quot;&gt;",
            "&lt;img src=&quot;file:///etc/passwd&quot;&gt;",
            "&lt;img src=&quot;https://user:secret@cdn.example.com/private.mp3&quot;&gt;",
        ),
    )
}

fn hostile_json() -> String {
    format!(
        r#"{{
          "version": "https://jsonfeed.org/version/1.1",
          "title": "Hostile JSON",
          "items": [
            {{
              "id": "good-json",
              "title": "Good media",
              "url": "{story}",
              "content_html": "<p>body</p>{imgs}",
              "attachments": [
                {{"url": "javascript:alert(1)", "mime_type": "text/html"}},
                {{"url": "vbscript:msgbox", "mime_type": "application/octet-stream"}},
                {{"url": "data:image/svg+xml;base64,PHN2Zy8+", "mime_type": "image/svg+xml"}},
                {{"url": "data:text/html,hi", "mime_type": "text/html"}},
                {{"url": "file:///etc/passwd", "mime_type": "text/plain"}},
                {{"url": "{secret}", "mime_type": "audio/mpeg"}},
                {{"url": "{mp3}", "mime_type": "audio/mpeg"}},
                {{"url": "{m3u8}", "mime_type": "application/vnd.apple.mpegurl"}}
              ]
            }},
            {{"id": "script-json", "title": "Script link", "url": "javascript:alert(1)"}},
            {{"id": "vb-json", "title": "Vb link", "url": "vbscript:msgbox"}},
            {{"id": "data-json", "title": "Data link", "url": "data:text/html,hi"}},
            {{"id": "file-json", "title": "File link", "url": "file:///etc/passwd"}}
          ]
        }}"#,
        story = STORY_URL,
        imgs = hostile_inline_imgs().replace('"', "\\\""),
        secret = SECRET_MP3,
        mp3 = EPISODE_MP3,
        m3u8 = LIVE_M3U8,
    )
}

fn hostile_capture_html() -> String {
    format!(
        r#"<html><body>
          <article class="card">
            <h2><a href="{story}">Safe story</a></h2>
            {imgs}
            <audio src="{mp3}"></audio>
            <video><source src="{m3u8}" type="application/vnd.apple.mpegurl"></source></video>
            <a href="vbscript:msgbox">bad</a>
          </article>
          <article class="card">
            <h2>Credentialed link</h2>
            <a href="{secret}">hidden</a>
          </article>
        </body></html>"#,
        story = STORY_URL,
        imgs = hostile_inline_imgs(),
        mp3 = EPISODE_MP3,
        m3u8 = LIVE_M3U8,
        secret = SECRET_MP3,
    )
}

fn assert_hostile_feed(raw: &str, label: &str) {
    let parsed = parse_feed(raw.as_bytes(), None, label, 1).unwrap_or_else(|err| {
        panic!("{label} failed to parse: {err}");
    });
    assert_entries_keep_only_safe_urls(&parsed.entries);
    let good = by_title(&parsed.entries, "Good media");
    assert_eq!(good.canonical_url.as_deref(), Some(STORY_URL));
    assert_mp3_and_hls(&good.attachments);
    for title in ["Script link", "Vb link", "Data link", "File link"] {
        let doc = by_title(&parsed.entries, title);
        assert!(
            doc.canonical_url.is_none(),
            "{label} {title} kept {:?}",
            doc.canonical_url
        );
        assert!(
            doc.attachments.is_empty(),
            "{label} {title} kept attachments"
        );
    }
}

fn assert_no_rsshub_bridge(raw: &str) {
    let Ok(page) = Url::parse(raw) else {
        return;
    };
    let candidates =
        build_rsshub_bridge_candidates(&page, "https://rsshub.example/", &SsrfGuard::default())
            .expect("public RSSHub base is syntax-valid");
    let urls: Vec<_> = candidates
        .iter()
        .filter_map(|cand| cand.feed_url.clone())
        .collect();
    assert!(urls.is_empty(), "{raw} synthesized {urls:?}");
}

fn assert_unsmuggled(url: &str) {
    let lower = url.to_ascii_lowercase();
    assert!(!lower.contains(".."), "{url}");
    assert!(!lower.contains("%2e"), "{url}");
    assert!(!lower.contains("%00"), "{url}");
    assert!(!lower.contains("169.254.169.254"), "{url}");
    assert!(!lower.contains('@'), "{url}");
    assert!(!lower.contains("settings/tokens"), "{url}");
    assert!(!url.contains('\0'), "{url}");
    assert!(!lower.contains("transform"), "{url}");
}

fn thread_entry(id: &str, parent: Option<&str>) -> String {
    let parent_xml = parent
        .map(|pref| format!(r#"<thr:in-reply-to ref="{pref}"/>"#))
        .unwrap_or_default();
    format!("<entry><id>{id}</id><title>{id}</title>{parent_xml}</entry>")
}

fn thread_feed() -> String {
    let mut xml = String::from(
        r#"<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom" xmlns:thr="http://purl.org/syndication/thread/1.0"><title>threads</title>"#,
    );
    xml.push_str(&thread_entry("self-a", Some("self-a")));
    xml.push_str(&thread_entry("mutual-a", Some("mutual-b")));
    xml.push_str(&thread_entry("mutual-b", Some("mutual-a")));
    xml.push_str(&thread_entry("cycle-a", Some("cycle-b")));
    xml.push_str(&thread_entry("cycle-b", Some("cycle-c")));
    xml.push_str(&thread_entry("cycle-c", Some("cycle-a")));
    for n in 1..=80 {
        let id = format!("n{n}");
        let parent = if n == 1 {
            None
        } else {
            Some(format!("n{}", n - 1))
        };
        xml.push_str(&thread_entry(&id, parent.as_deref()));
    }
    xml.push_str("</feed>");
    xml
}

fn deep_divs(depth: usize) -> String {
    let mut html = String::with_capacity(depth * 11 + 64);
    html.push_str("<html><body>");
    for _ in 0..depth {
        html.push_str("<div>");
    }
    html.push_str("<p>leaf</p>");
    for _ in 0..depth {
        html.push_str("</div>");
    }
    html.push_str("</body></html>");
    html
}

fn wide_spans(count: usize) -> String {
    let mut html = String::with_capacity(count * 13 + 32);
    html.push_str("<html><body>");
    for _ in 0..count {
        html.push_str("<span></span>");
    }
    html.push_str("</body></html>");
    html
}

fn assert_dom_rejected(html: &str) {
    let page = Url::parse("https://example.com/").unwrap();
    let rule = capture_rule("https://example.com/", "p");
    let started = Instant::now();
    let err = execute_capture_rule(html, &page, &rule, "src_bomb", 1).unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "DOM bomb did not finish"
    );
    assert_eq!(err.code(), ErrorCode::ParseFailed);
    assert!(err.to_string().contains(DOM_LIMIT_SNIPPET), "{err}");
}

#[tokio::test]
async fn confused_deputy_public_only_never_hits_allowlisted_internal() {
    let secret = served(200, "OK", "text/plain", "INTERNAL_SECRET");
    let missing = served(404, "Not Found", "text/plain", "missing");
    let internal = bind_origin(HashMap::new(), secret).await;
    let internal_origin = format!("http://{}", internal.addr);
    let mut public_routes = HashMap::new();
    public_routes.insert(
        "/".to_string(),
        served(
            200,
            "OK",
            "text/html; charset=utf-8",
            deputy_html(&internal_origin),
        ),
    );
    public_routes.insert(
        "/poison.xml".to_string(),
        served(
            200,
            "OK",
            "application/rss+xml; charset=utf-8",
            poison_feed(&internal_origin),
        ),
    );
    let public = bind_origin(public_routes, missing).await;
    let guard = SsrfGuard::new([
        format!("127.0.0.1:{}", public.addr.port()),
        format!("127.0.0.1:{}", internal.addr.port()),
    ]);
    let coordinator = IngestionCoordinator::new(guard, test_fetch_config()).unwrap();

    let response = discover_site(
        coordinator.fetcher(),
        &SiteDiscoverRequest {
            url: public.url("/"),
            rsshub_base_url: Some("http://169.254.169.254/rsshub".to_string()),
        },
        &DiscoveryOptions {
            configured_rsshub_base_url: Some("https://rsshub.example/".to_string()),
            allow_client_rsshub_override: false,
        },
    )
    .await
    .expect("discovery of the allow-listed public page");
    assert_discovery_contained(&response, &internal_origin);
    assert!(public.hits() >= 1, "public listener was never fetched");
    assert_eq!(
        internal.hits(),
        0,
        "discover_site probed the internal origin"
    );

    let internal_page = internal.url("/internal-page");
    let preview_err = coordinator
        .preview_capture(
            PreviewCaptureRequest {
                rule: capture_rule(&internal_page, "article"),
            },
            AllowlistPolicy::PublicOnly,
        )
        .await
        .unwrap_err();
    assert_eq!(preview_err.code(), ErrorCode::SsrfBlocked);
    assert_eq!(
        internal.hits(),
        0,
        "preview_capture probed the internal origin"
    );

    let dir = tempdir().unwrap();
    let store = Arc::new(UserStore::open_empty(dir.path().join("subscribe.sqlite")).unwrap());
    let subscribe_err = coordinator
        .subscribe_capture(
            "member",
            Arc::clone(&store),
            SubscribeCaptureRequest {
                rule: capture_rule(&internal_page, "article"),
                catalog_id: None,
                title: None,
                folder: None,
                view_mode: None,
            },
            AllowlistPolicy::PublicOnly,
        )
        .await
        .unwrap_err();
    assert_eq!(subscribe_err.code(), ErrorCode::SsrfBlocked);
    assert_eq!(
        internal.hits(),
        0,
        "subscribe_capture probed the internal origin"
    );

    let poison_url = public.url("/poison.xml");
    let fetched = coordinator
        .fetcher()
        .fetch_feed(&poison_url, &FetchConditionalHeaders::default())
        .await
        .expect("allow-listed public feed");
    let body = match fetched {
        FetchOutcome::Fetched { body, .. } => body,
        FetchOutcome::NotModified { .. } => panic!("poison feed returned 304"),
    };
    let base = Url::parse(&poison_url).unwrap();
    let parsed = parse_feed(&body, Some(&base), "src_poison", 1).unwrap();
    let secret_doc = by_title(&parsed.entries, "Secret article");
    let secret_url = internal.url("/secret-article");
    assert_eq!(
        secret_doc.canonical_url.as_deref(),
        Some(secret_url.as_str())
    );

    let extract_dir = tempdir().unwrap();
    let extract_store =
        Arc::new(UserStore::open_empty(extract_dir.path().join("extract.sqlite")).unwrap());
    extract_store
        .commit_events(
            EventActor::User,
            &[
                DomainCommand::UpsertSource {
                    id: "src_poison".to_string(),
                    kind: SourceKind::Rss,
                    title: "Poison".to_string(),
                    site_url: Some(public.url("/")),
                    feed_url: Some(poison_url),
                },
                DomainCommand::IngestDocument {
                    id: secret_doc.id.clone(),
                    source_id: Some("src_poison".to_string()),
                    kind: DocumentKind::StreamItem,
                    canonical_url: secret_doc.canonical_url.clone(),
                    title: secret_doc.title.clone(),
                    author: secret_doc.author.clone(),
                    summary: secret_doc.summary.clone(),
                    content_html: secret_doc.content_html.clone(),
                    plain_text: secret_doc.plain_text.clone(),
                    published_at: secret_doc.published_at,
                    published_at_estimated: None,
                    attachments: None,
                    thread_parent_id: None,
                },
            ],
        )
        .unwrap();
    let extract_err = coordinator
        .extract_document_full_text(extract_store, &secret_doc.id)
        .await
        .unwrap_err();
    assert_eq!(extract_err.code(), ErrorCode::SsrfBlocked);
    assert_eq!(
        internal.hits(),
        0,
        "cross-origin full-text extraction probed the internal origin"
    );

    let control = coordinator
        .fetcher()
        .fetch_html_page_with_policy(
            &secret_url,
            64 * 1024,
            AllowlistPolicy::PermitOperatorAllowlist,
        )
        .await
        .expect("operator allow-list must be able to reach the internal listener");
    assert!(matches!(control, FetchOutcome::Fetched { .. }));
    assert!(
        internal.hits() >= 1,
        "internal listener never accepted the allow-listed control fetch"
    );
}

#[test]
fn rsshub_synthesis_rejects_traversal_smuggling_and_metadata_bases() {
    let adversarial = [
        "https://github.com/../../admin",
        "https://github.com/%2e%2e/secret",
        "https://github.com/%2e%2e/%2e%2e/secret",
        "https://github.com/legit/../../settings/tokens",
        "https://github.com/settings/tokens",
        "https://x.com/@evil/../../internal",
        "https://x.com/explore",
        "https://t.me/s/bad%00slug",
        "https://t.me/joinchat/AAAA",
    ];
    for raw in adversarial {
        assert_no_rsshub_bridge(raw);
    }
    let slug = "a".repeat(200);
    assert_eq!(slug.len(), 200);
    for raw in [
        format!("https://github.com/{slug}/{slug}"),
        format!("https://github.com/{slug}"),
        format!("https://t.me/s/{slug}"),
        format!("https://www.reddit.com/r/{slug}"),
        format!("https://x.com/{slug}"),
    ] {
        assert_no_rsshub_bridge(&raw);
    }

    let repo = Url::parse("https://github.com/tokio-rs/tokio").unwrap();
    let guard = SsrfGuard::default();
    let blocked =
        build_rsshub_bridge_candidates(&repo, "http://169.254.169.254/rsshub", &guard).unwrap_err();
    assert_eq!(blocked.code(), ErrorCode::SsrfBlocked);

    let bridges = build_rsshub_bridge_candidates(&repo, "https://rsshub.example/", &guard).unwrap();
    let urls: Vec<_> = bridges
        .iter()
        .filter_map(|cand| cand.feed_url.clone())
        .collect();
    assert!(urls
        .iter()
        .any(|url| url.ends_with("/github/issue/tokio-rs/tokio")));
    assert!(urls
        .iter()
        .any(|url| url.ends_with("/github/pull/tokio-rs/tokio")));
    assert_eq!(urls.len(), 2);
    for url in &urls {
        assert_unsmuggled(url);
        assert!(url.starts_with("https://rsshub.example/github/"), "{url}");
        assert!(!url.contains("github.com"), "{url}");
        assert!(!url.contains('?') && !url.contains('#'), "{url}");
    }
}

#[test]
fn capture_rejects_dom_bombs_and_oversized_selectors() {
    let page = Url::parse("https://example.com/").unwrap();
    let rule = capture_rule("https://example.com/", "p");
    let shallow = execute_capture_rule(
        "<html><body><p>leaf</p></body></html>",
        &page,
        &rule,
        "src_ok",
        1,
    )
    .unwrap();
    assert_eq!(shallow.candidates.len(), 1);
    assert!(shallow.candidates[0].plain_text.contains("leaf"));

    let depth = 220.max(MAX_CAPTURE_DOM_DEPTH.saturating_add(1));
    assert!(depth > MAX_CAPTURE_DOM_DEPTH);
    assert_dom_rejected(&deep_divs(depth));

    let nodes = 26_000.max(MAX_CAPTURE_DOM_NODES.saturating_add(1));
    assert!(nodes > MAX_CAPTURE_DOM_NODES);
    assert_dom_rejected(&wide_spans(nodes));

    let mut rule = capture_rule("https://example.com/list", "article");
    for selector in [
        ":has(img)",
        "section:has( img )",
        ":nth-child(2n+1 of .post)",
        "a > b > c > d > e > f > g > h > i > j",
        "a, b, c, d, e, f, g, h, i",
        "",
    ] {
        rule.item_selector = selector.to_string();
        rule.use_json_ld = false;
        assert_validation_failed(validate_capture_rule(&rule));
    }

    rule.item_selector = "b".repeat(257);
    assert!(rule.item_selector.len() > 256);
    assert_validation_failed(validate_capture_rule(&rule));

    rule.item_selector = "article".to_string();
    rule.title_selector = Some(":has(img)".to_string());
    assert_validation_failed(validate_capture_rule(&rule));
    rule.title_selector = None;

    for list_url in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "https://user:secret@example.com/list",
    ] {
        rule.list_url = list_url.to_string();
        assert_validation_failed(validate_capture_rule(&rule));
    }
}

#[test]
fn filter_rules_reject_redos_bombs_empty_patterns_and_noop_actions() {
    assert!(validate_filter_rule_input(
        "ok",
        &FilterScope::All,
        &[contains_cond("news")],
        &read_action(),
    )
    .is_ok());

    assert_regex_rejected("(a{100}){100}");
    assert_regex_rejected("a{100000}");

    let oversized = "a".repeat(MAX_REGEX_PATTERN_BYTES + 1);
    assert_eq!(oversized.len(), 513);
    assert_regex_rejected(&oversized);

    assert_validation_failed(validate_filter_rule_input(
        "empty",
        &FilterScope::All,
        &[regex_cond("")],
        &read_action(),
    ));
    assert_validation_failed(validate_filter_rule_input(
        "blank",
        &FilterScope::All,
        &[regex_cond("   ")],
        &read_action(),
    ));

    let too_many = (0..=MAX_CONDITIONS_PER_RULE)
        .map(|idx| contains_cond(&format!("v{idx}")))
        .collect::<Vec<_>>();
    assert_eq!(too_many.len(), MAX_CONDITIONS_PER_RULE + 1);
    assert_validation_failed(validate_filter_rule_input(
        "too-many",
        &FilterScope::All,
        &too_many,
        &read_action(),
    ));

    let noop = FilterRuleActions::default();
    assert!(!noop.has_any_action());
    assert_validation_failed(validate_filter_rule_input(
        "noop",
        &FilterScope::All,
        &[contains_cond("news")],
        &noop,
    ));
}

#[test]
fn parsers_drop_dangerous_and_credentialed_media_urls() {
    assert_hostile_feed(&hostile_rss(), "rss");
    assert_hostile_feed(&hostile_atom(), "atom");
    assert_hostile_feed(&hostile_json(), "json");

    let page = Url::parse("https://capture.example/list").unwrap();
    let mut rule = capture_rule("https://capture.example/list", "article.card");
    rule.title_selector = Some("h2".to_string());
    rule.link_selector = Some("a".to_string());
    rule.link_attr = Some("href".to_string());
    rule.image_selector = Some("img".to_string());
    rule.media_selector = Some("audio, video, source".to_string());
    let output = execute_capture_rule(&hostile_capture_html(), &page, &rule, "src_capture", 1)
        .expect("capture of a normal document");
    assert_entries_keep_only_safe_urls(&output.candidates);
    let safe = by_title(&output.candidates, "Safe story");
    assert_eq!(safe.canonical_url.as_deref(), Some(STORY_URL));
    assert_mp3_and_hls(&safe.attachments);
    let hidden = by_title(&output.candidates, "Credentialed link");
    assert!(
        hidden.canonical_url.is_none(),
        "credentialed capture link survived as {:?}",
        hidden.canonical_url
    );
    assert!(hidden.attachments.is_empty());
}

#[test]
fn cyclic_and_deep_thread_graphs_terminate() {
    let started = Instant::now();
    let parsed = parse_feed(thread_feed().as_bytes(), None, "src_thread", 1).unwrap();
    assert_eq!(parsed.entries.len(), 86);

    let self_doc = by_title(&parsed.entries, "self-a");
    assert_eq!(
        self_doc.thread_parent_id.as_deref(),
        Some(self_doc.id.as_str())
    );
    let mutual_a = by_title(&parsed.entries, "mutual-a");
    let mutual_b = by_title(&parsed.entries, "mutual-b");
    assert_eq!(
        mutual_a.thread_parent_id.as_deref(),
        Some(mutual_b.id.as_str())
    );
    assert_eq!(
        mutual_b.thread_parent_id.as_deref(),
        Some(mutual_a.id.as_str())
    );
    let cycle_a = by_title(&parsed.entries, "cycle-a");
    let cycle_b = by_title(&parsed.entries, "cycle-b");
    let cycle_c = by_title(&parsed.entries, "cycle-c");
    assert_eq!(
        cycle_a.thread_parent_id.as_deref(),
        Some(cycle_b.id.as_str())
    );
    assert_eq!(
        cycle_b.thread_parent_id.as_deref(),
        Some(cycle_c.id.as_str())
    );
    assert_eq!(
        cycle_c.thread_parent_id.as_deref(),
        Some(cycle_a.id.as_str())
    );
    let n80 = by_title(&parsed.entries, "n80");
    let n79 = by_title(&parsed.entries, "n79");
    let n2 = by_title(&parsed.entries, "n2");
    let n1 = by_title(&parsed.entries, "n1");
    assert_eq!(n80.thread_parent_id.as_deref(), Some(n79.id.as_str()));
    assert_eq!(n2.thread_parent_id.as_deref(), Some(n1.id.as_str()));
    assert!(n1.thread_parent_id.is_none());

    let dir = tempdir().unwrap();
    let store = UserStore::open_empty(dir.path().join("threads.sqlite")).unwrap();
    let commands: Vec<DomainCommand> = parsed
        .entries
        .iter()
        .map(|doc| DomainCommand::IngestDocument {
            id: doc.id.clone(),
            source_id: None,
            kind: DocumentKind::StreamItem,
            canonical_url: doc.canonical_url.clone(),
            title: doc.title.clone(),
            author: doc.author.clone(),
            summary: doc.summary.clone(),
            content_html: doc.content_html.clone(),
            plain_text: doc.plain_text.clone(),
            published_at: doc.published_at,
            published_at_estimated: None,
            attachments: None,
            thread_parent_id: doc.thread_parent_id.clone(),
        })
        .collect();
    store.commit_events(EventActor::User, &commands).unwrap();
    let report = store.rebuild_projections().unwrap();
    assert_eq!(report.documents_count, 86);
    let snap = store.snapshot().unwrap();
    assert_eq!(snap.documents.len(), 86);

    for title in [
        "self-a", "mutual-a", "mutual-b", "cycle-a", "cycle-b", "cycle-c", "n80",
    ] {
        let view = by_view(&snap.documents, title);
        assert!(view.thread_parent_id.is_some(), "{title}");
        assert!(view.thread_root_id.is_some(), "{title}");
    }
    let self_view = by_view(&snap.documents, "self-a");
    assert_eq!(
        self_view.thread_root_id.as_deref(),
        Some(self_view.id.as_str())
    );
    let deep = by_view(&snap.documents, "n80");
    let tip = by_view(&snap.documents, "n1");
    assert_ne!(deep.thread_root_id.as_deref(), Some(deep.id.as_str()));
    assert_ne!(
        deep.thread_root_id.as_deref(),
        Some(tip.id.as_str()),
        "an 80-node chain must stop at the thread depth cap"
    );
    for doc in &snap.documents {
        let loaded = store.get_document(&doc.id).unwrap().expect("document");
        assert_eq!(loaded.thread_root_id, doc.thread_root_id);
    }
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "thread graph walk took {:?}",
        started.elapsed()
    );
}
