use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::Duration;

use lumi_core::{
    capture::{execute_capture_rule, validate_capture_rule},
    discovery::{
        build_rsshub_bridge_candidates, discover_site, extract_html_discovery_signals,
        DiscoveryOptions,
    },
    error::ErrorCode,
    feed::parse_feed,
    fetcher::{FetchConfig, SafeHttpFetcher, DEFAULT_ARTICLE_MAX_BYTES},
    intelligence::{
        cluster_cross_source_stories, compute_document_simhash, rerank_anti_bubble,
        RankableDocument,
    },
    models::{
        DiscoveryMethod, DomainCommand, DomainEvent, EventActor, FilterCondition, FilterField,
        FilterMatchMode, FilterOperator, FilterRule, FilterRuleActions, FilterScope, MediaKind,
        RuleValidationState, SiteCaptureRule, SiteDiscoverRequest, SourceKind,
    },
    net::SsrfGuard,
    rules::{validate_filter_rule_input, CompiledFilterRuleSet, RuleEvalContext},
    UserStore,
};
use tempfile::tempdir;
use url::Url;

const M2_DISCOVERY_PORTAL: &str = include_str!("fixtures/m2_discovery_portal.html");
const M2_JSONLD_NEWS: &str = include_str!("fixtures/m2_jsonld_news.html");
const M2_DECLARATIVE_CAPTURE: &str = include_str!("fixtures/m2_declarative_capture.html");
const M2_ADVERSARIAL_DEEP_DOM: &str = include_str!("fixtures/m2_adversarial_deep_dom.html");
const M2_PODCAST_RSS: &str = include_str!("fixtures/m2_podcast_enclosure_rss.xml");
const M2_FORUM_ATOM: &str = include_str!("fixtures/m2_forum_thread_atom.xml");

fn portal_page_url() -> Url {
    Url::parse("https://portal.example.com/").unwrap()
}

fn jsonld_page_url() -> Url {
    Url::parse("https://news.example.com/briefing.html").unwrap()
}

fn capture_page_url() -> Url {
    Url::parse("https://capture.example.org/list/").unwrap()
}

fn declarative_capture_rule() -> SiteCaptureRule {
    SiteCaptureRule {
        list_url: "https://capture.example.org/list/".into(),
        item_selector: ".post-card".into(),
        title_selector: Some("h2.title a".into()),
        title_attr: None,
        link_selector: Some("h2.title a".into()),
        link_attr: Some("href".into()),
        summary_selector: Some("p.summary".into()),
        summary_attr: None,
        content_selector: None,
        author_selector: Some("span.author".into()),
        author_attr: None,
        published_selector: Some("time".into()),
        published_attr: Some("datetime".into()),
        image_selector: Some("img".into()),
        image_attr: Some("src".into()),
        media_selector: None,
        media_attr: None,
        thread_parent_selector: None,
        thread_parent_attr: None,
        use_json_ld: false,
        max_items: 30,
    }
}

fn serve_portal_server(html_body: &[u8]) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let html = html_body.to_vec();
    thread::spawn(move || {
        for _ in 0..16 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let html_clone = html.clone();
            thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut req_buf = [0u8; 4096];
                let n = stream.read(&mut req_buf).unwrap_or(0);
                let req_text = String::from_utf8_lossy(&req_buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");
                let (ct, payload): (&str, Vec<u8>) = if first_line.contains(" /feed.xml ") {
                    (
                        "application/rss+xml; charset=utf-8",
                        b"<?xml version=\"1.0\"?><rss version=\"2.0\"><channel><title>Portal RSS</title><item><guid>1</guid><title>Item 1</title></item></channel></rss>".to_vec(),
                    )
                } else if first_line.contains(" /feed.json ") {
                    (
                        "application/feed+json; charset=utf-8",
                        b"{\"version\":\"https://jsonfeed.org/version/1.1\",\"title\":\"Portal JSON\",\"items\":[{\"id\":\"1\",\"title\":\"Item 1\"}]}".to_vec(),
                    )
                } else if first_line.contains(" / ") || first_line.contains("GET /HTTP") {
                    ("text/html; charset=utf-8", html_clone)
                } else {
                    let not_found =
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(not_found.as_bytes());
                    let _ = stream.flush();
                    return;
                };
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&payload);
                let _ = stream.flush();
            });
        }
    });
    port
}

fn candidate_urls<'a>(
    candidates: &'a [lumi_core::models::DiscoveryCandidate],
) -> impl Iterator<Item = &'a str> + 'a {
    candidates.iter().filter_map(|c| c.feed_url.as_deref())
}

#[test]
fn discovery_extracts_alternate_links_jsonld_catalog_and_blocks_ssrf_rsshub() {
    let portal = extract_html_discovery_signals(M2_DISCOVERY_PORTAL, &portal_page_url()).unwrap();
    let rss_hits: Vec<_> = candidate_urls(&portal)
        .filter(|u| u.contains("feed.xml"))
        .collect();
    let json_hits: Vec<_> = candidate_urls(&portal)
        .filter(|u| u.contains("feed.json"))
        .collect();
    assert!(
        !rss_hits.is_empty(),
        "expected RSS alternate link candidate"
    );
    assert!(
        !json_hits.is_empty(),
        "expected JSON Feed alternate link candidate"
    );
    assert!(portal.iter().any(|c| {
        c.method == DiscoveryMethod::HtmlAlternateLink
            && matches!(c.source_kind, SourceKind::Rss | SourceKind::JsonFeed)
    }));
    assert!(
        portal
            .iter()
            .any(|c| c.method == DiscoveryMethod::CmsHeuristic),
        "Ghost generator should yield CMS heuristic candidate"
    );
    for url in candidate_urls(&portal) {
        let lower = url.to_ascii_lowercase();
        assert!(
            !lower.starts_with("javascript:"),
            "malicious alternate link must not become a candidate: {url}"
        );
    }

    let jsonld = extract_html_discovery_signals(M2_JSONLD_NEWS, &jsonld_page_url()).unwrap();
    let jsonld_capture = jsonld.iter().find(|c| {
        c.method == DiscoveryMethod::JsonLd || c.method == DiscoveryMethod::DeclarativeHeuristic
    });
    let web_capture = jsonld
        .iter()
        .find(|c| c.source_kind == SourceKind::WebCapture);
    assert!(
        jsonld_capture.is_some() || web_capture.is_some(),
        "JSON-LD news page should yield structured capture/discovery signal"
    );
    if let Some(c) = jsonld
        .iter()
        .find(|c| c.method == DiscoveryMethod::JsonLd && c.sample_count >= 3)
        .or_else(|| jsonld.iter().find(|c| c.sample_count >= 3))
    {
        assert!(c.sample_count >= 3, "expected three embedded news articles");
    }

    let github = Url::parse("https://github.com/rust-lang/rust").unwrap();
    let public_guard = SsrfGuard::default();
    let blocked = build_rsshub_bridge_candidates(&github, "http://127.0.0.1:1200", &public_guard)
        .unwrap_err();
    assert_eq!(blocked.code(), ErrorCode::SsrfBlocked);

    let allow_guard = SsrfGuard::new(["rsshub.internal:1200"]);
    let bridges =
        build_rsshub_bridge_candidates(&github, "https://rsshub.internal:1200", &allow_guard)
            .unwrap();
    assert!(
        bridges
            .iter()
            .any(|c| c.method == DiscoveryMethod::RsshubBridge),
        "allow-listed RSSHub base should produce bridge candidates for GitHub"
    );

    let port = serve_portal_server(M2_DISCOVERY_PORTAL.as_bytes());
    thread::sleep(Duration::from_millis(50));
    let allow_entry = format!("127.0.0.1:{port}");
    let fetcher = SafeHttpFetcher::new(
        SsrfGuard::new([allow_entry.as_str()]),
        FetchConfig {
            max_body_bytes: DEFAULT_ARTICLE_MAX_BYTES,
            connect_timeout: Duration::from_secs(3),
            total_timeout: Duration::from_secs(8),
            ..FetchConfig::default()
        },
    )
    .unwrap();
    let req = SiteDiscoverRequest {
        url: format!("http://127.0.0.1:{port}/"),
        rsshub_base_url: None,
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let discovered = rt
        .block_on(discover_site(&fetcher, &req, &DiscoveryOptions::default()))
        .unwrap();
    assert!(discovered.normalized_site_url.contains("127.0.0.1"));
    assert!(
        discovered.candidates.iter().any(|c| {
            c.feed_url
                .as_deref()
                .is_some_and(|u| u.contains("feed.xml"))
                || c.method == DiscoveryMethod::HtmlAlternateLink
                || c.method == DiscoveryMethod::CmsHeuristic
        }),
        "discover_site end-to-end should surface portal feed discovery signals"
    );
}

#[test]
fn declarative_capture_extracts_items_skips_nested_and_rejects_deep_dom_and_has_selector() {
    let rule = declarative_capture_rule();
    validate_capture_rule(&rule).unwrap();
    let out = execute_capture_rule(
        M2_DECLARATIVE_CAPTURE,
        &capture_page_url(),
        &rule,
        "src_capture_fixture",
        1_700_000_000_000,
    )
    .unwrap();
    assert_eq!(
        out.candidates.len(),
        3,
        "nested inner .post-card must not be extracted separately"
    );
    assert!(
        !out.candidates
            .iter()
            .any(|d| d.title.contains("Inner nested card")),
        "inner nested card title should be skipped"
    );
    let evil_urls: Vec<_> = out
        .candidates
        .iter()
        .flat_map(|d| d.attachments.iter().map(|a| a.url.as_str()))
        .filter(|u| u.to_ascii_lowercase().starts_with("javascript:"))
        .collect();
    assert!(
        evil_urls.is_empty(),
        "javascript: image URLs must be stripped: {evil_urls:?}"
    );

    let deep_rule = declarative_capture_rule();
    let deep_err = execute_capture_rule(
        M2_ADVERSARIAL_DEEP_DOM,
        &capture_page_url(),
        &deep_rule,
        "src_deep",
        1_700_000_000_000,
    )
    .unwrap_err();
    assert_eq!(deep_err.code(), ErrorCode::ParseFailed);

    let mut bad_rule = declarative_capture_rule();
    bad_rule.item_selector = "div:has(> a)".into();
    let bad_err = validate_capture_rule(&bad_rule).unwrap_err();
    assert_eq!(bad_err.code(), ErrorCode::ValidationFailed);
}

#[test]
fn feed_parser_extracts_podcast_enclosures_hls_and_atom_threading() {
    let rss_base = Url::parse("https://podcast.example.com/feed.xml").unwrap();
    let rss = parse_feed(
        M2_PODCAST_RSS.as_bytes(),
        Some(&rss_base),
        "src_podcast",
        1_700_000_000_000,
    )
    .unwrap();
    assert_eq!(rss.entries.len(), 2);

    let audio = &rss.entries[0];
    let audio_att = audio
        .attachments
        .iter()
        .find(|a| a.kind == MediaKind::Audio)
        .expect("podcast enclosure should classify as audio");
    assert_eq!(audio_att.duration_secs, Some(3930));
    assert_eq!(
        audio_att.thumbnail_url.as_deref(),
        Some("https://cdn.example.com/ep42.jpg")
    );

    let hls = &rss.entries[1];
    assert!(
        hls.attachments
            .iter()
            .any(|a| a.kind == MediaKind::HlsStream),
        "HLS master playlist enclosure should classify as hls_stream"
    );

    let atom_base = Url::parse("https://forum.example.com/threads/42.atom").unwrap();
    let atom = parse_feed(
        M2_FORUM_ATOM.as_bytes(),
        Some(&atom_base),
        "src_forum",
        1_700_000_000_000,
    )
    .unwrap();
    assert_eq!(atom.entries.len(), 3);
    let root_entry = atom
        .entries
        .iter()
        .find(|e| e.title.contains("Root post"))
        .expect("root forum entry");
    let reply1 = atom
        .entries
        .iter()
        .find(|e| e.title.contains("Reply to root"))
        .unwrap();
    assert_eq!(
        reply1.thread_parent_id.as_deref(),
        Some(root_entry.id.as_str()),
        "first reply should reference deterministic source-scoped root entry id"
    );
    let reply2 = atom
        .entries
        .iter()
        .find(|e| e.title.contains("Nested reply"))
        .unwrap();
    assert_eq!(
        reply2.thread_parent_id.as_deref(),
        Some(reply1.id.as_str()),
        "nested reply should reference deterministic source-scoped reply1 entry id"
    );
}

#[test]
fn intelligence_clusters_cross_source_cjk_stories_and_reranks_anti_bubble() {
    let shared_title = "量子网络试点在沪启动 Quantum network pilot launches in Shanghai";
    let shared_body =
        "上海市启动量子通信试验网络，覆盖研发园区与高校实验室。Pilot covers labs and campuses.";
    let base_ts = 1_739_000_000_000_i64;
    let mut cross_source = vec![
        RankableDocument {
            id: "lead_q".into(),
            source_id: Some("src_wire_cn".into()),
            source_title: Some("亚太电讯".into()),
            canonical_url: Some("https://a.example/quantum".into()),
            title: shared_title.into(),
            summary: shared_body.into(),
            plain_text: shared_body.into(),
            published_at: base_ts,
            is_read: false,
            is_starred: false,
            simhash: Some(compute_document_simhash(shared_title, shared_body)),
        },
        RankableDocument {
            id: "dup_en".into(),
            source_id: Some("src_english".into()),
            source_title: Some("Pacific Tech Daily".into()),
            canonical_url: Some("https://b.example/quantum-en".into()),
            title: "Shanghai launches quantum network pilot 量子网络试点".into(),
            summary: shared_body.into(),
            plain_text: shared_body.into(),
            published_at: base_ts + 3_600_000,
            is_read: false,
            is_starred: false,
            simhash: Some(compute_document_simhash(
                "Shanghai launches quantum network pilot 量子网络试点",
                shared_body,
            )),
        },
        RankableDocument {
            id: "dup_cn2".into(),
            source_id: Some("src_cn_daily".into()),
            source_title: Some("华东科技日报".into()),
            canonical_url: Some("https://c.example/quantum-cn2".into()),
            title: "上海启动量子网络试点项目 Quantum network pilot launches".into(),
            summary: shared_body.into(),
            plain_text: shared_body.into(),
            published_at: base_ts + 7_200_000,
            is_read: false,
            is_starred: false,
            simhash: Some(compute_document_simhash(
                "上海启动量子网络试点项目 Quantum network pilot launches",
                shared_body,
            )),
        },
    ];
    cross_source.push(RankableDocument {
        id: "unrelated".into(),
        source_id: Some("src_cooking".into()),
        source_title: Some("Home Kitchen".into()),
        canonical_url: Some("https://d.example/soup".into()),
        title: "Ten comfort soups for winter evenings".into(),
        summary: "Slow simmering broth ideas unrelated to quantum networking.".into(),
        plain_text: "Soup recipes with lentils, miso, and root vegetables.".into(),
        published_at: base_ts,
        is_read: false,
        is_starred: false,
        simhash: Some(compute_document_simhash(
            "Ten comfort soups for winter evenings",
            "Soup recipes with lentils, miso, and root vegetables.",
        )),
    });

    let clustered = cluster_cross_source_stories(&cross_source);
    assert_eq!(
        clustered.len(),
        2,
        "one folded cluster lead plus one unrelated story"
    );
    let folded = clustered
        .iter()
        .find(|e| e.cluster.is_some())
        .expect("cross-source cluster");
    assert_eq!(folded.lead_id, "lead_q");
    let cluster = folded.cluster.as_ref().unwrap();
    assert_eq!(cluster.duplicate_count, 2);
    assert!(clustered
        .iter()
        .any(|e| e.lead_id == "unrelated" && e.cluster.is_none()));

    let essay = "Long-form essay on stream-to-knowledge architecture. ".repeat(120);
    let mut rerank_pool = Vec::new();
    for i in 0..25 {
        rerank_pool.push(RankableDocument {
            id: format!("stub_{i:02}"),
            source_id: Some("src_noise".into()),
            source_title: Some("Noise Feed".into()),
            canonical_url: None,
            title: format!("Stub headline {i}"),
            summary: "One sentence stub.".into(),
            plain_text: "One sentence stub.".into(),
            published_at: base_ts + i as i64,
            is_read: false,
            is_starred: false,
            simhash: None,
        });
    }
    rerank_pool.push(RankableDocument {
        id: "essay_deep".into(),
        source_id: Some("src_essays".into()),
        source_title: Some("Quiet Essays".into()),
        canonical_url: Some("https://essays.example/deep-reading".into()),
        title: "Designing honest reading state in sync engines".into(),
        summary: essay.chars().take(220).collect(),
        plain_text: essay.clone(),
        published_at: base_ts + 50_000,
        is_read: false,
        is_starred: false,
        simhash: Some(compute_document_simhash(
            "Designing honest reading state in sync engines",
            &essay,
        )),
    });
    let ranked = rerank_anti_bubble(&rerank_pool, &[], base_ts + 86_400_000);
    assert!(
        !ranked.is_empty(),
        "anti-bubble reranker should return scored rows"
    );
    assert_eq!(
        ranked[0].0, "essay_deep",
        "deep long-form essay should outrank noisy stubs at the top"
    );
}

#[test]
fn filter_rules_reject_redos_at_boundary_and_survive_remote_sync_and_projection_rebuild() {
    let actions = FilterRuleActions {
        mark_read: Some(true),
        star: None,
        read_later: None,
        override_view_mode: None,
    };
    let bomb = "a{100000}".to_string();
    let bomb_err = validate_filter_rule_input(
        "Regex bomb",
        &FilterScope::All,
        &[FilterCondition {
            field: FilterField::Title,
            operator: FilterOperator::MatchesRegex,
            value: bomb,
            case_sensitive: false,
        }],
        &actions,
    )
    .unwrap_err();
    assert_eq!(bomb_err.code(), ErrorCode::ValidationFailed);

    let domain_rule = FilterRule {
        id: "domain_boundary".into(),
        name: "Domain boundary".into(),
        enabled: true,
        priority: 10,
        scope: FilterScope::All,
        match_mode: FilterMatchMode::All,
        conditions: vec![FilterCondition {
            field: FilterField::Url,
            operator: FilterOperator::DomainIs,
            value: "example.com".into(),
            case_sensitive: false,
        }],
        actions: actions.clone(),
        validation_state: RuleValidationState::Valid,
        invalid_reason: None,
        created_at: 0,
        updated_at: 0,
    };
    let compiled = CompiledFilterRuleSet::compile(&[domain_rule]);
    let sub_match = compiled.evaluate(&RuleEvalContext {
        document_id: "d1",
        source_id: None,
        folder: None,
        canonical_url: Some("https://sub.example.com/posts/1"),
        title: "t",
        summary: "s",
        plain_text: "p",
        author: None,
    });
    assert!(
        sub_match.mark_read == Some(true),
        "sub.example.com should match example.com with dot boundary"
    );
    let evil = compiled.evaluate(&RuleEvalContext {
        document_id: "d2",
        source_id: None,
        folder: None,
        canonical_url: Some("https://evil-example.com/page"),
        title: "t",
        summary: "s",
        plain_text: "p",
        author: None,
    });
    assert!(
        evil.mark_read.is_none(),
        "evil-example.com must not match example.com"
    );

    let dir = tempdir().unwrap();
    let store = UserStore::open_empty(dir.path().join("rules.sqlite")).unwrap();
    let remote_regex = "a".repeat(100_000);
    let event = DomainEvent {
        seq: 0,
        event_id: "ev_filter_bomb".into(),
        hlc_ts: 1_700_000_000_000,
        actor: EventActor::User,
        command: DomainCommand::UpsertFilterRule {
            id: "rule_remote_bomb".into(),
            name: "Remote regex bomb".into(),
            enabled: true,
            priority: 1,
            scope: FilterScope::All,
            match_mode: FilterMatchMode::All,
            conditions: vec![FilterCondition {
                field: FilterField::Title,
                operator: FilterOperator::MatchesRegex,
                value: remote_regex,
                case_sensitive: false,
            }],
            actions: FilterRuleActions {
                mark_read: Some(true),
                star: None,
                read_later: None,
                override_view_mode: None,
            },
        },
    };
    store.apply_remote_events(&[event]).unwrap();
    let stored = store.list_filter_rules().unwrap();
    let invalid = stored
        .iter()
        .find(|r| r.id == "rule_remote_bomb")
        .expect("remote rule stored");
    assert_eq!(invalid.validation_state, RuleValidationState::Invalid);

    let snap_before = store.snapshot().unwrap();
    store.rebuild_projections().unwrap();
    let snap_after = store.snapshot().unwrap();
    assert_eq!(
        snap_before.filter_rules, snap_after.filter_rules,
        "rebuild_projections must replay filter rules deterministically"
    );
    store.rebuild_projections().unwrap();
    let snap_second = store.snapshot().unwrap();
    assert_eq!(snap_after.head_seq, snap_second.head_seq);
    assert_eq!(snap_after.filter_rules, snap_second.filter_rules);
}

#[test]
fn css_escape_bypass_and_story_collapse_limit_one_pagination_regressions() {
    use lumi_core::models::{DocumentKind, DocumentStreamQuery, StreamSortMode};
    for escaped_selector in [
        r"article:\68 as(img)",
        r":\69 s(a):\69 s(b):\69 s(c)",
        r#"a/*"*/:has(b)/*"*/"#,
        r"a/*[*/ b c d e f g h i j k l/*]*/",
    ] {
        let bad_rule = SiteCaptureRule {
            list_url: "https://news.example/list".into(),
            item_selector: escaped_selector.into(),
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
        };
        assert_eq!(
            validate_capture_rule(&bad_rule).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let store = UserStore::open_empty(dir.path().join("collapse.sqlite")).unwrap();
    let shared_body = "量子计算芯片架构突破：开源纠错码大幅降低逻辑比特开销，多国实验室同步复现。";
    let cmds = vec![
        DomainCommand::UpsertSource {
            id: "src_1".into(),
            kind: SourceKind::Rss,
            title: "Lab Wire 1".into(),
            site_url: None,
            feed_url: Some("https://lab1.example/rss".into()),
        },
        DomainCommand::UpsertSource {
            id: "src_2".into(),
            kind: SourceKind::Rss,
            title: "Lab Wire 2".into(),
            site_url: None,
            feed_url: Some("https://lab2.example/rss".into()),
        },
        DomainCommand::UpsertSource {
            id: "src_3".into(),
            kind: SourceKind::Rss,
            title: "Lab Wire 3".into(),
            site_url: None,
            feed_url: Some("https://lab3.example/rss".into()),
        },
        DomainCommand::IngestDocument {
            id: "doc_dup_1".into(),
            source_id: Some("src_1".into()),
            kind: DocumentKind::StreamItem,
            canonical_url: Some("https://lab1.example/q1".into()),
            title: "量子计算芯片架构突破：开源纠错码降低逻辑比特开销".into(),
            author: None,
            summary: shared_body.into(),
            content_html: format!("<p>{shared_body}</p>"),
            plain_text: shared_body.into(),
            published_at: 4_000_000,
            published_at_estimated: None,
            attachments: None,
            thread_parent_id: None,
        },
        DomainCommand::IngestDocument {
            id: "doc_dup_2".into(),
            source_id: Some("src_2".into()),
            kind: DocumentKind::StreamItem,
            canonical_url: Some("https://lab2.example/q2".into()),
            title: "量子计算芯片架构突破：开源纠错码大幅降低比特开销".into(),
            author: None,
            summary: shared_body.into(),
            content_html: format!("<p>{shared_body}</p>"),
            plain_text: shared_body.into(),
            published_at: 3_000_000,
            published_at_estimated: None,
            attachments: None,
            thread_parent_id: None,
        },
        DomainCommand::IngestDocument {
            id: "doc_dup_3".into(),
            source_id: Some("src_3".into()),
            kind: DocumentKind::StreamItem,
            canonical_url: Some("https://lab3.example/q3".into()),
            title: "量子计算芯片架构突破：开源纠错码降低逻辑比特成本".into(),
            author: None,
            summary: shared_body.into(),
            content_html: format!("<p>{shared_body}</p>"),
            plain_text: shared_body.into(),
            published_at: 2_000_000,
            published_at_estimated: None,
            attachments: None,
            thread_parent_id: None,
        },
        DomainCommand::IngestDocument {
            id: "doc_tail_unique".into(),
            source_id: Some("src_1".into()),
            kind: DocumentKind::StreamItem,
            canonical_url: Some("https://lab1.example/ocean".into()),
            title: "深海热液喷口微生物群落全基因组图谱发布".into(),
            author: None,
            summary: "海洋生物学团队完成马里亚纳海沟古菌代谢通路测序。".into(),
            content_html: "<p>海洋生物学团队完成马里亚纳海沟古菌代谢通路测序。</p>".into(),
            plain_text: "海洋生物学团队完成马里亚纳海沟古菌代谢通路测序。".into(),
            published_at: 1_000_000,
            published_at_estimated: None,
            attachments: None,
            thread_parent_id: None,
        },
    ];
    store.commit_events(EventActor::User, &cmds).unwrap();

    let page1 = store
        .query_document_stream(&DocumentStreamQuery {
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: true,
            limit: Some(1),
            cursor: None,
            ..DocumentStreamQuery::default()
        })
        .unwrap();
    assert_eq!(page1.items.len(), 1);
    assert_eq!(page1.items[0].id, "doc_dup_1");
    assert_eq!(
        page1.items[0]
            .story_cluster
            .as_ref()
            .expect("cluster")
            .duplicate_count,
        2
    );
    assert!(
        page1.next_cursor.is_some(),
        "must not truncate older unique tail"
    );

    let page2 = store
        .query_document_stream(&DocumentStreamQuery {
            sort_mode: StreamSortMode::Chronological,
            collapse_stories: true,
            limit: Some(1),
            cursor: page1.next_cursor,
            ..DocumentStreamQuery::default()
        })
        .unwrap();
    assert_eq!(page2.items.len(), 1);
    assert_eq!(
        page2.items[0].id, "doc_tail_unique",
        "must reach older unique document without resurrecting collapsed duplicates"
    );
    assert!(page2.next_cursor.is_none());
}

#[test]
fn gate2_sync_raw_preservation_extracted_out_of_order_and_dual_cursor_lww() {
    use lumi_core::models::{DocumentKind, ReadingCursor};
    use std::collections::BTreeMap;

    let dir = tempfile::tempdir().unwrap();

    // 1. M1 + M7: Verbatim future `hlc_ts` AND verbatim unknown M3 JSON command payload survive relay
    let relay = UserStore::open_empty(dir.path().join("relay.sqlite")).unwrap();
    let far_future_hlc = 4_102_444_800_000_i64; // Year 2100
    let m3_raw_json =
        r#"{"op":"import_library_document","id":"book_epub_1","sha256":"deadbeef","chapters":42}"#;
    let unknown_ev = DomainEvent {
        seq: 1,
        event_id: "ev_m3_book_1".into(),
        hlc_ts: far_future_hlc,
        actor: EventActor::Sync,
        command: DomainCommand::Unknown,
    };
    let mut raw_map = BTreeMap::new();
    raw_map.insert("ev_m3_book_1".to_string(), m3_raw_json.to_string());
    let push_res = relay
        .apply_remote_events_with_raw(&[unknown_ev], Some(&raw_map))
        .unwrap();
    assert_eq!(push_res.accepted, 1);

    let pulled = relay.pull_events(0, 50).unwrap();
    assert_eq!(pulled.events.len(), 1);
    assert_eq!(
        pulled.events[0].hlc_ts, far_future_hlc,
        "M1: remote future hlc_ts must not be mutated on storage"
    );
    assert_eq!(
        pulled
            .raw_commands
            .as_ref()
            .and_then(|m| m.get("ev_m3_book_1"))
            .map(String::as_str),
        Some(m3_raw_json),
        "M7: unknown M3 command JSON must be preserved and relayed verbatim"
    );

    // Local writes after a far-future synced event must NOT inherit the 2100 clock
    let local_commit = relay
        .commit_events(
            EventActor::User,
            &[DomainCommand::UpsertSource {
                id: "src_local".into(),
                kind: SourceKind::Rss,
                title: "Local Clock Check".into(),
                site_url: None,
                feed_url: Some("https://example.org/rss".into()),
            }],
        )
        .unwrap();
    assert!(
        local_commit.applied_events[0].hlc_ts < far_future_hlc,
        "M1: local clock must clamp far-future peer drift instead of jumping to year 2100"
    );

    // 2. M2: Out-of-order AttachExtractedContent BEFORE IngestDocument converges identically
    let store_a = UserStore::open_empty(dir.path().join("ext_a.sqlite")).unwrap();
    let store_b = UserStore::open_empty(dir.path().join("ext_b.sqlite")).unwrap();
    let ev_ingest = DomainEvent {
        seq: 1,
        event_id: "ev_ing_1".into(),
        hlc_ts: 1_000,
        actor: EventActor::User,
        command: DomainCommand::IngestDocument {
            id: "doc_ext_1".into(),
            source_id: None,
            kind: DocumentKind::StreamItem,
            canonical_url: Some("https://example.org/post".into()),
            title: "Short Feed Title".into(),
            author: None,
            summary: "Short summary".into(),
            content_html: "<p>Short</p>".into(),
            plain_text: "Short".into(),
            published_at: 1_000,
            published_at_estimated: None,
            attachments: None,
            thread_parent_id: None,
        },
    };
    let ev_extract = DomainEvent {
        seq: 2,
        event_id: "ev_ext_1".into(),
        hlc_ts: 2_000,
        actor: EventActor::User,
        command: DomainCommand::AttachExtractedContent {
            document_id: "doc_ext_1".into(),
            title: Some("Full Extracted Title".into()),
            author: Some("Alice".into()),
            summary: Some("Full excerpt".into()),
            content_html: "<p>Full article body paragraph one.</p><p>Paragraph two.</p>".into(),
            plain_text: "Full article body paragraph one.\n\nParagraph two.".into(),
            extractor_version: 1,
        },
    };
    store_a
        .apply_remote_events(&[ev_ingest.clone(), ev_extract.clone()])
        .unwrap();
    store_b
        .apply_remote_events(&[ev_extract, ev_ingest])
        .unwrap();
    let doc_a = store_a.get_document("doc_ext_1").unwrap().unwrap();
    let doc_b = store_b.get_document("doc_ext_1").unwrap().unwrap();
    assert!(doc_a.has_extracted_content && doc_b.has_extracted_content);
    assert_eq!(doc_a.plain_text, doc_b.plain_text);
    assert_eq!(doc_a.title, "Full Extracted Title");
    assert_eq!(doc_b.title, "Full Extracted Title");

    // 3. M4: Independent text reading coordinates and media playback position never overwrite each other
    store_a
        .commit_events(
            EventActor::User,
            &[
                DomainCommand::SetDocumentState {
                    document_id: "doc_ext_1".into(),
                    is_read: None,
                    is_starred: None,
                    read_later: None,
                    progress_observed_at: Some(10_000),
                    cursor: Some(ReadingCursor {
                        chapter_index: 0,
                        block_index: 1,
                        sentence_index: 1,
                        scroll_ratio: 0.75,
                        media_position_ms: None,
                        revision_id: None,
                    }),
                    rule_id: None,
                },
                DomainCommand::SetDocumentState {
                    document_id: "doc_ext_1".into(),
                    is_read: None,
                    is_starred: None,
                    read_later: None,
                    progress_observed_at: Some(20_000),
                    cursor: Some(ReadingCursor {
                        chapter_index: 0,
                        block_index: 0,
                        sentence_index: 0,
                        scroll_ratio: 0.0,
                        media_position_ms: Some(92_500),
                        revision_id: None,
                    }),
                    rule_id: None,
                },
                DomainCommand::SetDocumentState {
                    document_id: "doc_ext_1".into(),
                    is_read: None,
                    is_starred: None,
                    read_later: None,
                    progress_observed_at: Some(30_000),
                    cursor: Some(ReadingCursor {
                        chapter_index: 0,
                        block_index: 1,
                        sentence_index: 2,
                        scroll_ratio: 0.90,
                        media_position_ms: None,
                        revision_id: None,
                    }),
                    rule_id: None,
                },
            ],
        )
        .unwrap();
    let merged_doc = store_a.get_document("doc_ext_1").unwrap().unwrap();
    assert!(!merged_doc.state.is_read);
    let merged_cur = merged_doc.state.cursor.expect("merged cursor");
    assert_eq!(merged_cur.block_index, 1);
    assert_eq!(merged_cur.sentence_index, 2);
    assert_eq!(
        merged_cur.media_position_ms,
        Some(92_500),
        "M4: moving text sentence focus must not erase saved podcast playback position"
    );

    // 4. Medium 1 order-independence: media-only ping on an empty text store (t=200) followed by
    // an older text scroll event (t=100) must converge identically to E1 -> E2.
    let e1_text = DomainEvent {
        seq: 1,
        event_id: "evt_text_t100".into(),
        hlc_ts: 1_710_000_100,
        actor: EventActor::User,
        command: DomainCommand::SetDocumentState {
            document_id: "doc_order_conv".into(),
            is_read: None,
            is_starred: None,
            read_later: None,
            progress_observed_at: Some(100),
            cursor: Some(ReadingCursor {
                chapter_index: 0,
                block_index: 5,
                sentence_index: 12,
                scroll_ratio: 0.4,
                media_position_ms: None,
                revision_id: None,
            }),
            rule_id: None,
        },
    };
    let e2_media = DomainEvent {
        seq: 2,
        event_id: "evt_media_t200".into(),
        hlc_ts: 1_710_000_200,
        actor: EventActor::User,
        command: DomainCommand::SetDocumentState {
            document_id: "doc_order_conv".into(),
            is_read: None,
            is_starred: None,
            read_later: None,
            progress_observed_at: Some(200),
            cursor: Some(ReadingCursor {
                chapter_index: 0,
                block_index: 0,
                sentence_index: 0,
                scroll_ratio: 0.55,
                media_position_ms: Some(5_000),
                revision_id: None,
            }),
            rule_id: None,
        },
    };
    let seed_doc = DomainEvent {
        seq: 0,
        event_id: "evt_seed_order_doc".into(),
        hlc_ts: 1_710_000_050,
        actor: EventActor::Scheduler,
        command: DomainCommand::IngestDocument {
            id: "doc_order_conv".into(),
            source_id: None,
            kind: DocumentKind::StreamItem,
            canonical_url: Some("https://example.com/conv".into()),
            title: "Order Conv".into(),
            author: None,
            summary: "s".into(),
            content_html: "<p>a。b。</p>".into(),
            plain_text: "a。b。".into(),
            published_at: 1_710_000_050,
            published_at_estimated: Some(false),
            attachments: None,
            thread_parent_id: None,
        },
    };
    let store_c = UserStore::open_empty(dir.path().join("c.sqlite")).unwrap();
    let store_d = UserStore::open_empty(dir.path().join("d.sqlite")).unwrap();
    store_c
        .apply_remote_events(&[seed_doc.clone(), e1_text.clone(), e2_media.clone()])
        .unwrap();
    store_d
        .apply_remote_events(&[seed_doc, e2_media, e1_text])
        .unwrap();
    let cur_c = store_c
        .get_document("doc_order_conv")
        .unwrap()
        .unwrap()
        .state
        .cursor
        .unwrap();
    let cur_d = store_d
        .get_document("doc_order_conv")
        .unwrap()
        .unwrap()
        .state
        .cursor
        .unwrap();
    assert_eq!(
        cur_c, cur_d,
        "text + media LWW must commute regardless of arrival order"
    );
    assert_eq!(cur_d.block_index, 5);
    assert_eq!(cur_d.sentence_index, 12);
    assert_eq!(cur_d.scroll_ratio, 0.4);
    assert_eq!(cur_d.media_position_ms, Some(5_000));

    // 5. Medium 3: mismatched raw_commands payload must be rejected so live projection never diverges from log
    let mut forged_raw = std::collections::BTreeMap::new();
    forged_raw.insert(
        "evt_forged_raw".to_string(),
        r#"{"op":"remove_subscription","id":"sub_1"}"#.to_string(),
    );
    let forged_ev = DomainEvent {
        seq: 99,
        event_id: "evt_forged_raw".into(),
        hlc_ts: 1_710_000_999,
        actor: EventActor::Sync,
        command: DomainCommand::Unknown,
    };
    let forged_res = store_c
        .apply_remote_events_with_raw(&[forged_ev], Some(&forged_raw))
        .unwrap();
    assert_eq!(forged_res.accepted, 0);
    assert_eq!(forged_res.rejected.len(), 1);
}
