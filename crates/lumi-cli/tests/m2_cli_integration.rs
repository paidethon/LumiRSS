//! Subprocess tests for the `lumi` binary.
//!
//! Reading databases are seeded through `lumi_core`, then the store is dropped
//! before the binary opens the same SQLite file.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

macro_rules! parse_json {
    ($stdout:expr, $ty:ty) => {{
        let raw: &str = $stdout;
        serde_json::from_str::<$ty>(raw.trim()).unwrap_or_else(|err| {
            panic!("invalid {} JSON: {err}\n{raw}", stringify!($ty));
        })
    }};
}

use lumi_core::db::now_ms;
use lumi_core::models::{
    ApplyFilterRulesResponse, DocumentKind, DocumentView, DomainCommand, DomainEvent, EventActor,
    FilterCondition, FilterField, FilterMatchMode, FilterOperator, FilterRule, FilterRuleActions,
    FilterScope, InviteCreatedResponse, MediaAttachment, MediaKind, OpmlImportResponse,
    RebuildReport, RuleValidationState, SearchHit, SetupRequest, SiteCaptureRule, SiteCatalogEntry,
    SourceKind, ViewMode,
};
use lumi_core::{ControlStore, UserStore};

/// `UserStore::open` inserts the onboarding source, subscription, and document.
/// Counts below include that seed plus the M2 rows this file commits.
const SEEDED_SOURCES: usize = 3;
const SEEDED_SUBSCRIPTIONS: usize = 3;
const SEEDED_DOCUMENTS: usize = 5;
const SEEDED_CAPTURE_RULES: usize = 1;
const SEEDED_FILTER_RULES: usize = 2;

const WEB_SOURCE: &str = "src_m2_web";
const RSS_SOURCE: &str = "src_m2_rss";
const GALLERY_DOC: &str = "doc_m2_gallery";
const PODCAST_DOC: &str = "doc_m2_podcast";
const FORUM_ROOT: &str = "doc_m2_forum_root";
const FORUM_REPLY: &str = "doc_m2_forum_reply";
const ACTIVE_RULE: &str = "rule_m2_star_cjk";
const INVALID_RULE: &str = "rule_m2_remote_invalid";
const CJK_QUERY: &str = "深度学习";
const WEB_FEED: &str = "https://gallery.example.com/capture.xml";
const RSS_FEED: &str = "https://podcast.example.com/episodes.xml";

const CATALOG_IDS: [&str; 6] = [
    "hackernews",
    "lobsters",
    "github-trending",
    "arxiv-recent",
    "generic-photo-gallery",
    "generic-forum-thread",
];

#[test]
fn catalog_lists_builtin_capture_templates() {
    let stdout = run_ok(&["catalog"]);
    let entries = parse_json!(&stdout, Vec<SiteCatalogEntry>);
    assert!(
        entries.len() >= CATALOG_IDS.len(),
        "expected at least {} catalog templates, got {}",
        CATALOG_IDS.len(),
        entries.len()
    );

    let mut ids = BTreeSet::new();
    for entry in &entries {
        assert!(!entry.id.trim().is_empty(), "catalog id must be non-empty");
        assert!(
            !entry.domain_pattern.trim().is_empty(),
            "{} domain_pattern must be non-empty",
            entry.id
        );
        let capture_rule = &entry.default_rule;
        assert!(
            capture_rule.list_url.starts_with("http://")
                || capture_rule.list_url.starts_with("https://"),
            "{} capture rule list_url must be http(s), got {}",
            entry.id,
            capture_rule.list_url
        );
        assert!(
            !capture_rule.item_selector.trim().is_empty() || capture_rule.use_json_ld,
            "{} capture rule needs an item selector or JSON-LD",
            entry.id
        );
        assert!(
            (1..=100).contains(&capture_rule.max_items),
            "{} capture rule max_items must be 1..=100",
            entry.id
        );
        assert!(
            ids.insert(entry.id.as_str()),
            "duplicate catalog id {}",
            entry.id
        );
    }
    for required in CATALOG_IDS {
        assert!(
            ids.contains(required),
            "missing catalog template {required}"
        );
    }
}

#[test]
fn offline_sqlite_workflow_rules_search_rebuild_and_opml() {
    let dir = tempfile::tempdir().unwrap_or_else(|err| panic!("tempdir: {err}"));
    let db_path = dir.path().join("lumi.sqlite");
    let seeded_head = seed_reading_db(&db_path);
    assert_stats(&db_path, seeded_head);
    assert_rules_listed(&db_path);
    let applied_head = assert_rules_apply_idempotent(&db_path);
    assert!(
        applied_head > seeded_head,
        "rules apply should commit a diff, head {seeded_head} -> {applied_head}"
    );
    assert_cjk_search(&db_path);
    assert_rebuild(&db_path, applied_head);
    assert_projections_survived_rebuild(&db_path);
    assert_opml_round_trip(dir.path(), &db_path);
}

#[test]
fn discover_and_preview_capture_fail_closed_on_ssrf() {
    let discover = run_lumi(&["discover", "http://127.0.0.1:9/internal"]);
    assert_ssrf_blocked(&discover, "127.0.0.1");

    let preview = run_lumi(&[
        "preview-capture",
        "--url",
        "http://169.254.169.254/latest/meta-data",
        "--item-selector",
        "article",
    ]);
    assert_ssrf_blocked(&preview, "169.254.169.254");
}

#[test]
fn create_invite_prints_one_time_code() {
    let dir = tempfile::tempdir().unwrap_or_else(|err| panic!("tempdir: {err}"));
    let data_dir = dir.path().join("data");
    let control = ControlStore::open(data_dir.join("control.sqlite"))
        .unwrap_or_else(|err| panic!("open control db: {err}"));
    control
        .setup_initial_admin(&SetupRequest {
            username: "m2admin".to_string(),
            password: "m2-cli-pass".to_string(),
        })
        .unwrap_or_else(|err| panic!("setup admin: {err}"));
    drop(control);

    let stdout = run_ok(&[
        OsStr::new("create-invite"),
        OsStr::new("--data-dir"),
        data_dir.as_os_str(),
        OsStr::new("--note"),
        OsStr::new("M2 CLI test"),
        OsStr::new("--hours"),
        OsStr::new("24"),
    ]);
    let created = parse_json!(&stdout, InviteCreatedResponse);
    assert!(
        !created.invite_code.is_empty(),
        "invite code must be non-empty"
    );
    assert!(
        created.invite_code.starts_with("lumi_inv_"),
        "unexpected invite code {}",
        created.invite_code
    );
    assert_eq!(created.invite.note.as_deref(), Some("M2 CLI test"));
    assert!(created.invite.used_by.is_none());
    assert!(created.invite.used_at.is_none());
    assert_eq!(
        created.invite.expires_at - created.invite.created_at,
        24 * 3_600 * 1_000
    );
}

fn seed_reading_db(db_path: &Path) -> i64 {
    let store = UserStore::open(db_path).unwrap_or_else(|err| panic!("open reading db: {err}"));
    store
        .commit_events(EventActor::User, &seed_commands())
        .unwrap_or_else(|err| panic!("seed commit failed: {err}"));

    let remote = DomainEvent {
        seq: 0,
        event_id: "m2cli_remote_invalid_rule".to_string(),
        hlc_ts: now_ms(),
        actor: EventActor::Sync,
        command: invalid_remote_rule(),
    };
    let synced = store
        .apply_remote_events(std::slice::from_ref(&remote))
        .unwrap_or_else(|err| panic!("remote rule import failed: {err}"));
    assert!(
        synced.rejected.is_empty(),
        "invalid remote rule should be quarantined, not rejected: {:?}",
        synced.rejected
    );
    assert_eq!(synced.accepted, 1);

    let snap = store
        .snapshot()
        .unwrap_or_else(|err| panic!("seed snapshot: {err}"));
    assert_eq!(snap.sources.len(), SEEDED_SOURCES);
    assert_eq!(snap.subscriptions.len(), SEEDED_SUBSCRIPTIONS);
    assert_eq!(snap.documents.len(), SEEDED_DOCUMENTS);
    assert_eq!(
        snap.capture_rules.as_ref().map_or(0, Vec::len),
        SEEDED_CAPTURE_RULES
    );
    assert_rule_states(snap.filter_rules.as_deref().unwrap_or(&[]));
    let head_seq = snap.head_seq;
    drop(store);
    head_seq
}

fn seed_commands() -> Vec<DomainCommand> {
    vec![
        DomainCommand::UpsertSource {
            id: WEB_SOURCE.to_string(),
            kind: SourceKind::WebCapture,
            title: "示例画廊".to_string(),
            site_url: Some("https://gallery.example.com/".to_string()),
            feed_url: Some(WEB_FEED.to_string()),
        },
        DomainCommand::UpsertSource {
            id: RSS_SOURCE.to_string(),
            kind: SourceKind::Rss,
            title: "示例播客".to_string(),
            site_url: Some("https://podcast.example.com/".to_string()),
            feed_url: Some(RSS_FEED.to_string()),
        },
        DomainCommand::UpsertSourceCaptureRule {
            source_id: WEB_SOURCE.to_string(),
            rule: gallery_capture_rule(),
            catalog_id: Some("generic-photo-gallery".to_string()),
        },
        DomainCommand::UpsertSubscription {
            id: "sub_m2_web".to_string(),
            source_id: WEB_SOURCE.to_string(),
            folder: "画廊".to_string(),
            title_override: None,
            view_mode: ViewMode::Gallery,
            is_muted: false,
            is_paused: false,
            sort_order: 1,
        },
        DomainCommand::UpsertSubscription {
            id: "sub_m2_rss".to_string(),
            source_id: RSS_SOURCE.to_string(),
            folder: "播客".to_string(),
            title_override: None,
            view_mode: ViewMode::Media,
            is_muted: false,
            is_paused: false,
            sort_order: 2,
        },
        ingest_doc(SeedDoc {
            id: GALLERY_DOC,
            source_id: WEB_SOURCE,
            title: "深度学习图集：卷积与注意力",
            author: Some("画廊编辑"),
            summary: "多张卷积特征图与注意力热图。",
            plain_text: "深度学习图集收录了卷积特征图与注意力热图。",
            canonical_url: "https://gallery.example.com/posts/deep-learning",
            published_at: 1_735_000_000_000,
            attachments: vec![
                image_attachment("https://gallery.example.com/images/conv.jpg", "卷积特征图"),
                image_attachment("https://gallery.example.com/images/attn.jpg", "注意力热图"),
            ],
            thread_parent_id: None,
        }),
        ingest_doc(SeedDoc {
            id: PODCAST_DOC,
            source_id: RSS_SOURCE,
            title: "Systems Weekly Podcast",
            author: Some("Lumi Audio"),
            summary: "English show notes for the database episode.",
            plain_text: "A podcast episode about SQLite, WAL, and reading systems.",
            canonical_url: "https://podcast.example.com/episodes/12",
            published_at: 1_735_000_100_000,
            attachments: vec![audio_attachment(
                "https://podcast.example.com/audio/ep12.mp3",
                "Episode 12",
            )],
            thread_parent_id: None,
        }),
        ingest_doc(SeedDoc {
            id: FORUM_ROOT,
            source_id: WEB_SOURCE,
            title: "线程：模型微调讨论",
            author: Some("楼主"),
            summary: "论坛楼主开帖。",
            plain_text: "欢迎讨论微调与数据集。",
            canonical_url: "https://forum.example.com/t/42",
            published_at: 1_735_000_200_000,
            attachments: Vec::new(),
            thread_parent_id: None,
        }),
        ingest_doc(SeedDoc {
            id: FORUM_REPLY,
            source_id: WEB_SOURCE,
            title: "Re: model tuning notes",
            author: Some("reader"),
            summary: "English reply on the forum thread.",
            plain_text: "Thanks for the notes. The gallery explains the architecture.",
            canonical_url: "https://forum.example.com/t/42#reply-1",
            published_at: 1_735_000_300_000,
            attachments: Vec::new(),
            thread_parent_id: Some(FORUM_ROOT),
        }),
        DomainCommand::UpsertFilterRule {
            id: ACTIVE_RULE.to_string(),
            name: "Star deep learning".to_string(),
            enabled: true,
            priority: 10,
            scope: FilterScope::All,
            match_mode: FilterMatchMode::All,
            conditions: vec![FilterCondition {
                field: FilterField::Title,
                operator: FilterOperator::Contains,
                value: CJK_QUERY.to_string(),
                case_sensitive: false,
            }],
            actions: FilterRuleActions {
                star: Some(true),
                ..FilterRuleActions::default()
            },
        },
    ]
}

fn invalid_remote_rule() -> DomainCommand {
    DomainCommand::UpsertFilterRule {
        id: INVALID_RULE.to_string(),
        name: "Quarantined remote regex".to_string(),
        enabled: true,
        priority: 50,
        scope: FilterScope::All,
        match_mode: FilterMatchMode::All,
        conditions: vec![FilterCondition {
            field: FilterField::AnyText,
            operator: FilterOperator::MatchesRegex,
            value: "a{100000}".to_string(),
            case_sensitive: false,
        }],
        actions: FilterRuleActions {
            mark_read: Some(true),
            ..FilterRuleActions::default()
        },
    }
}

fn gallery_capture_rule() -> SiteCaptureRule {
    SiteCaptureRule {
        list_url: "https://gallery.example.com/".to_string(),
        item_selector: "article".to_string(),
        title_selector: Some("h2".to_string()),
        title_attr: None,
        link_selector: Some("a".to_string()),
        link_attr: Some("href".to_string()),
        summary_selector: Some("p".to_string()),
        summary_attr: None,
        content_selector: None,
        author_selector: None,
        author_attr: None,
        published_selector: None,
        published_attr: None,
        image_selector: Some("img".to_string()),
        image_attr: Some("src".to_string()),
        media_selector: None,
        media_attr: None,
        thread_parent_selector: None,
        thread_parent_attr: None,
        use_json_ld: false,
        max_items: 20,
    }
}

struct SeedDoc {
    id: &'static str,
    source_id: &'static str,
    title: &'static str,
    author: Option<&'static str>,
    summary: &'static str,
    plain_text: &'static str,
    canonical_url: &'static str,
    published_at: i64,
    attachments: Vec<MediaAttachment>,
    thread_parent_id: Option<&'static str>,
}

fn ingest_doc(doc: SeedDoc) -> DomainCommand {
    let attachments = if doc.attachments.is_empty() {
        None
    } else {
        Some(doc.attachments)
    };
    DomainCommand::IngestDocument {
        id: doc.id.to_string(),
        source_id: Some(doc.source_id.to_string()),
        kind: DocumentKind::StreamItem,
        canonical_url: Some(doc.canonical_url.to_string()),
        title: doc.title.to_string(),
        author: doc.author.map(str::to_string),
        summary: doc.summary.to_string(),
        content_html: format!("<p>{}</p>", doc.plain_text),
        plain_text: doc.plain_text.to_string(),
        published_at: doc.published_at,
        published_at_estimated: Some(false),
        attachments,
        thread_parent_id: doc.thread_parent_id.map(str::to_string),
    }
}

fn image_attachment(url: &str, title: &str) -> MediaAttachment {
    MediaAttachment {
        url: url.to_string(),
        mime_type: Some("image/jpeg".to_string()),
        kind: MediaKind::Image,
        title: Some(title.to_string()),
        duration_secs: None,
        byte_length: Some(48_000),
        width: Some(800),
        height: Some(600),
        thumbnail_url: None,
    }
}

fn audio_attachment(url: &str, title: &str) -> MediaAttachment {
    MediaAttachment {
        url: url.to_string(),
        mime_type: Some("audio/mpeg".to_string()),
        kind: MediaKind::Audio,
        title: Some(title.to_string()),
        duration_secs: Some(900),
        byte_length: Some(8_000_000),
        width: None,
        height: None,
        thumbnail_url: None,
    }
}

fn assert_stats(db: &Path, seeded_head: i64) {
    let stdout = run_ok(&with_db(&["stats"], db));
    let stats = parse_json!(&stdout, serde_json::Value);
    assert_eq!(json_usize(&stats, "sources"), SEEDED_SOURCES);
    assert_eq!(json_usize(&stats, "subscriptions"), SEEDED_SUBSCRIPTIONS);
    assert_eq!(json_usize(&stats, "documents"), SEEDED_DOCUMENTS);
    assert_eq!(json_usize(&stats, "capture_rules"), SEEDED_CAPTURE_RULES);
    assert_eq!(json_usize(&stats, "filter_rules"), SEEDED_FILTER_RULES);
    assert_eq!(json_i64(&stats, "head_seq"), seeded_head);
}

fn assert_rules_listed(db: &Path) {
    let stdout = run_ok(&with_db(&["rules", "list"], db));
    let rules = parse_json!(&stdout, Vec<FilterRule>);
    assert_rule_states(&rules);
}

fn assert_rule_states(rules: &[FilterRule]) {
    assert_eq!(rules.len(), SEEDED_FILTER_RULES);
    let active = rules
        .iter()
        .find(|rule| rule.id == ACTIVE_RULE)
        .unwrap_or_else(|| panic!("missing active rule {ACTIVE_RULE}"));
    assert_eq!(active.validation_state, RuleValidationState::Valid);
    assert!(active.enabled);
    assert_eq!(active.actions.star, Some(true));
    assert_eq!(active.conditions.len(), 1);
    assert_eq!(active.conditions[0].operator, FilterOperator::Contains);
    assert_eq!(active.conditions[0].value, CJK_QUERY);

    let invalid = rules
        .iter()
        .find(|rule| rule.id == INVALID_RULE)
        .unwrap_or_else(|| panic!("missing quarantined rule {INVALID_RULE}"));
    assert_eq!(invalid.validation_state, RuleValidationState::Invalid);
    assert!(invalid.enabled);
    assert_eq!(invalid.conditions.len(), 1);
    assert_eq!(invalid.conditions[0].operator, FilterOperator::MatchesRegex);
    assert!(
        invalid
            .invalid_reason
            .as_ref()
            .is_some_and(|reason| !reason.is_empty()),
        "quarantined rule should carry an invalid_reason"
    );
}

fn assert_rules_apply_idempotent(db: &Path) -> i64 {
    let first_stdout = run_ok(&with_db(&["rules", "apply"], db));
    let first = parse_json!(&first_stdout, ApplyFilterRulesResponse);
    assert!(first.evaluated_documents > 0);
    assert!(first.matched_documents > 0);
    assert!(first.applied_commands > 0);
    let second_stdout = run_ok(&with_db(&["rules", "apply"], db));
    let second = parse_json!(&second_stdout, ApplyFilterRulesResponse);
    assert!(second.evaluated_documents > 0);
    assert!(second.matched_documents > 0);
    assert_eq!(second.applied_commands, 0);
    assert_eq!(second.head_seq, first.head_seq);
    first.head_seq
}

fn assert_cjk_search(db: &Path) {
    let stdout = run_ok(&with_db(&["search", CJK_QUERY], db));
    let hits = parse_json!(&stdout, Vec<SearchHit>);
    let hit = hits
        .iter()
        .find(|hit| hit.document_id == GALLERY_DOC)
        .unwrap_or_else(|| panic!("search {CJK_QUERY:?} missed {GALLERY_DOC}: {stdout}"));
    assert!(hit.title.contains(CJK_QUERY), "hit title {}", hit.title);
}

fn assert_rebuild(db: &Path, head_seq: i64) {
    let stdout = run_ok(&with_db(&["rebuild"], db));
    let report = parse_json!(&stdout, RebuildReport);
    assert_eq!(report.replayed_events, head_seq);
    assert_eq!(report.documents_count, SEEDED_DOCUMENTS);
    assert_eq!(report.annotations_count, 0);
}

fn assert_projections_survived_rebuild(db: &Path) {
    let store = UserStore::open(db).unwrap_or_else(|err| panic!("reopen after rebuild: {err}"));
    let snap = store
        .snapshot()
        .unwrap_or_else(|err| panic!("post-rebuild snapshot: {err}"));
    assert_eq!(snap.documents.len(), SEEDED_DOCUMENTS);
    assert_eq!(
        snap.capture_rules.as_ref().map_or(0, Vec::len),
        SEEDED_CAPTURE_RULES
    );
    assert_rule_states(snap.filter_rules.as_deref().unwrap_or(&[]));

    let gallery = find_doc(&snap.documents, GALLERY_DOC);
    assert!(gallery.state.is_starred, "rule star should survive rebuild");
    assert!(
        !gallery.state.is_read,
        "opening or rules must not mark read"
    );
    let images = gallery.attachments.as_deref().unwrap_or_default();
    assert!(images.len() >= 2, "gallery images should survive rebuild");
    assert!(images.iter().all(|item| item.kind == MediaKind::Image));

    let podcast = find_doc(&snap.documents, PODCAST_DOC);
    assert!(!podcast.state.is_starred);
    assert!(!podcast.state.is_read);
    let audio = podcast.attachments.as_deref().unwrap_or_default();
    assert!(audio.iter().any(|item| item.kind == MediaKind::Audio));

    let root = find_doc(&snap.documents, FORUM_ROOT);
    assert!(root.thread_parent_id.is_none());
    let reply = find_doc(&snap.documents, FORUM_REPLY);
    assert_eq!(reply.thread_parent_id.as_deref(), Some(FORUM_ROOT));

    for doc in &snap.documents {
        assert!(!doc.state.is_read, "{} should stay unread", doc.id);
        if doc.id != GALLERY_DOC {
            assert!(!doc.state.is_starred, "{} should stay unstarred", doc.id);
        }
    }
    drop(store);
}

fn assert_opml_round_trip(dir: &Path, db: &Path) {
    let opml_path = dir.join("subscriptions.opml");
    let fresh_db = dir.join("fresh.sqlite");
    let fresh_opml = dir.join("fresh.opml");

    let export_stdout = run_ok(&[
        OsStr::new("export-opml"),
        OsStr::new("--db"),
        db.as_os_str(),
        OsStr::new("--output"),
        opml_path.as_os_str(),
    ]);
    let wrote = parse_wrote_count(&export_stdout);
    let opml =
        fs::read_to_string(&opml_path).unwrap_or_else(|err| panic!("read exported OPML: {err}"));
    assert!(opml.contains("<opml"), "export should be OPML, got: {opml}");
    assert!(opml.contains("version=\"2.0\""));
    let exported_urls = opml_feed_urls(&opml);
    assert_eq!(wrote, SEEDED_SUBSCRIPTIONS);
    assert_eq!(exported_urls.len(), SEEDED_SUBSCRIPTIONS);
    assert!(exported_urls.contains(WEB_FEED));
    assert!(exported_urls.contains(RSS_FEED));

    let first_stdout = run_ok(&[
        OsStr::new("import-opml"),
        opml_path.as_os_str(),
        OsStr::new("--db"),
        fresh_db.as_os_str(),
    ]);
    let first = parse_json!(&first_stdout, OpmlImportResponse);
    assert!(first.errors.is_empty(), "import errors: {:?}", first.errors);
    assert_eq!(first.skipped_invalid, 0);
    assert!(first.imported_sources >= 1);
    assert_eq!(
        first.imported_sources + first.skipped_existing,
        exported_urls.len()
    );

    let second_stdout = run_ok(&[
        OsStr::new("import-opml"),
        opml_path.as_os_str(),
        OsStr::new("--db"),
        fresh_db.as_os_str(),
    ]);
    let second = parse_json!(&second_stdout, OpmlImportResponse);
    assert!(
        second.errors.is_empty(),
        "reimport errors: {:?}",
        second.errors
    );
    assert_eq!(second.imported_sources, 0);
    assert_eq!(second.skipped_existing, exported_urls.len());

    run_ok(&[
        OsStr::new("export-opml"),
        OsStr::new("--db"),
        fresh_db.as_os_str(),
        OsStr::new("--output"),
        fresh_opml.as_os_str(),
    ]);
    let fresh_xml =
        fs::read_to_string(&fresh_opml).unwrap_or_else(|err| panic!("read fresh OPML: {err}"));
    assert_eq!(opml_feed_urls(&fresh_xml), exported_urls);
}

fn assert_ssrf_blocked(output: &Output, blocked_host: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "SSRF target {blocked_host} should fail closed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let combined = format!("{stderr}\n{stdout}");
    let lowered = combined.to_ascii_lowercase();
    assert!(
        lowered.contains("ssrf") || lowered.contains("blocked"),
        "stderr should mention the SSRF block for {blocked_host}, got:\n{combined}"
    );
    assert!(
        combined.contains(blocked_host),
        "SSRF diagnostic should identify {blocked_host}, got:\n{combined}"
    );
}

fn find_doc<'a>(docs: &'a [DocumentView], id: &str) -> &'a DocumentView {
    docs.iter()
        .find(|doc| doc.id == id)
        .unwrap_or_else(|| panic!("missing document {id}"))
}

fn with_db(prefix: &[&str], db: &Path) -> Vec<OsString> {
    let mut args = Vec::with_capacity(prefix.len() + 2);
    for part in prefix {
        args.push((*part).into());
    }
    args.push("--db".into());
    args.push(db.as_os_str().to_os_string());
    args
}

fn run_ok<S: AsRef<OsStr>>(args: &[S]) -> String {
    let output = run_lumi(args);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "lumi failed with status {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );
    stdout
}

fn run_lumi<S: AsRef<OsStr>>(args: &[S]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lumi"))
        .args(args)
        .current_dir(std::env::temp_dir())
        .output()
        .unwrap_or_else(|err| panic!("failed to spawn lumi: {err}"))
}

fn json_usize(value: &serde_json::Value, key: &str) -> usize {
    let raw = value
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .unwrap_or_else(|| panic!("stats.{key} missing from {value}"));
    usize::try_from(raw).unwrap_or_else(|_| panic!("stats.{key} does not fit usize"))
}

fn json_i64(value: &serde_json::Value, key: &str) -> i64 {
    value
        .get(key)
        .and_then(serde_json::Value::as_i64)
        .unwrap_or_else(|| panic!("stats.{key} missing from {value}"))
}

fn parse_wrote_count(stdout: &str) -> usize {
    let line = stdout.lines().next().unwrap_or("").trim();
    let Some(rest) = line.strip_prefix("Wrote ") else {
        panic!("export-opml should print a write count, got: {stdout}");
    };
    let Some(number) = rest.split_whitespace().next() else {
        panic!("export-opml write count missing: {stdout}");
    };
    number
        .parse()
        .unwrap_or_else(|err| panic!("export-opml write count is not an integer ({err}): {stdout}"))
}

fn opml_feed_urls(opml: &str) -> BTreeSet<String> {
    let mut urls = BTreeSet::new();
    let mut rest = opml;
    const MARKER: &str = "xmlUrl=\"";
    while let Some(start) = rest.find(MARKER) {
        let after = &rest[start + MARKER.len()..];
        let Some(end) = after.find('"') else {
            break;
        };
        urls.insert(after[..end].to_string());
        rest = &after[end + 1..];
    }
    urls
}
