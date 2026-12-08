#![forbid(unsafe_code)]

//! Milestone M4 integration tests for the `EventActor` command matrix and the
//! Zero-Privilege Capability-Gated Plugin Sandbox (`crates/lumi-core/src/plugin/`).
//!
//! Covers:
//! - Strict `EventActor` authorization matrix across `Agent`, `Plugin`, `Scheduler`, and `Unknown`
//!   (both local `commit_events` and remote `apply_remote_events` validation).
//! - `PluginManifestV1` schema & security hygiene: dot-free `plugin_id`, wildcard rejection in
//!   `SecretGet`, `SsrfGuard` `AllowlistPolicy::PublicOnly` rejection of loopback/private hosts
//!   (even when present in the operator's allowlist!), and `EmitDomainCommand` disablement in M4.
//! - Zero-privilege default: installed plugin starts `enabled = false` with 0 grants; evaluating
//!   `ReadFencedContext` without grant returns `ErrorCode::Forbidden` and persists `'deny'` in
//!   `plugin_capability_audit`.
//! - Cross-plugin secret isolation (`plugin/alpha/secret/api_tok` vs `plugin/alpha_ext/secret/api_tok`
//!   vs `ai.provider.*`) with `'allow'`/`'deny'` audit trails that never leak plaintext secrets.
//! - Granting `ReadFencedContext` evaluates declarative `ReaderPanel` strictly over fenced spans
//!   (0 unread canary bytes), rejects scope widening, and resets `enabled = false` + clears prior
//!   grants whenever `manifest_sha256` changes on manifest upgrade.

use lumi_core::agent::{
    deterministic_knowledge_edge_id, deterministic_knowledge_entity_id, normalize_entity_name,
    AiProviderService, FencedStoreView,
};
use lumi_core::coordinates::{chapter_content_sha256, normalize_plain_text};
use lumi_core::db::now_ms;
use lumi_core::models::{
    Capability, CapabilityRequest, DocumentKind, DomainCommand, DomainEvent, EvaluatePluginRequest,
    EventActor, FilterMatchMode, FilterRuleActions, FilterScope, GrantPluginCapabilitiesRequest,
    InstallPluginRequest, KnowledgeEntityKind, KnowledgeRelation, LibraryFormat,
    PluginAuditDecision, PluginContribution, PluginDomain, PluginManifestV1, PluginRuntime,
    ReadingCursor, SourceKind, SynthesisNoteKind, ViewMode,
};
use lumi_core::net::SsrfGuard;
use lumi_core::plugin::{
    evaluate_plugin, grant_plugin_capabilities, install_plugin, plugin_vault_key,
    put_plugin_secret, validate_plugin_manifest, CapabilityBroker, PLUGIN_SCHEMA_VERSION,
};
use lumi_core::secrets::SecretVault;
use lumi_core::{ErrorCode, UserStore};
use tempfile::{tempdir, TempDir};

const BASE_TS: i64 = 1_760_200_000_000;
const PLUGIN_BOOK_CANARY: &str = "LUMI-CANARY-PLUGIN-5591";

struct TestEnv {
    _dir: TempDir,
    store: UserStore,
    vault: SecretVault,
    ssrf: SsrfGuard,
    ai: AiProviderService,
}

fn setup_env() -> TestEnv {
    let dir = tempdir().expect("create temp dir");
    let store = UserStore::open_empty(dir.path().join("lumi.sqlite")).expect("open user store");
    let vault = SecretVault::new(dir.path().join("secrets.json"));
    let ssrf = SsrfGuard::default();
    let ai = AiProviderService::new(ssrf.clone());
    TestEnv {
        _dir: dir,
        store,
        vault,
        ssrf,
        ai,
    }
}

fn make_manifest(
    id: &str,
    version: &str,
    capabilities: Vec<CapabilityRequest>,
    contributions: Vec<PluginContribution>,
) -> PluginManifestV1 {
    PluginManifestV1 {
        schema_version: PLUGIN_SCHEMA_VERSION,
        id: id.to_owned(),
        name: format!("Plugin {id}"),
        version: version.to_owned(),
        runtime: PluginRuntime::Declarative,
        domains: vec![PluginDomain::Reader],
        capabilities,
        contributions,
        services: Vec::new(),
        entry_sha256: None,
        min_core_version: 1,
    }
}

fn cap_req(capability: Capability, rationale: &str) -> CapabilityRequest {
    CapabilityRequest {
        capability,
        rationale: rationale.to_owned(),
    }
}

fn entity_cmd(name: &str) -> (String, DomainCommand) {
    let norm = normalize_entity_name(name);
    let id = deterministic_knowledge_entity_id(KnowledgeEntityKind::Concept, &norm);
    let cmd = DomainCommand::UpsertKnowledgeEntity {
        id: id.clone(),
        entity_kind: KnowledgeEntityKind::Concept,
        canonical_name: name.to_owned(),
        name_norm: norm,
        aliases: Vec::new(),
        description: format!("Concept {name}"),
    };
    (id, cmd)
}

fn seed_two_chapter_book(store: &UserStore, doc_id: &str, rev: &str) {
    let ch0 = normalize_plain_text("Visible chapter zero for plugin panel verification.");
    let ch1 = normalize_plain_text(&format!(
        "Unread chapter one contains {PLUGIN_BOOK_CANARY} behind the spoiler fence."
    ));
    store
        .commit_events(
            EventActor::User,
            &[
                DomainCommand::ImportLibraryDocument {
                    document_id: doc_id.to_owned(),
                    source_id: None,
                    format: LibraryFormat::Epub,
                    title: "Plugin Sandbox Fixture".to_owned(),
                    author: None,
                    summary: "Fixture summary.".to_owned(),
                    published_at: BASE_TS,
                    blob_sha256: None,
                    blob_mime: None,
                    blob_bytes: None,
                    total_chapters: 2,
                    linear_chapters: 2,
                    toc: Vec::new(),
                    language: Some("en".to_owned()),
                    isbn: None,
                    publisher: None,
                    revision_id: rev.to_owned(),
                },
                DomainCommand::AttachLibraryChapter {
                    document_id: doc_id.to_owned(),
                    revision_id: rev.to_owned(),
                    chapter_index: 0,
                    part_index: 0,
                    total_parts: 1,
                    title: "Ch 0".to_owned(),
                    content_html_part: format!("<p>{ch0}</p>"),
                    plain_text_part: ch0.clone(),
                    is_nonlinear: false,
                    source_href: Some("ch0.xhtml".to_owned()),
                    chapter_key: Some("ch0.xhtml".to_owned()),
                    expected_chapter_sha256: Some(chapter_content_sha256(&ch0)),
                    expected_char_count: Some(ch0.chars().count() as u32),
                },
                DomainCommand::AttachLibraryChapter {
                    document_id: doc_id.to_owned(),
                    revision_id: rev.to_owned(),
                    chapter_index: 1,
                    part_index: 0,
                    total_parts: 1,
                    title: "Ch 1".to_owned(),
                    content_html_part: format!("<p>{ch1}</p>"),
                    plain_text_part: ch1.clone(),
                    is_nonlinear: false,
                    source_href: Some("ch1.xhtml".to_owned()),
                    chapter_key: Some("ch1.xhtml".to_owned()),
                    expected_chapter_sha256: Some(chapter_content_sha256(&ch1)),
                    expected_char_count: Some(ch1.chars().count() as u32),
                },
                DomainCommand::SetDocumentState {
                    document_id: doc_id.to_owned(),
                    is_read: None,
                    is_starred: None,
                    read_later: None,
                    progress_observed_at: Some(BASE_TS + 1_000),
                    cursor: Some(ReadingCursor {
                        chapter_index: 0,
                        block_index: 0,
                        sentence_index: 0,
                        scroll_ratio: 0.25,
                        media_position_ms: None,
                        revision_id: Some(rev.to_owned()),
                    }),
                    rule_id: None,
                },
            ],
        )
        .expect("seed two-chapter book");
}

#[test]
fn event_actor_command_matrix_enforces_agent_plugin_and_scheduler_boundaries() {
    let env = setup_env();
    let (ent_a, cmd_ent_a) = entity_cmd("Actor Alpha");
    let (ent_b, cmd_ent_b) = entity_cmd("Actor Beta");
    let (cf, ct) = if ent_a < ent_b {
        (ent_a.clone(), ent_b.clone())
    } else {
        (ent_b.clone(), ent_a.clone())
    };
    let edge_id = deterministic_knowledge_edge_id(KnowledgeRelation::RelatedTo, &cf, &ct);
    let cmd_edge = DomainCommand::UpsertKnowledgeEdge {
        id: edge_id.clone(),
        relation: KnowledgeRelation::RelatedTo,
        from_entity_id: cf.clone(),
        to_entity_id: ct.clone(),
        strength_milli: 750,
        evidence: Vec::new(),
    };
    let cmd_ingest = DomainCommand::IngestDocument {
        id: "doc-matrix-1".to_owned(),
        source_id: None,
        kind: DocumentKind::StreamItem,
        canonical_url: Some("https://example.com/matrix".to_owned()),
        title: "Matrix Doc".to_owned(),
        author: None,
        summary: "Summary".to_owned(),
        content_html: "<p>Body text.</p>".to_owned(),
        plain_text: "Body text.".to_owned(),
        published_at: BASE_TS,
        published_at_estimated: None,
        attachments: None,
        thread_parent_id: None,
    };
    let cmd_set_state_no_cursor = DomainCommand::SetDocumentState {
        document_id: "doc-matrix-1".to_owned(),
        is_read: Some(true),
        is_starred: None,
        read_later: None,
        progress_observed_at: None,
        cursor: None,
        rule_id: None,
    };
    let cmd_set_state_with_cursor = DomainCommand::SetDocumentState {
        document_id: "doc-matrix-1".to_owned(),
        is_read: None,
        is_starred: None,
        read_later: None,
        progress_observed_at: Some(BASE_TS + 50),
        cursor: Some(ReadingCursor {
            chapter_index: 0,
            block_index: 0,
            sentence_index: 0,
            scroll_ratio: 0.5,
            media_position_ms: None,
            revision_id: None,
        }),
        rule_id: None,
    };
    let cmd_set_state_with_observed_only = DomainCommand::SetDocumentState {
        document_id: "doc-matrix-1".to_owned(),
        is_read: Some(false),
        is_starred: None,
        read_later: None,
        progress_observed_at: Some(BASE_TS + 60),
        cursor: None,
        rule_id: None,
    };
    let cmd_annotation = DomainCommand::SaveAnnotation {
        id: "ann-matrix-1".to_owned(),
        document_id: "doc-matrix-1".to_owned(),
        chapter_index: 0,
        start_block: 0,
        start_sentence: 0,
        end_block: 0,
        end_sentence: 0,
        quote_text: "Body text.".to_owned(),
        note_text: "Note".to_owned(),
        color: "amber".to_owned(),
        revision_id: None,
    };
    let cmd_note = DomainCommand::SaveSynthesisNote {
        id: "note-matrix-1".to_owned(),
        title: "Note".to_owned(),
        note_kind: SynthesisNoteKind::Synthesis,
        markdown: "Markdown body.".to_owned(),
        entity_ids: vec![ent_a.clone()],
        anchors: Vec::new(),
        provenance: None,
    };
    let cmd_source = DomainCommand::UpsertSource {
        id: "src-matrix-1".to_owned(),
        kind: SourceKind::Rss,
        title: "Feed".to_owned(),
        site_url: None,
        feed_url: Some("https://example.com/feed.xml".to_owned()),
    };
    let cmd_filter = DomainCommand::UpsertFilterRule {
        id: "rule-matrix-1".to_owned(),
        name: "Rule".to_owned(),
        enabled: true,
        priority: 1,
        scope: FilterScope::All,
        match_mode: FilterMatchMode::All,
        conditions: Vec::new(),
        actions: FilterRuleActions {
            mark_read: Some(true),
            star: None,
            read_later: None,
            override_view_mode: None,
        },
    };
    let delete_commands: [(&str, DomainCommand); 7] = [
        (
            "DeleteSourceCaptureRule",
            DomainCommand::DeleteSourceCaptureRule {
                source_id: "src-matrix-1".to_owned(),
            },
        ),
        (
            "DeleteFilterRule",
            DomainCommand::DeleteFilterRule {
                id: "rule-matrix-1".to_owned(),
            },
        ),
        (
            "DeleteAnnotation",
            DomainCommand::DeleteAnnotation {
                id: "ann-matrix-1".to_owned(),
            },
        ),
        (
            "DeleteVocabCard",
            DomainCommand::DeleteVocabCard {
                id: "vc_dummy".to_owned(),
            },
        ),
        (
            "DeleteKnowledgeEntity",
            DomainCommand::DeleteKnowledgeEntity { id: ent_a },
        ),
        (
            "DeleteKnowledgeEdge",
            DomainCommand::DeleteKnowledgeEdge {
                id: edge_id,
                relation: KnowledgeRelation::RelatedTo,
                from_entity_id: cf,
                to_entity_id: ct,
            },
        ),
        (
            "DeleteSynthesisNote",
            DomainCommand::DeleteSynthesisNote {
                id: "note-matrix-1".to_owned(),
            },
        ),
    ];

    // Seed baseline document as User so state/annotation rejections prove actor auth, not FK errors.
    env.store
        .commit_events(EventActor::User, std::slice::from_ref(&cmd_ingest))
        .expect("seed baseline document");

    // --- 1. EventActor::Agent ---
    // Allowed: UpsertKnowledgeEntity & UpsertKnowledgeEdge.
    env.store
        .commit_events(
            EventActor::Agent,
            &[cmd_ent_a.clone(), cmd_ent_b, cmd_edge.clone()],
        )
        .expect("Agent may upsert knowledge entities and edges");

    // Forbidden: SetDocumentState, SaveAnnotation, IngestDocument, SaveSynthesisNote, and ALL Delete*.
    let agent_forbidden: [(&str, DomainCommand); 8] = [
        (
            "SetDocumentState(no cursor)",
            cmd_set_state_no_cursor.clone(),
        ),
        (
            "SetDocumentState(with cursor)",
            cmd_set_state_with_cursor.clone(),
        ),
        ("SaveAnnotation", cmd_annotation.clone()),
        ("IngestDocument", cmd_ingest.clone()),
        ("SaveSynthesisNote", cmd_note.clone()),
        ("UpsertSource", cmd_source.clone()),
        (
            "PromoteToLibrary",
            DomainCommand::PromoteToLibrary {
                document_id: "doc-matrix-1".to_owned(),
            },
        ),
        (
            "RemoveSubscription",
            DomainCommand::RemoveSubscription {
                id: "sub-1".to_owned(),
            },
        ),
    ];
    for (label, cmd) in agent_forbidden.into_iter().chain(delete_commands.clone()) {
        let err = match env.store.commit_events(EventActor::Agent, &[cmd]) {
            Err(err) => err,
            Ok(_) => panic!("Agent must be forbidden from {label}"),
        };
        assert_eq!(
            err.code(),
            ErrorCode::Forbidden,
            "Agent {label} expected Forbidden, got {:?}",
            err.code()
        );
    }

    // --- 2. EventActor::Plugin (forbidden from ALL commands, local AND remote!) ---
    let sched_import = DomainCommand::ImportLibraryDocument {
        document_id: "book-sched-1".to_owned(),
        source_id: None,
        format: LibraryFormat::Email,
        title: "Scheduled Newsletter".to_owned(),
        author: None,
        summary: "Newsletter body.".to_owned(),
        published_at: BASE_TS,
        blob_sha256: None,
        blob_mime: None,
        blob_bytes: None,
        total_chapters: 1,
        linear_chapters: 1,
        toc: Vec::new(),
        language: Some("en".to_owned()),
        isbn: None,
        publisher: None,
        revision_id: "rev-sched-1".to_owned(),
    };
    let sched_plain = normalize_plain_text("Newsletter paragraph one.");
    let sched_chapter = DomainCommand::AttachLibraryChapter {
        document_id: "book-sched-1".to_owned(),
        revision_id: "rev-sched-1".to_owned(),
        chapter_index: 0,
        part_index: 0,
        total_parts: 1,
        title: "Issue 1".to_owned(),
        content_html_part: format!("<p>{sched_plain}</p>"),
        plain_text_part: sched_plain.clone(),
        is_nonlinear: false,
        source_href: Some("issue1.xhtml".to_owned()),
        chapter_key: Some("issue1.xhtml".to_owned()),
        expected_chapter_sha256: Some(chapter_content_sha256(&sched_plain)),
        expected_char_count: Some(sched_plain.chars().count() as u32),
    };
    let plugin_all_forbidden: [(&str, DomainCommand); 11] = [
        ("UpsertKnowledgeEntity", cmd_ent_a.clone()),
        ("UpsertKnowledgeEdge", cmd_edge),
        ("SaveSynthesisNote", cmd_note),
        ("SetDocumentState", cmd_set_state_no_cursor.clone()),
        ("SaveAnnotation", cmd_annotation),
        ("IngestDocument", cmd_ingest),
        ("UpsertSource", cmd_source),
        ("UpsertFilterRule", cmd_filter),
        ("ImportLibraryDocument", sched_import.clone()),
        ("AttachLibraryChapter", sched_chapter.clone()),
        (
            "SetDocumentViewMode",
            DomainCommand::SetDocumentViewMode {
                document_id: "doc-matrix-1".to_owned(),
                view_mode_override: Some(ViewMode::Article),
                rule_id: None,
            },
        ),
    ];
    for (idx, (label, cmd)) in plugin_all_forbidden
        .into_iter()
        .chain(delete_commands)
        .enumerate()
    {
        let err = match env
            .store
            .commit_events(EventActor::Plugin, std::slice::from_ref(&cmd))
        {
            Err(err) => err,
            Ok(_) => panic!("Plugin must be forbidden from {label}"),
        };
        assert_eq!(err.code(), ErrorCode::Forbidden);

        // Remote sync must also reject known actor `Plugin`!
        let remote_ev = DomainEvent {
            seq: 0,
            event_id: format!("ev_remote_plugin_{idx}"),
            hlc_ts: BASE_TS + 1_000 + idx as i64,
            actor: EventActor::Plugin,
            command: cmd,
        };
        let push = env
            .store
            .apply_remote_events(&[remote_ev])
            .expect("apply remote plugin event");
        assert_eq!(push.accepted, 0);
        assert_eq!(push.rejected.len(), 1);
        assert_eq!(push.rejected[0].code, ErrorCode::Forbidden);
    }

    // --- 3. EventActor::Scheduler ---
    // Allowed: ImportLibraryDocument, AttachLibraryChapter, and SetDocumentState with cursor: None & progress_observed_at: None.
    env.store
        .commit_events(
            EventActor::Scheduler,
            &[sched_import, sched_chapter, cmd_set_state_no_cursor],
        )
        .expect("Scheduler must be allowed library imports and cursorless state updates");

    // Forbidden: setting non-None cursor OR non-None progress_observed_at!
    let sched_cursor_err = env
        .store
        .commit_events(EventActor::Scheduler, &[cmd_set_state_with_cursor])
        .expect_err("Scheduler must be forbidden from setting non-None cursor");
    assert_eq!(sched_cursor_err.code(), ErrorCode::Forbidden);

    let sched_obs_err = env
        .store
        .commit_events(EventActor::Scheduler, &[cmd_set_state_with_observed_only])
        .expect_err("Scheduler must be forbidden from setting progress_observed_at");
    assert_eq!(sched_obs_err.code(), ErrorCode::Forbidden);

    // Local origination with `EventActor::Unknown` is also strictly forbidden.
    let unknown_local_err = env
        .store
        .commit_events(EventActor::unknown(), &[cmd_ent_a])
        .expect_err("local commit as Unknown actor must fail");
    assert_eq!(unknown_local_err.code(), ErrorCode::Forbidden);
}

#[test]
fn plugin_manifest_validation_rejects_dots_wildcards_and_private_hosts() {
    // Even if the operator allowlisted loopback hosts for RSS fetching, plugins MUST use `PublicOnly`!
    let guard_with_allowlist = SsrfGuard::new(["127.0.0.1", "localhost"]);

    // 1. Dot in plugin_id ("foo.bar") and malformed IDs rejected.
    for bad_id in ["foo.bar", "FooBar", "-leading", "a/b", ""] {
        let m = make_manifest(bad_id, "1.0.0", Vec::new(), Vec::new());
        let err = match validate_plugin_manifest(&m, &guard_with_allowlist) {
            Err(err) => err,
            Ok(_) => panic!("plugin_id {bad_id:?} must be rejected"),
        };
        assert_eq!(err.code(), ErrorCode::ValidationFailed);
    }

    // 2. Wildcard "*" and path/dot secrets in `SecretGet` rejected.
    for bad_key in ["*", "api_*", "ai.provider.openai", "../other/tok", ""] {
        let m = make_manifest(
            "secret_bad",
            "1.0.0",
            vec![cap_req(
                Capability::SecretGet {
                    secret_key: bad_key.to_owned(),
                },
                "Attempt broad secret access",
            )],
            Vec::new(),
        );
        let err = match validate_plugin_manifest(&m, &guard_with_allowlist) {
            Err(err) => err,
            Ok(_) => panic!("secret_key {bad_key:?} must be rejected"),
        };
        assert_eq!(err.code(), ErrorCode::ValidationFailed);
    }

    // 3. Private / loopback / link-local hosts in `NetworkFetchAllowlisted` rejected by SsrfGuard `PublicOnly`.
    for bad_host in [
        "127.0.0.1",
        "localhost",
        "sub.localhost",
        "10.0.0.1",
        "169.254.169.254",
        "192.168.1.10",
        "[::1]",
        "*.example.com",
    ] {
        let m = make_manifest(
            "net_bad",
            "1.0.0",
            vec![cap_req(
                Capability::NetworkFetchAllowlisted {
                    hosts: vec![bad_host.to_owned()],
                },
                "Attempt internal SSRF fetch",
            )],
            Vec::new(),
        );
        let err = match validate_plugin_manifest(&m, &guard_with_allowlist) {
            Err(err) => err,
            Ok(_) => panic!("host {bad_host:?} must be rejected under PublicOnly"),
        };
        assert!(
            matches!(
                err.code(),
                ErrorCode::SsrfBlocked | ErrorCode::ValidationFailed
            ),
            "unexpected error code for host {bad_host:?}: {:?}",
            err.code()
        );
    }

    // Positive control: clean dot-free id + public HTTPS hostname + strict secret key passes validation.
    let valid = make_manifest(
        "clean_plugin-1",
        "1.0.0",
        vec![
            cap_req(
                Capability::SecretGet {
                    secret_key: "api_tok".to_owned(),
                },
                "Read scoped plugin token",
            ),
            cap_req(
                Capability::NetworkFetchAllowlisted {
                    hosts: vec!["api.example.org".to_owned()],
                },
                "Fetch public dictionary entry",
            ),
        ],
        Vec::new(),
    );
    let sha = validate_plugin_manifest(&valid, &guard_with_allowlist).expect("valid manifest");
    assert_eq!(sha.len(), 64);
}

#[tokio::test]
async fn zero_privilege_default_denies_and_audits_ungranted_fenced_context() {
    let env = setup_env();
    seed_two_chapter_book(&env.store, "book-zp-1", "rev-zp-1");
    let view = FencedStoreView::new(&env.store);

    let manifest = make_manifest(
        "zero_priv",
        "1.0.0",
        vec![cap_req(
            Capability::ReadFencedContext { max_spans: 8 },
            "Display visible spans inside reader panel",
        )],
        vec![PluginContribution::ReaderPanel {
            id: "panel_main".to_owned(),
            title: "Context Panel".to_owned(),
            max_spans: 8,
            template_body: "Spans: {{ spans | count }}".to_owned(),
        }],
    );

    let installed = install_plugin(
        &view,
        &env.ssrf,
        &InstallPluginRequest {
            manifest,
            package: None,
            allow_unsigned_dev: Some(true),
            allow_downgrade: None,
            allow_publisher_change: None,
        },
    )
    .expect("install plugin");
    assert!(
        !installed.enabled,
        "newly installed plugin must start disabled"
    );
    assert!(
        installed.granted_capabilities.is_empty(),
        "newly installed plugin must start with 0 capability grants"
    );

    // 1. Evaluating while disabled fails with `Forbidden` and persists a `'deny'` audit row.
    let disabled_err = evaluate_plugin(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        false,
        "zero_priv",
        &EvaluatePluginRequest {
            document_id: Some("book-zp-1".to_owned()),
            contribution_id: Some("panel_main".to_owned()),
            invoke_capability: Some(Capability::ReadFencedContext { max_spans: 4 }),
            ..Default::default()
        },
    )
    .await
    .expect_err("disabled plugin must be denied");
    assert_eq!(disabled_err.code(), ErrorCode::Forbidden);

    // 2. Enable plugin WITHOUT granting `ReadFencedContext` -> still `Forbidden` + `'deny'` audit row!
    let enabled_empty = grant_plugin_capabilities(
        &view,
        "zero_priv",
        &GrantPluginCapabilitiesRequest {
            capabilities: Vec::new(),
            enabled: true,
            expires_in_days: None,
        },
    )
    .expect("enable with zero grants");
    assert!(enabled_empty.enabled);
    assert!(enabled_empty.granted_capabilities.is_empty());

    let ungranted_err = evaluate_plugin(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        false,
        "zero_priv",
        &EvaluatePluginRequest {
            document_id: Some("book-zp-1".to_owned()),
            contribution_id: Some("panel_main".to_owned()),
            invoke_capability: Some(Capability::ReadFencedContext { max_spans: 4 }),
            ..Default::default()
        },
    )
    .await
    .expect_err("ungranted ReadFencedContext must be denied");
    assert_eq!(ungranted_err.code(), ErrorCode::Forbidden);

    let audit_rows = view
        .list_plugin_audit(Some("zero_priv"), 20)
        .expect("list audit rows");
    let deny_rows: Vec<_> = audit_rows
        .iter()
        .filter(|row| {
            row.capability == "read_fenced_context" && row.decision == PluginAuditDecision::Deny
        })
        .collect();
    assert!(
        deny_rows.len() >= 2,
        "expected persisted 'deny' audit rows for disabled and ungranted invocations, got: {audit_rows:?}"
    );

    // 3. EmitDomainCommand cannot be granted in M4.
    let emit_err = grant_plugin_capabilities(
        &view,
        "zero_priv",
        &GrantPluginCapabilitiesRequest {
            capabilities: vec![Capability::EmitDomainCommand {
                ops: vec!["upsert_knowledge_entity".to_owned()],
            }],
            enabled: true,
            expires_in_days: None,
        },
    )
    .expect_err("EmitDomainCommand must be Forbidden in M4");
    assert_eq!(emit_err.code(), ErrorCode::Forbidden);
}

#[test]
fn cross_plugin_secret_isolation_and_audit_trails() {
    let env = setup_env();
    let view = FencedStoreView::new(&env.store);

    assert_eq!(
        plugin_vault_key("alpha", "api_tok").expect("alpha vault key"),
        "plugin/alpha/secret/api_tok"
    );
    assert_eq!(
        plugin_vault_key("alpha_ext", "api_tok").expect("alpha_ext vault key"),
        "plugin/alpha_ext/secret/api_tok"
    );

    let alpha_secret = "ALPHA-TOP-SECRET-111";
    let alpha_ext_secret = "ALPHA-EXT-SECRET-222";
    let ai_secret = "AI-PROVIDER-MASTER-KEY-333";

    put_plugin_secret(&env.vault, "alpha", "api_tok", alpha_secret).expect("store alpha secret");
    put_plugin_secret(&env.vault, "alpha_ext", "api_tok", alpha_ext_secret)
        .expect("store alpha_ext secret");
    env.vault
        .put("ai.provider.openai", ai_secret)
        .expect("store ai provider secret");

    let alpha_manifest = make_manifest(
        "alpha",
        "1.0.0",
        vec![cap_req(
            Capability::SecretGet {
                secret_key: "api_tok".to_owned(),
            },
            "Access alpha API token",
        )],
        Vec::new(),
    );
    let alpha_ext_manifest = make_manifest(
        "alpha_ext",
        "1.0.0",
        vec![cap_req(
            Capability::SecretGet {
                secret_key: "api_tok".to_owned(),
            },
            "Access alpha_ext API token",
        )],
        Vec::new(),
    );
    install_plugin(
        &view,
        &env.ssrf,
        &InstallPluginRequest {
            manifest: alpha_manifest,
            package: None,
            allow_unsigned_dev: Some(true),
            allow_downgrade: None,
            allow_publisher_change: None,
        },
    )
    .expect("install alpha");
    let ext_record = install_plugin(
        &view,
        &env.ssrf,
        &InstallPluginRequest {
            manifest: alpha_ext_manifest,
            package: None,
            allow_unsigned_dev: Some(true),
            allow_downgrade: None,
            allow_publisher_change: None,
        },
    )
    .expect("install alpha_ext");

    let alpha_record = grant_plugin_capabilities(
        &view,
        "alpha",
        &GrantPluginCapabilitiesRequest {
            capabilities: vec![Capability::SecretGet {
                secret_key: "api_tok".to_owned(),
            }],
            enabled: true,
            expires_in_days: Some(7),
        },
    )
    .expect("grant alpha SecretGet");

    let alpha_broker = CapabilityBroker::new(&view, &alpha_record).expect("alpha broker");
    let got = alpha_broker
        .get_secret(&env.vault, "api_tok")
        .expect("alpha reads own secret");
    assert_eq!(got.as_deref(), Some(alpha_secret));
    assert_ne!(got.as_deref(), Some(alpha_ext_secret));

    // Attempt cross-plugin traversal, dot-namespaced `ai.provider.*`, and undeclared key reads.
    for forbidden_key in [
        "../alpha_ext/secret/api_tok",
        "plugin/alpha_ext/secret/api_tok",
        "ai.provider.openai",
        "ai.provider.*",
        "other_tok",
    ] {
        let err = match alpha_broker.get_secret(&env.vault, forbidden_key) {
            Err(err) => err,
            Ok(_) => panic!("alpha must NOT read secret key {forbidden_key:?}"),
        };
        assert_eq!(err.code(), ErrorCode::Forbidden);
    }

    // Un-granted sibling `alpha_ext` cannot read even its own secret key yet.
    let ext_broker = CapabilityBroker::new(&view, &ext_record).expect("alpha_ext broker");
    let ext_err = ext_broker
        .get_secret(&env.vault, "api_tok")
        .expect_err("ungranted alpha_ext must be denied");
    assert_eq!(ext_err.code(), ErrorCode::Forbidden);

    // Verify `'allow'` and `'deny'` audit entries exist and NEVER store plaintext secrets.
    let alpha_audit = view
        .list_plugin_audit(Some("alpha"), 50)
        .expect("alpha audit");
    assert!(alpha_audit
        .iter()
        .any(|e| e.capability == "secret_get" && e.decision == PluginAuditDecision::Allow));
    assert!(
        alpha_audit
            .iter()
            .filter(|e| e.capability == "secret_get" && e.decision == PluginAuditDecision::Deny)
            .count()
            >= 5
    );
    for entry in &alpha_audit {
        assert!(!entry.reason.contains(alpha_secret));
        assert!(!entry.reason.contains(alpha_ext_secret));
        assert!(!entry.reason.contains(ai_secret));
        if let Some(ref hash) = entry.payload_sha256 {
            assert!(!hash.contains(alpha_secret));
        }
    }
}

#[tokio::test]
async fn granted_reader_panel_is_spoiler_fenced_and_manifest_upgrade_clears_grants() {
    let env = setup_env();
    seed_two_chapter_book(&env.store, "book-panel-1", "rev-panel-1");
    let view = FencedStoreView::new(&env.store);

    let panel_contribution = PluginContribution::ReaderPanel {
        id: "fenced_preview".to_owned(),
        title: "Fenced Preview".to_owned(),
        max_spans: 8,
        template_body:
            "Chapters={{ manifest.visible_chapters }} Spans={{ spans | count }}\n{{ spans | fenced_join(\" | \") }}"
                .to_owned(),
    };
    let manifest_v1 = make_manifest(
        "panel_reader",
        "1.0.0",
        vec![cap_req(
            Capability::ReadFencedContext { max_spans: 8 },
            "Render visible reading spans",
        )],
        vec![panel_contribution.clone()],
    );
    let rec_v1 = install_plugin(
        &view,
        &env.ssrf,
        &InstallPluginRequest {
            manifest: manifest_v1,
            package: None,
            allow_unsigned_dev: Some(true),
            allow_downgrade: None,
            allow_publisher_change: None,
        },
    )
    .expect("install v1");

    let granted = grant_plugin_capabilities(
        &view,
        "panel_reader",
        &GrantPluginCapabilitiesRequest {
            capabilities: vec![Capability::ReadFencedContext { max_spans: 8 }],
            enabled: true,
            expires_in_days: Some(30),
        },
    )
    .expect("grant ReadFencedContext");
    assert!(granted.enabled);
    assert_eq!(granted.granted_capabilities.len(), 1);

    // Evaluate declarative `ReaderPanel` -> contains Ch.0 visible text, ZERO unread Ch.1 canary!
    let eval = evaluate_plugin(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        false,
        "panel_reader",
        &EvaluatePluginRequest {
            document_id: Some("book-panel-1".to_owned()),
            contribution_id: Some("fenced_preview".to_owned()),
            invoke_capability: None,
            ..Default::default()
        },
    )
    .await
    .expect("evaluate ReaderPanel");
    assert_eq!(eval.plugin_id, "panel_reader");
    assert_eq!(eval.contribution_id.as_deref(), Some("fenced_preview"));
    assert!(eval.rendered_output.contains("Chapters=1"));
    assert!(
        eval.rendered_output
            .contains("Visible chapter zero for plugin panel verification."),
        "rendered output should contain visible Ch.0 span: {}",
        eval.rendered_output
    );
    assert!(
        !eval.rendered_output.contains(PLUGIN_BOOK_CANARY),
        "unread Ch.1 canary leaked into plugin ReaderPanel output!"
    );
    let fence_manifest = eval.manifest.expect("ReaderPanel returns FenceManifest");
    assert_eq!(fence_manifest.visible_chapters, 1);
    assert!(fence_manifest.dropped_cross_fence_spans > 0);

    // Scope widening beyond granted max_spans = 8 must be denied!
    let widened_err = evaluate_plugin(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        false,
        "panel_reader",
        &EvaluatePluginRequest {
            document_id: Some("book-panel-1".to_owned()),
            contribution_id: Some("fenced_preview".to_owned()),
            invoke_capability: Some(Capability::ReadFencedContext { max_spans: 16 }),
            ..Default::default()
        },
    )
    .await
    .expect_err("scope-widened ReadFencedContext(16) must be Forbidden");
    assert_eq!(widened_err.code(), ErrorCode::Forbidden);

    // Updating manifest (`manifest_sha256` change) MUST reset `enabled = false` and clear prior grants!
    let manifest_v2 = make_manifest(
        "panel_reader",
        "1.1.0",
        vec![cap_req(
            Capability::ReadFencedContext { max_spans: 8 },
            "Render visible reading spans (upgraded)",
        )],
        vec![panel_contribution],
    );
    let rec_v2 = install_plugin(
        &view,
        &env.ssrf,
        &InstallPluginRequest {
            manifest: manifest_v2,
            package: None,
            allow_unsigned_dev: Some(true),
            allow_downgrade: None,
            allow_publisher_change: None,
        },
    )
    .expect("upgrade to v2");
    assert_ne!(rec_v1.manifest_sha256, rec_v2.manifest_sha256);
    assert!(
        !rec_v2.enabled,
        "manifest upgrade changing manifest_sha256 must reset enabled = false"
    );
    assert!(
        rec_v2.granted_capabilities.is_empty(),
        "manifest upgrade changing manifest_sha256 must clear all prior grants"
    );
    assert!(
        view.load_plugin_active_grants("panel_reader", now_ms())
            .expect("load active grants")
            .is_empty(),
        "no active plugin grants may remain after manifest_sha256 changes"
    );

    let post_upgrade_err = evaluate_plugin(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        false,
        "panel_reader",
        &EvaluatePluginRequest {
            document_id: Some("book-panel-1".to_owned()),
            contribution_id: Some("fenced_preview".to_owned()),
            invoke_capability: None,
            ..Default::default()
        },
    )
    .await
    .expect_err("upgraded plugin must stay disabled until user re-grants");
    assert_eq!(post_upgrade_err.code(), ErrorCode::Forbidden);
}
