//! Desktop habitat parity for the offline Tauri shell.
//!
//! The habitat test drives the same `IngestionCoordinator` + allow-listed `SsrfGuard` +
//! `UserStore::open` path `lumi_desktop_lib` uses. The sync test moves M2 domain events
//! between two empty stores with the core's byte-bounded export (`pull_local_events_for_push`)
//! and peer import (`apply_remote_events_from_peer`). `UserStore::open` stamps a welcome
//! document with a fresh event id, so the two sync peers use `open_empty`; otherwise the
//! seeded welcome rows cannot converge.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::Body,
    http::{header, HeaderMap, StatusCode},
    response::Response,
    routing::get,
    Router,
};
use lumi_core::{
    discovery::DiscoveryOptions,
    fetcher::FetchConfig,
    ingest::IngestionCoordinator,
    models::{
        ApplyFilterRulesRequest, DiscoveryMethod, DocumentKind, DocumentStreamItem,
        DocumentStreamPage, DocumentStreamQuery, DocumentView, DomainCommand, DomainEvent,
        EventActor, FilterCondition, FilterField, FilterMatchMode, FilterOperator,
        FilterRuleActions, FilterScope, MediaAttachment, MediaKind, ReadingCursor,
        RefreshOutcomeKind, RefreshSourcesRequest, SiteCaptureRule, SiteDiscoverRequest,
        SourceKind, SubscribeCaptureRequest, SubscribeSourceRequest, SyncPushResponse, ViewMode,
    },
    net::{AllowlistPolicy, SsrfGuard},
    ErrorCode, LumiResult, UserStore,
};
use lumi_desktop_lib::WORKSPACE_UPDATED_EVENT;
use tempfile::tempdir;

const DESKTOP_SCOPE: &str = "local";
const DESKTOP_PEER_ID: &str = "desktop-win";
const SERVER_PEER_ID: &str = "server-lumid";
const SITE_ETAG: &str = "\"lumi-site-v1\"";
const SYNC_BATCH_EVENT_LIMIT: usize = 1;
const SYNC_BATCH_MAX_BYTES: usize = 16 * 1024;

const SRC_GALLERY: &str = "src_desktop_gallery";
const SUB_GALLERY: &str = "sub_desktop_gallery";
const DOC_ROOT: &str = "doc_desktop_root";
const DOC_CHILD: &str = "doc_desktop_child";
const SRC_PODCAST: &str = "src_server_podcast";
const SUB_PODCAST: &str = "sub_server_podcast";
const DOC_PODCAST: &str = "doc_server_podcast";
const RULE_FIELD: &str = "rule_field_recording";
const ANN_CHILD: &str = "ann_desktop_child";
const FIELD_TAG: &str = "field-recording";
const CHILD_QUOTE: &str = "The second sentence anchors the note.";
const DESKTOP_OBSERVED_AT: i64 = 1_735_000_000_000;
const SERVER_OBSERVED_AT: i64 = 1_735_000_100_000;
const DESKTOP_MEDIA_MS: u64 = 42_500;
const SERVER_MEDIA_MS: u64 = 98_000;

const SITE_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Lumi Local Gallery</title>
  <link rel="alternate" type="application/rss+xml" title="Lumi Podcast" href="/podcast.xml">
  <link rel="alternate" type="application/atom+xml" title="Lumi Forum" href="/forum.atom">
  <script type="application/ld+json">
    {"@context":"https://schema.org","@type":"ItemList","itemListElement":[{"@type":"ListItem","position":1,"name":"Aurora plates","url":"/gallery/aurora"},{"@type":"ListItem","position":2,"name":"Harbor frames","url":"/gallery/harbor"}]}
  </script>
</head>
<body>
  <h1>Desk gallery</h1>
  <article class="gallery-card">
    <h2 class="title"><a href="/gallery/aurora">Aurora plates</a></h2>
    <time datetime="2026-03-01T12:00:00Z">March 1, 2026</time>
    <p class="summary">Two exposures of the same ridge.</p>
    <img src="https://cdn.example.com/gallery/aurora-1.jpg" alt="ridge left">
    <img src="https://cdn.example.com/gallery/aurora-2.jpg" alt="ridge right">
    <img src="javascript:evil()" alt="blocked">
  </article>
  <article class="gallery-card">
    <h2 class="title"><a href="/gallery/harbor">Harbor frames</a></h2>
    <time datetime="2026-03-02T18:00:00Z">March 2, 2026</time>
    <p class="summary">Evening frames along the pier.</p>
    <img src="https://cdn.example.com/gallery/harbor-1.jpg" alt="pier">
    <img src="https://cdn.example.com/gallery/harbor-2.png" alt="lantern">
  </article>
</body>
</html>
"#;

const PODCAST_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd">
  <channel>
    <title>Lumi Podcast Fixture</title>
    <link>https://podcast.example.com/</link>
    <description>Desktop habitat podcast enclosure fixture.</description>
    <item>
      <title>Episode 42 — Stream-to-knowledge deep dive</title>
      <link>https://podcast.example.com/episodes/42</link>
      <guid isPermaLink="true">https://podcast.example.com/episodes/42</guid>
      <pubDate>Mon, 02 Feb 2026 08:00:00 GMT</pubDate>
      <description>Long-form audio episode with iTunes metadata.</description>
      <enclosure url="https://cdn.example.com/ep42.mp3" type="audio/mpeg" length="48234496"/>
      <itunes:duration>01:05:30</itunes:duration>
      <itunes:image href="https://cdn.example.com/ep42.jpg"/>
    </item>
    <item>
      <title>Live HLS master playlist</title>
      <link>https://stream.example.com/live</link>
      <guid>tag:podcast.example.com,2026:live-hls</guid>
      <pubDate>Mon, 02 Feb 2026 09:00:00 GMT</pubDate>
      <description>Video stream via Apple HLS master playlist.</description>
      <enclosure url="https://stream.example.com/live/master.m3u8" type="application/vnd.apple.mpegurl"/>
    </item>
  </channel>
</rss>
"#;

const FORUM_ATOM: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:thr="http://purl.org/syndication/thread/1.0">
  <title>Forum Thread Fixture</title>
  <link href="https://forum.example.com/threads/42.atom" rel="self"/>
  <updated>2026-02-03T12:00:00Z</updated>
  <id>tag:forum.example,2026:thread-42</id>
  <entry>
    <title>Root post — architecture question</title>
    <link rel="alternate" href="https://forum.example.com/threads/42#post-1"/>
    <id>tag:forum.example,2026:post-1</id>
    <updated>2026-02-03T11:00:00Z</updated>
    <published>2026-02-03T11:00:00Z</published>
    <author><name>Root Author</name></author>
    <content type="html">&lt;p&gt;How should we model threaded Atom replies?&lt;/p&gt;</content>
  </entry>
  <entry>
    <title>Reply to root</title>
    <link rel="alternate" href="https://forum.example.com/threads/42#reply-1"/>
    <id>tag:forum.example,2026:reply-1</id>
    <updated>2026-02-03T11:30:00Z</updated>
    <published>2026-02-03T11:30:00Z</published>
    <author><name>First Replier</name></author>
    <thr:in-reply-to ref="tag:forum.example,2026:post-1"/>
    <content type="html">&lt;p&gt;Use thr:in-reply-to pointing at the parent entry id.&lt;/p&gt;</content>
  </entry>
  <entry>
    <title>Nested reply</title>
    <link rel="alternate" href="https://forum.example.com/threads/42#reply-2"/>
    <id>tag:forum.example,2026:reply-2</id>
    <updated>2026-02-03T12:00:00Z</updated>
    <published>2026-02-03T12:00:00Z</published>
    <author><name>Second Replier</name></author>
    <thr:in-reply-to ref="tag:forum.example,2026:reply-1"/>
    <content type="html">&lt;p&gt;Nested reply references the first reply id.&lt;/p&gt;</content>
  </entry>
</feed>
"#;

fn desktop_discovery_options() -> DiscoveryOptions {
    DiscoveryOptions {
        configured_rsshub_base_url: None,
        allow_client_rsshub_override: true,
    }
}

fn gallery_rule(list_url: &str) -> SiteCaptureRule {
    SiteCaptureRule {
        list_url: list_url.to_string(),
        item_selector: ".gallery-card".to_string(),
        title_selector: Some("h2.title a".to_string()),
        title_attr: None,
        link_selector: Some("h2.title a".to_string()),
        link_attr: Some("href".to_string()),
        summary_selector: Some("p.summary".to_string()),
        summary_attr: None,
        content_selector: None,
        author_selector: None,
        author_attr: None,
        published_selector: Some("time".to_string()),
        published_attr: Some("datetime".to_string()),
        image_selector: Some("img".to_string()),
        image_attr: Some("src".to_string()),
        media_selector: None,
        media_attr: None,
        thread_parent_selector: None,
        thread_parent_attr: None,
        use_json_ld: false,
        max_items: 30,
    }
}

fn image_attachment(url: &str, title: &str) -> MediaAttachment {
    MediaAttachment {
        url: url.to_string(),
        mime_type: Some("image/jpeg".to_string()),
        kind: MediaKind::Image,
        title: Some(title.to_string()),
        duration_secs: None,
        byte_length: Some(80_000),
        width: Some(1_200),
        height: Some(800),
        thumbnail_url: None,
    }
}

fn reading_cursor(media_position_ms: u64, scroll_ratio: f64) -> ReadingCursor {
    ReadingCursor {
        chapter_index: 0,
        block_index: 0,
        sentence_index: 0,
        scroll_ratio,
        media_position_ms: Some(media_position_ms),
        revision_id: None,
    }
}

fn query_mode(store: &UserStore, mode: ViewMode) -> DocumentStreamPage {
    store
        .query_document_stream(&DocumentStreamQuery {
            view_mode: Some(mode),
            limit: Some(50),
            ..DocumentStreamQuery::default()
        })
        .expect("query document stream")
}

fn item_with_title<'a>(page: &'a DocumentStreamPage, needle: &str) -> &'a DocumentStreamItem {
    page.items
        .iter()
        .find(|item| item.title.contains(needle))
        .unwrap_or_else(|| panic!("missing stream item {needle}"))
}

fn load_document(store: &UserStore, document_id: &str) -> DocumentView {
    store
        .get_document(document_id)
        .expect("get document")
        .unwrap_or_else(|| panic!("missing document {document_id}"))
}

fn assert_no_script_url(url: &str) {
    assert!(
        !url.to_ascii_lowercase().starts_with("javascript:"),
        "{url}"
    );
}

fn xml_response(content_type: &'static str, body: &'static str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .expect("xml response")
}

async fn handle_site(headers: HeaderMap) -> Response {
    let not_modified = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("lumi-site-v1"));
    if not_modified {
        return Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::ETAG, SITE_ETAG)
            .body(Body::empty())
            .expect("304 response");
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::ETAG, SITE_ETAG)
        .body(Body::from(SITE_HTML))
        .expect("site response")
}

async fn handle_podcast() -> Response {
    xml_response("application/rss+xml; charset=utf-8", PODCAST_XML)
}

async fn handle_forum() -> Response {
    xml_response("application/atom+xml; charset=utf-8", FORUM_ATOM)
}

async fn probe_mock_http(port: u16) -> bool {
    let request = b"GET /podcast.xml HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    let Ok(mut stream) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await else {
        return false;
    };
    if tokio::io::AsyncWriteExt::write_all(&mut stream, request)
        .await
        .is_err()
    {
        return false;
    }
    let mut buf = [0u8; 32];
    match tokio::io::AsyncReadExt::read(&mut stream, &mut buf).await {
        Ok(count) if count > 0 => std::str::from_utf8(&buf[..count])
            .unwrap_or("")
            .contains("200"),
        _ => false,
    }
}

async fn wait_for_mock_http(port: u16) {
    for _ in 0..50 {
        let ready = tokio::time::timeout(Duration::from_millis(200), probe_mock_http(port)).await;
        if ready.unwrap_or(false) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("mock origin did not serve HTTP on 127.0.0.1:{port}");
}

async fn spawn_mock_origin() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock origin");
    let port = listener.local_addr().expect("mock port").port();
    let app = Router::new()
        .route("/site", get(handle_site))
        .route("/podcast.xml", get(handle_podcast))
        .route("/forum.atom", get(handle_forum));
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("mock origin serve");
    });
    wait_for_mock_http(port).await;
    port
}

/// One event per call. `peer_id` is the origin stamped by [`import_remote_events`] and is
/// excluded so a peer does not echo events it already imported. The core also enforces a
/// 16 KiB batch floor via `max_bytes`.
fn export_sync_batch(
    store: &UserStore,
    peer_id: &str,
    after_local_seq: i64,
) -> LumiResult<(Vec<DomainEvent>, i64)> {
    store.pull_local_events_for_push(
        peer_id,
        after_local_seq,
        SYNC_BATCH_EVENT_LIMIT,
        SYNC_BATCH_MAX_BYTES,
    )
}

fn import_remote_events(
    store: &UserStore,
    peer_id: &str,
    events: &[DomainEvent],
) -> LumiResult<SyncPushResponse> {
    store.apply_remote_events_from_peer(Some(peer_id), events)
}

fn sync_peer_delta(store: &UserStore, exclude_origin_peer: &str) -> Vec<DomainEvent> {
    let mut after = 0i64;
    let mut events = Vec::new();
    for _ in 0..128 {
        let (batch, scanned) =
            export_sync_batch(store, exclude_origin_peer, after).expect("export sync batch");
        if batch.is_empty() {
            if scanned <= after {
                break;
            }
            after = scanned;
            continue;
        }
        assert_eq!(batch.len(), 1, "sync export is bounded to one event");
        let seq = batch[0].seq;
        assert!(seq > after, "sync cursor must advance");
        after = scanned.max(seq);
        events.extend(batch);
    }
    events
}

fn apply_delta(store: &UserStore, origin_peer: &str, events: &[DomainEvent]) -> usize {
    let mut accepted = 0usize;
    for event in events {
        let response = import_remote_events(store, origin_peer, std::slice::from_ref(event))
            .expect("import remote event");
        assert!(
            response.rejected.is_empty(),
            "rejected sync events: {:?}",
            response.rejected
        );
        assert!(!response.store_epoch.is_empty());
        accepted += response.accepted;
    }
    accepted
}

fn projection_json(store: &UserStore) -> serde_json::Value {
    serde_json::to_value(store.snapshot().expect("snapshot")).expect("snapshot json")
}

fn all_streams(store: &UserStore) -> serde_json::Value {
    serde_json::json!({
        "gallery": stream_body(store, ViewMode::Gallery),
        "media": stream_body(store, ViewMode::Media),
        "social": stream_body(store, ViewMode::Social),
        "article": stream_body(store, ViewMode::Article),
    })
}

fn stream_body(store: &UserStore, mode: ViewMode) -> serde_json::Value {
    let page = query_mode(store, mode);
    serde_json::json!({
        "total_matching": page.total_matching,
        "next_cursor": page.next_cursor,
        "items": page.items,
    })
}

fn desktop_m2_commands() -> Vec<DomainCommand> {
    let plain = "Harbor light stays on the west window. The second sentence anchors the note.";
    vec![
        DomainCommand::UpsertSource {
            id: SRC_GALLERY.to_string(),
            kind: SourceKind::WebCapture,
            title: "Desk gallery".to_string(),
            site_url: Some("https://gallery.example.com/desk".to_string()),
            feed_url: Some("https://gallery.example.com/desk".to_string()),
        },
        DomainCommand::UpsertSourceCaptureRule {
            source_id: SRC_GALLERY.to_string(),
            rule: gallery_rule("https://gallery.example.com/desk"),
            catalog_id: Some("local-gallery".to_string()),
        },
        DomainCommand::UpsertSubscription {
            id: SUB_GALLERY.to_string(),
            source_id: SRC_GALLERY.to_string(),
            folder: "Gallery".to_string(),
            title_override: None,
            view_mode: ViewMode::Gallery,
            is_muted: false,
            is_paused: false,
            sort_order: 1,
        },
        DomainCommand::IngestDocument {
            id: DOC_ROOT.to_string(),
            source_id: Some(SRC_GALLERY.to_string()),
            kind: DocumentKind::StreamItem,
            canonical_url: Some("https://gallery.example.com/notes/root".to_string()),
            title: "Desk thread root".to_string(),
            author: Some("Desk".to_string()),
            summary: "Root of the desktop thread.".to_string(),
            content_html: "<p>Root of the desktop thread.</p>".to_string(),
            plain_text: "Root of the desktop thread.".to_string(),
            published_at: 1_770_000_000_000,
            published_at_estimated: None,
            attachments: None,
            thread_parent_id: None,
        },
        DomainCommand::IngestDocument {
            id: DOC_CHILD.to_string(),
            source_id: Some(SRC_GALLERY.to_string()),
            kind: DocumentKind::StreamItem,
            canonical_url: Some("https://gallery.example.com/notes/west-window".to_string()),
            title: "West window note".to_string(),
            author: Some("Desk".to_string()),
            summary: plain.to_string(),
            content_html: format!("<p>{plain}</p>"),
            plain_text: plain.to_string(),
            published_at: 1_770_000_100_000,
            published_at_estimated: None,
            attachments: Some(vec![
                image_attachment("https://cdn.example.com/gallery/west-1.jpg", "west left"),
                image_attachment("https://cdn.example.com/gallery/west-2.jpg", "west right"),
            ]),
            thread_parent_id: Some(DOC_ROOT.to_string()),
        },
        DomainCommand::SetDocumentState {
            document_id: DOC_CHILD.to_string(),
            is_read: None,
            is_starred: None,
            read_later: None,
            progress_observed_at: Some(DESKTOP_OBSERVED_AT),
            cursor: Some(reading_cursor(DESKTOP_MEDIA_MS, 0.25)),
            rule_id: None,
        },
        DomainCommand::SetDocumentViewMode {
            document_id: DOC_CHILD.to_string(),
            view_mode_override: Some(ViewMode::Gallery),
            rule_id: None,
        },
        DomainCommand::UpsertFilterRule {
            id: RULE_FIELD.to_string(),
            name: "Auto-star field-recording tag".to_string(),
            enabled: true,
            priority: 20,
            scope: FilterScope::All,
            match_mode: FilterMatchMode::All,
            conditions: vec![FilterCondition {
                field: FilterField::Title,
                operator: FilterOperator::Contains,
                value: FIELD_TAG.to_string(),
                case_sensitive: false,
            }],
            actions: FilterRuleActions {
                mark_read: None,
                star: Some(true),
                read_later: None,
                override_view_mode: None,
            },
        },
    ]
}

fn server_podcast_commands() -> Vec<DomainCommand> {
    vec![
        DomainCommand::UpsertSource {
            id: SRC_PODCAST.to_string(),
            kind: SourceKind::Rss,
            title: "Night ferry show".to_string(),
            site_url: Some("https://podcast.example.com/".to_string()),
            feed_url: Some("https://podcast.example.com/feed.xml".to_string()),
        },
        DomainCommand::UpsertSubscription {
            id: SUB_PODCAST.to_string(),
            source_id: SRC_PODCAST.to_string(),
            folder: "Podcast".to_string(),
            title_override: None,
            view_mode: ViewMode::Media,
            is_muted: false,
            is_paused: false,
            sort_order: 2,
        },
        DomainCommand::IngestDocument {
            id: DOC_PODCAST.to_string(),
            source_id: Some(SRC_PODCAST.to_string()),
            kind: DocumentKind::StreamItem,
            canonical_url: Some("https://podcast.example.com/episodes/night-ferry".to_string()),
            title: "Night ferry field-recording".to_string(),
            author: Some("Ferry".to_string()),
            summary: "Tagged field recording from the night ferry.".to_string(),
            content_html: "<p>Tagged field recording from the night ferry.</p>".to_string(),
            plain_text: "Tagged field recording from the night ferry.".to_string(),
            published_at: 1_770_100_000_000,
            published_at_estimated: None,
            attachments: Some(vec![MediaAttachment {
                url: "https://cdn.example.com/night-ferry.mp3".to_string(),
                mime_type: Some("audio/mpeg".to_string()),
                kind: MediaKind::Audio,
                title: Some("Night ferry".to_string()),
                duration_secs: Some(1_800),
                byte_length: Some(4_000_000),
                width: None,
                height: None,
                thumbnail_url: None,
            }]),
            thread_parent_id: None,
        },
    ]
}

fn server_progress_and_annotation() -> Vec<DomainCommand> {
    vec![
        DomainCommand::SetDocumentState {
            document_id: DOC_CHILD.to_string(),
            is_read: None,
            is_starred: None,
            read_later: None,
            progress_observed_at: Some(SERVER_OBSERVED_AT),
            cursor: Some(reading_cursor(SERVER_MEDIA_MS, 0.5)),
            rule_id: None,
        },
        DomainCommand::SaveAnnotation {
            id: ANN_CHILD.to_string(),
            document_id: DOC_CHILD.to_string(),
            chapter_index: 0,
            start_block: 0,
            start_sentence: 0,
            end_block: 0,
            end_sentence: 0,
            quote_text: CHILD_QUOTE.to_string(),
            note_text: "Synced highlight from lumid".to_string(),
            color: "amber".to_string(),
            revision_id: None,
        },
    ]
}

fn assert_media_position(store: &UserStore, media_position_ms: u64) {
    let child = load_document(store, DOC_CHILD);
    assert!(
        !child.state.is_read,
        "reading progress must not auto-mark the document read"
    );
    let cursor = child.state.cursor.expect("reading cursor");
    assert_eq!(cursor.media_position_ms, Some(media_position_ms));
}

fn assert_converged_m2_state(store: &UserStore) {
    let snap = store.snapshot().expect("snapshot");
    assert!(snap
        .sources
        .iter()
        .any(|source| { source.id == SRC_GALLERY && source.kind == SourceKind::WebCapture }));
    assert!(snap
        .sources
        .iter()
        .any(|source| source.id == SRC_PODCAST && source.kind == SourceKind::Rss));
    assert!(snap
        .subscriptions
        .iter()
        .any(|sub| { sub.id == SUB_GALLERY && sub.view_mode == ViewMode::Gallery }));
    assert!(snap
        .subscriptions
        .iter()
        .any(|sub| sub.id == SUB_PODCAST && sub.view_mode == ViewMode::Media));

    let capture_rules = store.list_capture_rules().expect("capture rules");
    assert_eq!(capture_rules.len(), 1);
    assert_eq!(capture_rules[0].source_id, SRC_GALLERY);
    assert_eq!(capture_rules[0].rule.item_selector, ".gallery-card");
    assert_eq!(
        capture_rules[0].catalog_id.as_deref(),
        Some("local-gallery")
    );

    let filter_rules = store.list_filter_rules().expect("filter rules");
    assert_eq!(filter_rules.len(), 1);
    assert_eq!(filter_rules[0].id, RULE_FIELD);
    assert!(filter_rules[0].enabled);
    assert_eq!(filter_rules[0].actions.star, Some(true));
    assert!(filter_rules[0].actions.mark_read.is_none());
    assert!(filter_rules[0]
        .conditions
        .iter()
        .any(|cond| cond.value == FIELD_TAG));

    let child = load_document(store, DOC_CHILD);
    assert!(
        !child.state.is_read,
        "reading progress must not auto-mark the document read"
    );
    let cursor = child.state.cursor.expect("merged reading cursor");
    assert_eq!(cursor.media_position_ms, Some(SERVER_MEDIA_MS));
    assert_eq!(cursor.scroll_ratio, 0.5);
    assert_eq!(child.state.progress_observed_at, Some(SERVER_OBSERVED_AT));
    assert_eq!(child.view_mode_override, Some(ViewMode::Gallery));
    assert_eq!(child.thread_parent_id.as_deref(), Some(DOC_ROOT));
    assert_eq!(child.thread_root_id.as_deref(), Some(DOC_ROOT));
    let coordinates = child.coordinates.expect("child coordinates");
    assert_eq!(coordinates.chapter_index, 0);
    assert!(!coordinates.block_offsets.is_empty());
    assert!(coordinates.sentence_offsets.len() >= 2);
    let attachments = child.attachments.expect("child attachments");
    assert_eq!(attachments.len(), 2);
    assert!(attachments.iter().all(|item| item.kind == MediaKind::Image));

    let podcast = load_document(store, DOC_PODCAST);
    assert!(
        podcast.state.is_starred,
        "synced IF-THEN rule must auto-star"
    );
    assert!(
        !podcast.state.is_read,
        "auto-star must not mark the podcast read"
    );
    let podcast_audio = podcast.attachments.expect("podcast audio");
    assert!(podcast_audio
        .iter()
        .any(|item| item.kind == MediaKind::Audio && item.url.ends_with(".mp3")));

    assert_eq!(snap.annotations.len(), 1);
    assert_eq!(snap.annotations[0].id, ANN_CHILD);
    assert_eq!(snap.annotations[0].document_id, DOC_CHILD);
    assert_eq!(snap.annotations[0].quote_text, CHILD_QUOTE);
    assert_eq!(snap.annotations[0].start_block, 0);
    assert_eq!(snap.annotations[0].start_sentence, 1);

    let gallery = query_mode(store, ViewMode::Gallery);
    assert_eq!(gallery.total_matching, 2);
    assert!(gallery
        .items
        .iter()
        .all(|item| item.effective_view_mode == ViewMode::Gallery));
    assert!(gallery.items.iter().any(|item| item.id == DOC_CHILD));
    assert!(gallery.items.iter().all(|item| item.id != DOC_PODCAST));

    let media = query_mode(store, ViewMode::Media);
    assert_eq!(media.total_matching, 1);
    let podcast_item = media.items.first().expect("podcast stream item");
    assert_eq!(podcast_item.id, DOC_PODCAST);
    assert_eq!(podcast_item.effective_view_mode, ViewMode::Media);

    assert_eq!(query_mode(store, ViewMode::Social).total_matching, 0);
    assert_eq!(query_mode(store, ViewMode::Article).total_matching, 0);
}

#[tokio::test]
async fn desktop_offline_webcapture_discovery_preview_subscribe_and_conditional_refresh() {
    assert_eq!(WORKSPACE_UPDATED_EVENT, "lumi://workspace-updated");

    let port = spawn_mock_origin().await;
    let origin = format!("http://127.0.0.1:{port}");
    let site_url = format!("{origin}/site");
    let podcast_url = format!("{origin}/podcast.xml");
    let forum_url = format!("{origin}/forum.atom");
    let allow_entry = format!("127.0.0.1:{port}");

    let ingestor = IngestionCoordinator::new(
        SsrfGuard::new([allow_entry]),
        FetchConfig {
            connect_timeout: Duration::from_secs(3),
            chunk_read_timeout: Duration::from_secs(3),
            total_timeout: Duration::from_secs(8),
            ..FetchConfig::default()
        },
    )
    .expect("ingestion coordinator");

    for blocked_url in [
        "http://127.0.0.1:1/site",
        "http://169.254.169.254/latest/meta-data",
    ] {
        let blocked = ingestor
            .preview_capture(
                lumi_core::models::PreviewCaptureRequest {
                    rule: gallery_rule(blocked_url),
                },
                AllowlistPolicy::PermitOperatorAllowlist,
            )
            .await
            .expect_err("non-allowlisted origin must fail");
        assert_eq!(blocked.code(), ErrorCode::SsrfBlocked);
    }

    let discovered = ingestor
        .discover_site(
            SiteDiscoverRequest {
                url: site_url.clone(),
                rsshub_base_url: None,
            },
            desktop_discovery_options(),
        )
        .await
        .expect("discover site");
    assert!(discovered.normalized_site_url.contains("127.0.0.1"));
    assert!(discovered.normalized_site_url.ends_with("/site"));
    assert_eq!(discovered.page_title.as_deref(), Some("Lumi Local Gallery"));

    let podcast_candidate = discovered
        .candidates
        .iter()
        .find(|candidate| {
            candidate
                .feed_url
                .as_deref()
                .is_some_and(|url| url.contains("/podcast.xml"))
        })
        .expect("podcast alternate link");
    assert_eq!(podcast_candidate.method, DiscoveryMethod::HtmlAlternateLink);
    assert_eq!(podcast_candidate.source_kind, SourceKind::Rss);
    assert_eq!(podcast_candidate.recommended_view_mode, ViewMode::Media);
    assert_eq!(podcast_candidate.sample_count, 2);

    let forum_candidate = discovered
        .candidates
        .iter()
        .find(|candidate| {
            candidate
                .feed_url
                .as_deref()
                .is_some_and(|url| url.contains("/forum.atom"))
        })
        .expect("forum alternate link");
    assert_eq!(forum_candidate.method, DiscoveryMethod::HtmlAlternateLink);
    assert_eq!(forum_candidate.source_kind, SourceKind::Atom);
    assert_eq!(forum_candidate.recommended_view_mode, ViewMode::Social);
    assert_eq!(forum_candidate.sample_count, 3);

    let json_ld = discovered
        .candidates
        .iter()
        .find(|candidate| candidate.method == DiscoveryMethod::JsonLd)
        .expect("json-ld item list");
    assert_eq!(json_ld.source_kind, SourceKind::WebCapture);
    assert!(json_ld.sample_count >= 2);
    assert!(json_ld.capture_rule.is_some());

    let preview = ingestor
        .preview_capture(
            lumi_core::models::PreviewCaptureRequest {
                rule: gallery_rule(&site_url),
            },
            AllowlistPolicy::PermitOperatorAllowlist,
        )
        .await
        .expect("preview capture");
    assert!(preview.resolved_url.contains("/site"));
    assert_eq!(preview.items.len(), 2);
    let aurora = preview
        .items
        .iter()
        .find(|item| item.title == "Aurora plates")
        .expect("aurora preview");
    assert!(aurora
        .canonical_url
        .as_deref()
        .is_some_and(|url| url.contains("/gallery/aurora")));
    assert_eq!(
        aurora
            .attachments
            .iter()
            .filter(|item| item.kind == MediaKind::Image)
            .count(),
        2
    );
    assert!(aurora
        .attachments
        .iter()
        .any(|item| item.url.contains("aurora-1.jpg")));
    assert!(aurora
        .attachments
        .iter()
        .any(|item| item.url.contains("aurora-2.jpg")));
    for item in &preview.items {
        for attachment in &item.attachments {
            assert_no_script_url(&attachment.url);
        }
    }

    let dir = tempdir().expect("temp desktop dir");
    let store = Arc::new(
        UserStore::open(dir.path().join("lumi.sqlite")).expect("open desktop lumi.sqlite"),
    );
    let subscribed = ingestor
        .subscribe_capture(
            DESKTOP_SCOPE,
            Arc::clone(&store),
            SubscribeCaptureRequest {
                rule: gallery_rule(&site_url),
                catalog_id: None,
                title: Some("Lumi Local Gallery".to_string()),
                folder: Some("Gallery".to_string()),
                view_mode: Some(ViewMode::Gallery),
            },
            AllowlistPolicy::PermitOperatorAllowlist,
        )
        .await
        .expect("subscribe capture");
    assert_eq!(subscribed.source.kind, SourceKind::WebCapture);
    assert_eq!(subscribed.subscription.view_mode, ViewMode::Gallery);
    assert_eq!(subscribed.refresh.outcome, RefreshOutcomeKind::Updated);
    assert_eq!(subscribed.refresh.ingested_count, 2);
    assert_eq!(subscribed.source.etag.as_deref(), Some(SITE_ETAG));
    let capture_source_id = subscribed.source.id.clone();

    let podcast = ingestor
        .subscribe_and_fetch(
            DESKTOP_SCOPE,
            Arc::clone(&store),
            SubscribeSourceRequest {
                feed_url: podcast_url,
                title: Some("Lumi Podcast".to_string()),
                folder: Some("Podcast".to_string()),
                view_mode: Some(ViewMode::Media),
            },
        )
        .await
        .expect("subscribe podcast");
    assert_eq!(podcast.source.kind, SourceKind::Rss);
    assert_eq!(podcast.subscription.view_mode, ViewMode::Media);
    assert_eq!(podcast.refresh.ingested_count, 2);

    let forum = ingestor
        .subscribe_and_fetch(
            DESKTOP_SCOPE,
            Arc::clone(&store),
            SubscribeSourceRequest {
                feed_url: forum_url,
                title: Some("Lumi Forum".to_string()),
                folder: Some("Forum".to_string()),
                view_mode: Some(ViewMode::Social),
            },
        )
        .await
        .expect("subscribe forum");
    assert_eq!(forum.source.kind, SourceKind::Atom);
    assert_eq!(forum.subscription.view_mode, ViewMode::Social);
    assert_eq!(forum.refresh.ingested_count, 3);

    let gallery = query_mode(&store, ViewMode::Gallery);
    assert_eq!(gallery.total_matching, 2);
    assert!(gallery
        .items
        .iter()
        .all(|item| item.effective_view_mode == ViewMode::Gallery));
    let aurora_item = item_with_title(&gallery, "Aurora plates");
    let aurora_doc = load_document(&store, &aurora_item.id);
    let aurora_attachments = aurora_doc.attachments.expect("gallery attachments");
    assert_eq!(
        aurora_attachments
            .iter()
            .filter(|item| item.kind == MediaKind::Image)
            .count(),
        2
    );
    let aurora_coordinates = aurora_doc.coordinates.expect("gallery coordinates");
    assert!(!aurora_coordinates.block_offsets.is_empty());
    assert!(!aurora_coordinates.sentence_offsets.is_empty());
    assert!(aurora_doc.thread_parent_id.is_none());

    let media = query_mode(&store, ViewMode::Media);
    assert_eq!(media.total_matching, 2);
    assert!(media
        .items
        .iter()
        .all(|item| item.effective_view_mode == ViewMode::Media));
    let episode = item_with_title(&media, "Episode 42");
    assert!(episode.attachments.iter().any(|item| {
        item.kind == MediaKind::Audio
            && item.duration_secs == Some(3_930)
            && item.thumbnail_url.as_deref() == Some("https://cdn.example.com/ep42.jpg")
    }));
    let episode_doc = load_document(&store, &episode.id);
    assert!(episode_doc.coordinates.is_some());
    assert_eq!(episode_doc.attachments, Some(episode.attachments.clone()));

    let live = item_with_title(&media, "Live HLS");
    assert!(live
        .attachments
        .iter()
        .any(|item| { item.kind == MediaKind::HlsStream && item.url.ends_with("master.m3u8") }));
    let live_doc = load_document(&store, &live.id);
    assert!(live_doc
        .attachments
        .as_ref()
        .is_some_and(|items| items.iter().any(|item| item.kind == MediaKind::HlsStream)));

    let social = query_mode(&store, ViewMode::Social);
    assert_eq!(social.total_matching, 3);
    assert!(social
        .items
        .iter()
        .all(|item| item.effective_view_mode == ViewMode::Social));
    let root = item_with_title(&social, "Root post");
    let reply = item_with_title(&social, "Reply to root");
    let nested = item_with_title(&social, "Nested reply");
    assert!(root.thread_parent_id.is_none());
    assert_eq!(reply.thread_parent_id.as_deref(), Some(root.id.as_str()));
    assert_eq!(reply.thread_root_id.as_deref(), Some(root.id.as_str()));
    assert_eq!(nested.thread_parent_id.as_deref(), Some(reply.id.as_str()));
    assert_eq!(nested.thread_root_id.as_deref(), Some(root.id.as_str()));
    let nested_doc = load_document(&store, &nested.id);
    assert_eq!(nested_doc.thread_parent_id, nested.thread_parent_id);
    assert_eq!(nested_doc.thread_root_id, nested.thread_root_id);
    assert!(nested_doc.coordinates.is_some());

    let articles = query_mode(&store, ViewMode::Article);
    assert_eq!(articles.total_matching, 1);
    let welcome = articles.items.first().expect("seeded welcome article");
    assert_eq!(welcome.id, "doc_welcome_m0");
    assert_eq!(welcome.effective_view_mode, ViewMode::Article);
    assert!(!welcome.state.is_read);
    let welcome_doc = load_document(&store, "doc_welcome_m0");
    assert!(!welcome_doc.state.is_read);
    assert!(welcome_doc.coordinates.is_some());
    assert!(gallery.items.iter().all(|item| item.id != "doc_welcome_m0"));
    assert!(media.items.iter().all(|item| item.id != "doc_welcome_m0"));
    assert!(social.items.iter().all(|item| item.id != "doc_welcome_m0"));

    let before_seq = store.head_seq().expect("head seq");
    let before_ids: Vec<String> = store
        .snapshot()
        .expect("snapshot")
        .documents
        .iter()
        .map(|doc| doc.id.clone())
        .collect();
    for _ in 0..2 {
        let refreshed = ingestor
            .refresh_sources(
                DESKTOP_SCOPE,
                Arc::clone(&store),
                RefreshSourcesRequest {
                    source_ids: Some(vec![capture_source_id.clone()]),
                    force: false,
                },
            )
            .await
            .expect("refresh web capture");
        assert_eq!(refreshed.total_ingested, 0);
        assert_eq!(refreshed.outcomes.len(), 1);
        assert_eq!(refreshed.outcomes[0].source_id, capture_source_id);
        assert_eq!(
            refreshed.outcomes[0].outcome,
            RefreshOutcomeKind::NotModified
        );
        assert_eq!(refreshed.outcomes[0].http_status, Some(304));
        assert_eq!(refreshed.outcomes[0].ingested_count, 0);
        assert!(refreshed.outcomes[0].error.is_none());
    }
    assert_eq!(store.head_seq().expect("head seq"), before_seq);
    let after_ids: Vec<String> = store
        .snapshot()
        .expect("snapshot")
        .documents
        .iter()
        .map(|doc| doc.id.clone())
        .collect();
    assert_eq!(after_ids, before_ids);
    let capture = store
        .snapshot()
        .expect("snapshot")
        .sources
        .into_iter()
        .find(|source| source.id == capture_source_id)
        .expect("capture source");
    assert_eq!(capture.etag.as_deref(), Some(SITE_ETAG));
    assert_eq!(
        capture
            .fetch_status
            .as_ref()
            .and_then(|status| status.last_http_status),
        Some(304)
    );
    assert_eq!(query_mode(&store, ViewMode::Gallery).total_matching, 2);
}

#[test]
fn desktop_and_server_m2_delta_sync_converges_and_survives_rebuild() {
    let dir = tempdir().expect("sync lab dir");
    let desktop =
        UserStore::open_empty(dir.path().join("desktop-win.sqlite")).expect("open desktop peer");
    let server =
        UserStore::open_empty(dir.path().join("server-lumid.sqlite")).expect("open server peer");

    let committed = desktop
        .commit_events(EventActor::User, &desktop_m2_commands())
        .expect("commit desktop m2 commands");
    assert_eq!(committed.applied_events.len(), 8);
    assert_media_position(&desktop, DESKTOP_MEDIA_MS);

    // Skip events already stamped with the server peer so later rounds do not echo them.
    let pushed = sync_peer_delta(&desktop, SERVER_PEER_ID);
    assert_eq!(pushed.len(), committed.applied_events.len());
    assert!(pushed.len() > 1, "desktop delta must span multiple batches");
    let accepted = apply_delta(&server, DESKTOP_PEER_ID, &pushed);
    assert_eq!(accepted, pushed.len());
    let replay = import_remote_events(&server, DESKTOP_PEER_ID, &pushed).expect("replay import");
    assert_eq!(replay.accepted, 0);
    assert!(replay.rejected.is_empty());
    assert_media_position(&server, DESKTOP_MEDIA_MS);

    server
        .commit_events(EventActor::User, &server_podcast_commands())
        .expect("commit server podcast");
    let ruled = server
        .apply_filter_rules(&ApplyFilterRulesRequest::default())
        .expect("apply synced filter rules");
    assert_eq!(ruled.matched_documents, 1);
    assert_eq!(ruled.applied_commands, 1);
    let podcast = load_document(&server, DOC_PODCAST);
    assert!(podcast.state.is_starred);
    assert!(!podcast.state.is_read);

    server
        .commit_events(EventActor::User, &server_progress_and_annotation())
        .expect("commit server progress and annotation");
    assert_media_position(&server, SERVER_MEDIA_MS);

    // Skip events already stamped with the desktop peer.
    let returned = sync_peer_delta(&server, DESKTOP_PEER_ID);
    assert_eq!(returned.len(), 6);
    let pushed_ids: HashSet<&str> = pushed.iter().map(|event| event.event_id.as_str()).collect();
    assert!(returned
        .iter()
        .all(|event| !pushed_ids.contains(event.event_id.as_str())));
    let accepted_back = apply_delta(&desktop, SERVER_PEER_ID, &returned);
    assert_eq!(accepted_back, returned.len());
    let replay_back =
        import_remote_events(&desktop, SERVER_PEER_ID, &returned).expect("replay desktop import");
    assert_eq!(replay_back.accepted, 0);
    assert!(replay_back.rejected.is_empty());

    assert_converged_m2_state(&desktop);
    assert_converged_m2_state(&server);
    let projection = projection_json(&desktop);
    let streams = all_streams(&desktop);
    assert_eq!(projection_json(&server), projection);
    assert_eq!(all_streams(&server), streams);
    assert_eq!(
        desktop.head_seq().expect("desktop head"),
        server.head_seq().expect("server head")
    );

    let desktop_report = desktop.rebuild_projections().expect("rebuild desktop");
    let server_report = server.rebuild_projections().expect("rebuild server");
    assert_eq!(
        desktop_report.replayed_events,
        server_report.replayed_events
    );
    assert_eq!(desktop_report.documents_count, 3);
    assert_eq!(server_report.documents_count, 3);
    assert_eq!(desktop_report.annotations_count, 1);
    assert_eq!(server_report.annotations_count, 1);
    assert_eq!(
        desktop_report.replayed_events,
        desktop.head_seq().expect("desktop head")
    );
    assert_eq!(projection_json(&desktop), projection);
    assert_eq!(projection_json(&server), projection);
    assert_eq!(all_streams(&desktop), streams);
    assert_eq!(all_streams(&server), streams);
    assert_converged_m2_state(&desktop);
    assert_converged_m2_state(&server);
}
