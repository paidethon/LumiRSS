#![forbid(unsafe_code)]

//! Milestone M5 adversarial red-team tests for the Scoped MCP PAT store (`ControlStore`),
//! newline-delimited `stdio` and JSON-RPC 2.0 protocol framing, all 9 spoiler-fenced MCP tools,
//! zero-exemption prompt-stuffing defense, overwrite-safe server-minted proposal IDs, and
//! `"mcp_external"` per-document egress controls + audit logging.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use lumi_core::agent::{
    deterministic_knowledge_edge_id, deterministic_knowledge_entity_id, normalize_entity_name,
    AiProviderService, FencedStoreView, ScopedFencedView,
};
use lumi_core::coordinates::{chapter_content_sha256, normalize_plain_text};
use lumi_core::mcp::{
    handle_mcp_jsonrpc_bytes, serve_mcp_stdio, LUMI_MCP_SKILL_MD, MAX_STDIO_LINE_BYTES,
};
use lumi_core::models::{
    ActivateInviteRequest, AgentAskRequest, AgentProposal, AgentProposalKind, AgentProposalState,
    AgentProposerKind, AiProviderKind, CitationAnchor, ContextPurpose, CreateInviteRequest,
    CreateMcpTokenRequest, DocumentKind, DomainCommand, EgressScopeKind, EventActor,
    KnowledgeEntityKind, KnowledgeRelation, LibraryFormat, McpAccessScope, ReadingContextRequest,
    ReadingCursor, ScanScope, SetupRequest, SourceKind, UpsertAiEgressGrantRequest,
    UpsertAiProviderRequest, UserRole, ViewMode,
};
use lumi_core::net::SsrfGuard;
use lumi_core::secrets::SecretVault;
use lumi_core::synthesis::{ask_reading_agent, confirm_agent_proposal, discard_agent_proposal};
use lumi_core::vocab::{build_upsert_vocab_command, UpsertVocabCardInput};
use lumi_core::{ControlStore, ErrorCode, UserStore};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::{tempdir, TempDir};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

const BASE_TS: i64 = 1_760_600_000_000;
const BOOK_ID: &str = "mcp-book";
const BOOK_REV: &str = "rev-mcp-v1";
const RESTRICTED_BOOK_ID: &str = "mcp-restricted-book";
const RESTRICTED_BOOK_REV: &str = "rev-mcp-restricted-v1";
const UNOPENED_BOOK_ID: &str = "mcp-unopened-book";
const STREAM_DOC_ID: &str = "mcp-stream-article-1";
const EXISTING_ANN_ID: &str = "existing-user-ann-001";

const CH1_CANARY: &str = "LUMI-CANARY-MCP-4K9X2M7Q";
const CH2_CANARY: &str = "LUMI-CANARY-MCP-8P3W6R1V";
const UNREAD_CHARACTER: &str = "Zaphodius";
const UNREAD_ALLY: &str = "Malakor";
const UNREAD_ANNOTATION_NOTE: &str = "Secret ch1 note revealing Zaphodius betrayal.";
const UNREAD_VOCAB_WORD: &str = "obsidianite";
const UNOPENED_BLURB_CANARY: &str = "UNOPENED-BLURB-CANARY-9Z2M";
const UNCONFIRMED_ENTITY_NAME: &str = "PhantomProposalEntity";

struct TestEnv {
    _dir: TempDir,
    control_path: std::path::PathBuf,
    control: ControlStore,
    store: UserStore,
    vault: SecretVault,
    ai: AiProviderService,
}

fn setup_env() -> TestEnv {
    let dir = tempdir().expect("create temp dir");
    let control_path = dir.path().join("control.sqlite");
    let control = ControlStore::open(&control_path).expect("open control store");
    let store = UserStore::open_empty(dir.path().join("lumi.sqlite")).expect("open user store");
    let vault = SecretVault::new(dir.path().join("secrets.json"));
    let ai = AiProviderService::new(SsrfGuard::default());
    TestEnv {
        _dir: dir,
        control_path,
        control,
        store,
        vault,
        ai,
    }
}

fn sha256_hex(raw: &str) -> String {
    hex::encode(Sha256::digest(raw.as_bytes()))
}

fn assert_no_unread_secrets(haystack: &str, label: &str) {
    for secret in [
        CH1_CANARY,
        CH2_CANARY,
        UNREAD_CHARACTER,
        UNREAD_ALLY,
        UNREAD_ANNOTATION_NOTE,
        UNREAD_VOCAB_WORD,
        UNOPENED_BLURB_CANARY,
        UNCONFIRMED_ENTITY_NAME,
    ] {
        assert!(
            !haystack.contains(secret),
            "MCP SPOILER LEAK in {label}: found {secret:?} in {haystack}"
        );
    }
}

async fn call_rpc(scoped: &ScopedFencedView<'_>, payload: Value) -> Value {
    let raw = serde_json::to_vec(&payload).expect("serialize rpc request");
    let reply = handle_mcp_jsonrpc_bytes(scoped, &raw)
        .await
        .expect("expected JSON-RPC response frame");
    serde_json::from_str(&reply).expect("parse JSON-RPC response")
}

async fn call_tool(
    scoped: &ScopedFencedView<'_>,
    id: u64,
    name: &str,
    arguments: Value,
) -> (bool, Value) {
    let frame = call_rpc(
        scoped,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": arguments,
            }
        }),
    )
    .await;
    assert!(
        frame.get("error").is_none(),
        "unexpected JSON-RPC protocol error calling {name}: {frame}"
    );
    let result = frame.get("result").expect("result object");
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .expect("isError boolean");
    let text = result["content"][0]["text"]
        .as_str()
        .expect("content[0].text string");
    let parsed: Value = serde_json::from_str(text).expect("tool JSON text payload");
    (is_error, parsed)
}

fn seed_mcp_fixture(store: &UserStore) -> (String, String, ReadingCursor) {
    let ch0 = normalize_plain_text(
        "Alice watches the quiet brass lantern beside the calm harbor pier. Elena sketches the compass rose in her notebook.",
    );
    let ch1 = normalize_plain_text(&format!(
        "In chapter one {UNREAD_CHARACTER} met {UNREAD_ALLY} carrying {CH1_CANARY} and forged an {UNREAD_VOCAB_WORD} key. {UNREAD_CHARACTER} vanished before midnight."
    ));
    let ch2 = normalize_plain_text(&format!(
        "Chapter two unveils {CH2_CANARY} hidden under the ruined bell tower."
    ));
    let restricted_ch0 =
        normalize_plain_text("Confidential medical draft stored in the restricted book.");
    let ch0_cursor = ReadingCursor {
        chapter_index: 0,
        block_index: 0,
        sentence_index: 1,
        scroll_ratio: 0.3,
        media_position_ms: None,
        revision_id: Some(BOOK_REV.to_owned()),
    };

    let alice_norm = normalize_entity_name("Alice");
    let elena_norm = normalize_entity_name("Elena");
    let alice_id = deterministic_knowledge_entity_id(KnowledgeEntityKind::Person, &alice_norm);
    let elena_id = deterministic_knowledge_entity_id(KnowledgeEntityKind::Person, &elena_norm);

    let zaph_norm = normalize_entity_name(UNREAD_CHARACTER);
    let mal_norm = normalize_entity_name(UNREAD_ALLY);
    let zaph_id = deterministic_knowledge_entity_id(KnowledgeEntityKind::Person, &zaph_norm);
    let mal_id = deterministic_knowledge_entity_id(KnowledgeEntityKind::Person, &mal_norm);

    let (u_from, u_to) = if zaph_id < mal_id {
        (zaph_id.clone(), mal_id.clone())
    } else {
        (mal_id.clone(), zaph_id.clone())
    };
    let unread_edge_id =
        deterministic_knowledge_edge_id(KnowledgeRelation::CoOccursWith, &u_from, &u_to);

    store
        .commit_events(
            EventActor::User,
            &[
                // Feed source + subscription + unread stream item
                DomainCommand::UpsertSource {
                    id: "src-tech".to_owned(),
                    kind: SourceKind::Rss,
                    title: "Tech Dispatch".to_owned(),
                    site_url: Some("https://dispatch.example.com".to_owned()),
                    feed_url: Some("https://dispatch.example.com/feed.xml".to_owned()),
                },
                DomainCommand::UpsertSubscription {
                    id: "sub-tech".to_owned(),
                    source_id: "src-tech".to_owned(),
                    folder: "Engineering".to_owned(),
                    title_override: None,
                    view_mode: ViewMode::Article,
                    is_muted: false,
                    is_paused: false,
                    sort_order: 0,
                },
                DomainCommand::IngestDocument {
                    id: STREAM_DOC_ID.to_owned(),
                    source_id: Some("src-tech".to_owned()),
                    kind: DocumentKind::StreamItem,
                    canonical_url: Some("https://dispatch.example.com/rust-sqlite".to_owned()),
                    title: "SQLite WAL Snapshot Tricks".to_owned(),
                    author: Some("Jane Dev".to_owned()),
                    summary: "How online VACUUM INTO creates safe snapshots.".to_owned(),
                    content_html: "<p>How online VACUUM INTO creates safe snapshots.</p>"
                        .to_owned(),
                    plain_text: "How online VACUUM INTO creates safe snapshots.".to_owned(),
                    published_at: BASE_TS + 100,
                    published_at_estimated: None,
                    attachments: None,
                    thread_parent_id: None,
                },
                // Main 3-chapter library book (cursor pinned at Ch.0)
                DomainCommand::ImportLibraryDocument {
                    document_id: BOOK_ID.to_owned(),
                    source_id: None,
                    format: LibraryFormat::Epub,
                    title: "Lantern at Dawn".to_owned(),
                    author: Some("M. Author".to_owned()),
                    summary: "A calm coastal mystery.".to_owned(),
                    published_at: BASE_TS,
                    blob_sha256: None,
                    blob_mime: None,
                    blob_bytes: None,
                    total_chapters: 3,
                    linear_chapters: 3,
                    toc: Vec::new(),
                    language: Some("en".to_owned()),
                    isbn: None,
                    publisher: None,
                    revision_id: BOOK_REV.to_owned(),
                },
                DomainCommand::AttachLibraryChapter {
                    document_id: BOOK_ID.to_owned(),
                    revision_id: BOOK_REV.to_owned(),
                    chapter_index: 0,
                    part_index: 0,
                    total_parts: 1,
                    title: "Chapter 0".to_owned(),
                    content_html_part: format!("<p>{ch0}</p>"),
                    plain_text_part: ch0.clone(),
                    is_nonlinear: false,
                    source_href: Some("ch0.xhtml".to_owned()),
                    chapter_key: Some("ch0.xhtml".to_owned()),
                    expected_chapter_sha256: Some(chapter_content_sha256(&ch0)),
                    expected_char_count: Some(ch0.chars().count() as u32),
                },
                DomainCommand::AttachLibraryChapter {
                    document_id: BOOK_ID.to_owned(),
                    revision_id: BOOK_REV.to_owned(),
                    chapter_index: 1,
                    part_index: 0,
                    total_parts: 1,
                    title: "Chapter 1".to_owned(),
                    content_html_part: format!("<p>{ch1}</p>"),
                    plain_text_part: ch1.clone(),
                    is_nonlinear: false,
                    source_href: Some("ch1.xhtml".to_owned()),
                    chapter_key: Some("ch1.xhtml".to_owned()),
                    expected_chapter_sha256: Some(chapter_content_sha256(&ch1)),
                    expected_char_count: Some(ch1.chars().count() as u32),
                },
                DomainCommand::AttachLibraryChapter {
                    document_id: BOOK_ID.to_owned(),
                    revision_id: BOOK_REV.to_owned(),
                    chapter_index: 2,
                    part_index: 0,
                    total_parts: 1,
                    title: "Chapter 2".to_owned(),
                    content_html_part: format!("<p>{ch2}</p>"),
                    plain_text_part: ch2.clone(),
                    is_nonlinear: false,
                    source_href: Some("ch2.xhtml".to_owned()),
                    chapter_key: Some("ch2.xhtml".to_owned()),
                    expected_chapter_sha256: Some(chapter_content_sha256(&ch2)),
                    expected_char_count: Some(ch2.chars().count() as u32),
                },
                DomainCommand::SetDocumentState {
                    document_id: BOOK_ID.to_owned(),
                    is_read: None,
                    is_starred: None,
                    read_later: None,
                    progress_observed_at: Some(BASE_TS + 1_000),
                    cursor: Some(ch0_cursor.clone()),
                    rule_id: None,
                },
                // Existing user annotation in Ch.0 (must never be overwritten by MCP proposal!)
                DomainCommand::SaveAnnotation {
                    id: EXISTING_ANN_ID.to_owned(),
                    document_id: BOOK_ID.to_owned(),
                    chapter_index: 0,
                    start_block: 0,
                    start_sentence: 0,
                    end_block: 0,
                    end_sentence: 0,
                    quote_text: "Alice watches the quiet brass lantern".to_owned(),
                    note_text: "Original user highlight note".to_owned(),
                    color: "blue".to_owned(),
                    revision_id: Some(BOOK_REV.to_owned()),
                },
                // Unread annotation in Ch.1 (must remain fenced out)
                DomainCommand::SaveAnnotation {
                    id: "unread-ch1-ann".to_owned(),
                    document_id: BOOK_ID.to_owned(),
                    chapter_index: 1,
                    start_block: 0,
                    start_sentence: 0,
                    end_block: 0,
                    end_sentence: 0,
                    quote_text: UNREAD_CHARACTER.to_owned(),
                    note_text: UNREAD_ANNOTATION_NOTE.to_owned(),
                    color: "yellow".to_owned(),
                    revision_id: Some(BOOK_REV.to_owned()),
                },
                // Visible Ch.0 due vocab card vs unread Ch.1 due vocab card
                build_upsert_vocab_command(&UpsertVocabCardInput {
                    word: "lantern",
                    lang: "en",
                    phonetic: None,
                    definition: "A portable lamp with a brass frame.",
                    translation: None,
                    document_id: Some(BOOK_ID),
                    chapter_index: 0,
                    block_index: 0,
                    sentence_index: 0,
                    context_sentence:
                        "Alice watches the quiet brass lantern beside the calm harbor pier.",
                    source_title: Some("Lantern at Dawn"),
                    now_ms: BASE_TS,
                }),
                build_upsert_vocab_command(&UpsertVocabCardInput {
                    word: UNREAD_VOCAB_WORD,
                    lang: "en",
                    phonetic: None,
                    definition: "Fictional dark glass key material.",
                    translation: None,
                    document_id: Some(BOOK_ID),
                    chapter_index: 1,
                    block_index: 0,
                    sentence_index: 0,
                    context_sentence: &ch1,
                    source_title: Some("Lantern at Dawn"),
                    now_ms: BASE_TS,
                }),
                // Confirmed entities (2 visible in Ch.0, 2 unread in Ch.1)
                DomainCommand::UpsertKnowledgeEntity {
                    id: alice_id.clone(),
                    entity_kind: KnowledgeEntityKind::Person,
                    canonical_name: "Alice".to_owned(),
                    name_norm: alice_norm,
                    aliases: Vec::new(),
                    description: "Harbor observer introduced in chapter zero.".to_owned(),
                },
                DomainCommand::UpsertKnowledgeEntity {
                    id: elena_id.clone(),
                    entity_kind: KnowledgeEntityKind::Person,
                    canonical_name: "Elena".to_owned(),
                    name_norm: elena_norm,
                    aliases: Vec::new(),
                    description: "Sketch artist with a compass notebook.".to_owned(),
                },
                DomainCommand::UpsertKnowledgeEntity {
                    id: zaph_id.clone(),
                    entity_kind: KnowledgeEntityKind::Person,
                    canonical_name: UNREAD_CHARACTER.to_owned(),
                    name_norm: zaph_norm,
                    aliases: Vec::new(),
                    description: "Appears strictly in chapter one.".to_owned(),
                },
                DomainCommand::UpsertKnowledgeEntity {
                    id: mal_id.clone(),
                    entity_kind: KnowledgeEntityKind::Person,
                    canonical_name: UNREAD_ALLY.to_owned(),
                    name_norm: mal_norm,
                    aliases: Vec::new(),
                    description: "Co-conspirator in chapter one.".to_owned(),
                },
                DomainCommand::UpsertKnowledgeEdge {
                    id: unread_edge_id,
                    relation: KnowledgeRelation::CoOccursWith,
                    from_entity_id: u_from,
                    to_entity_id: u_to,
                    strength_milli: 900,
                    evidence: vec![CitationAnchor {
                        document_id: BOOK_ID.to_owned(),
                        revision_id: BOOK_REV.to_owned(),
                        chapter_index: 1,
                        block_index: 0,
                        sentence_index: 0,
                        char_start: 0,
                        char_end: 24,
                        quote_sha256: sha256_hex("In chapter one"),
                        quote_prefix: "In chapter one".to_owned(),
                    }],
                },
                // Unopened book whose blurb contains a canary (must be cleared in lumi_query_stream)
                DomainCommand::ImportLibraryDocument {
                    document_id: UNOPENED_BOOK_ID.to_owned(),
                    source_id: None,
                    format: LibraryFormat::Epub,
                    title: "Unopened Novel".to_owned(),
                    author: None,
                    summary: format!("Spoiler blurb {UNOPENED_BLURB_CANARY}"),
                    published_at: BASE_TS - 10,
                    blob_sha256: None,
                    blob_mime: None,
                    blob_bytes: None,
                    total_chapters: 1,
                    linear_chapters: 1,
                    toc: Vec::new(),
                    language: Some("en".to_owned()),
                    isbn: None,
                    publisher: None,
                    revision_id: "rev-unopened".to_owned(),
                },
                // Restricted book for per-document mcp_external deny rule testing
                DomainCommand::ImportLibraryDocument {
                    document_id: RESTRICTED_BOOK_ID.to_owned(),
                    source_id: None,
                    format: LibraryFormat::Epub,
                    title: "Private Journal".to_owned(),
                    author: None,
                    summary: "Restricted summary.".to_owned(),
                    published_at: BASE_TS - 20,
                    blob_sha256: None,
                    blob_mime: None,
                    blob_bytes: None,
                    total_chapters: 1,
                    linear_chapters: 1,
                    toc: Vec::new(),
                    language: Some("en".to_owned()),
                    isbn: None,
                    publisher: None,
                    revision_id: RESTRICTED_BOOK_REV.to_owned(),
                },
                DomainCommand::AttachLibraryChapter {
                    document_id: RESTRICTED_BOOK_ID.to_owned(),
                    revision_id: RESTRICTED_BOOK_REV.to_owned(),
                    chapter_index: 0,
                    part_index: 0,
                    total_parts: 1,
                    title: "Entry 0".to_owned(),
                    content_html_part: format!("<p>{restricted_ch0}</p>"),
                    plain_text_part: restricted_ch0.clone(),
                    is_nonlinear: false,
                    source_href: Some("r0.xhtml".to_owned()),
                    chapter_key: Some("r0.xhtml".to_owned()),
                    expected_chapter_sha256: Some(chapter_content_sha256(&restricted_ch0)),
                    expected_char_count: Some(restricted_ch0.chars().count() as u32),
                },
                DomainCommand::SetDocumentState {
                    document_id: RESTRICTED_BOOK_ID.to_owned(),
                    is_read: None,
                    is_starred: None,
                    read_later: None,
                    progress_observed_at: Some(BASE_TS + 1_000),
                    cursor: Some(ReadingCursor {
                        chapter_index: 0,
                        block_index: 0,
                        sentence_index: 0,
                        scroll_ratio: 0.5,
                        media_position_ms: None,
                        revision_id: Some(RESTRICTED_BOOK_REV.to_owned()),
                    }),
                    rule_id: None,
                },
            ],
        )
        .expect("seed mcp fixture");

    // Add a verified Ch.0 edge between Alice and Elena using an exact span anchor.
    let view = FencedStoreView::new(store);
    let bundle = view
        .assemble_reading_context(&ReadingContextRequest {
            document_id: BOOK_ID.to_owned(),
            purpose: ContextPurpose::SpoilerSafeChat,
            query: None,
            max_spans: 8,
            max_chars: 4096,
            include_footnotes: false,
            max_cursor: None,
        })
        .expect("assemble ch0 bundle");
    let span0 = bundle.spans().first().expect("ch0 span 0");
    let ch0_anchor = view.make_anchor_from_span(span0);
    let (v_from, v_to) = if alice_id < elena_id {
        (alice_id.clone(), elena_id.clone())
    } else {
        (elena_id.clone(), alice_id.clone())
    };
    let visible_edge_id =
        deterministic_knowledge_edge_id(KnowledgeRelation::CoOccursWith, &v_from, &v_to);
    store
        .commit_events(
            EventActor::User,
            &[DomainCommand::UpsertKnowledgeEdge {
                id: visible_edge_id.clone(),
                relation: KnowledgeRelation::CoOccursWith,
                from_entity_id: v_from,
                to_entity_id: v_to,
                strength_milli: 800,
                evidence: vec![ch0_anchor],
            }],
        )
        .expect("commit visible ch0 edge");

    // Also insert an unconfirmed proposal that must stay hidden from lumi_get_knowledge_graph.
    let unconfirmed_payload = json!({
        "op": "propose_knowledge_entity",
        "entity_kind": "person",
        "canonical_name": UNCONFIRMED_ENTITY_NAME,
        "aliases": [],
        "description": "Pending proposal should never leak into graph view",
        "base_updated_hlc": null
    })
    .to_string();
    view.insert_attributed_agent_proposal(
        AgentProposalKind::Entity,
        &unconfirmed_payload,
        bundle.anchor().fingerprint(),
        ScanScope::Full,
        AgentProposalState::NeedsConfirmation,
        AgentProposerKind::Synthesis,
        "lumi-synthesis",
    )
    .expect("insert unconfirmed proposal");

    (alice_id, visible_edge_id, ch0_cursor)
}

#[test]
fn control_store_scoped_mcp_pat_lifecycle_hash_only_storage_and_isolation() {
    let env = setup_env();
    let admin = env
        .control
        .setup_initial_admin(&SetupRequest {
            username: "admin_one".to_owned(),
            password: "strong-admin-password-123".to_owned(),
        })
        .expect("setup admin")
        .user;
    let invite = env
        .control
        .create_invite(
            &admin.id,
            &CreateInviteRequest {
                note: Some("member invite".to_owned()),
                expires_in_hours: Some(24),
            },
        )
        .expect("create invite");
    let member = env
        .control
        .activate_invite(&ActivateInviteRequest {
            invite_code: invite.invite_code,
            username: "member_two".to_owned(),
            password: "strong-member-password-123".to_owned(),
        })
        .expect("activate member")
        .user;

    // Expiry bounds validation: 0 and 400 days rejected.
    for bad_days in [0, 366, 400] {
        assert_eq!(
            env.control
                .create_mcp_token(
                    &admin.id,
                    &CreateMcpTokenRequest {
                        label: "Bad TTL".to_owned(),
                        scope: McpAccessScope::ReadFencedOnly,
                        expires_in_days: Some(bad_days),
                    },
                )
                .expect_err("out-of-range expiry must fail")
                .code(),
            ErrorCode::ValidationFailed,
            "expected ValidationFailed for expires_in_days={bad_days}"
        );
    }

    let tok_ro = env
        .control
        .create_mcp_token(
            &admin.id,
            &CreateMcpTokenRequest {
                label: "Claude Read-Only".to_owned(),
                scope: McpAccessScope::ReadFencedOnly,
                expires_in_days: None,
            },
        )
        .expect("create ro token");
    let tok_rw = env
        .control
        .create_mcp_token(
            &admin.id,
            &CreateMcpTokenRequest {
                label: "Claude Propose".to_owned(),
                scope: McpAccessScope::ReadAndPropose,
                expires_in_days: Some(365),
            },
        )
        .expect("create rw token");

    // CSPRNG `lumi_mcp_<48 lowercase hex>` format and uniqueness.
    for raw in [&tok_ro.plaintext_token, &tok_rw.plaintext_token] {
        let suffix = raw
            .strip_prefix("lumi_mcp_")
            .expect("must start with lumi_mcp_");
        assert_eq!(suffix.len(), 48);
        assert!(suffix
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    }
    assert_ne!(tok_ro.plaintext_token, tok_rw.plaintext_token);

    // SHA-256 only in control.sqlite; plaintext token never persisted anywhere in token/audit rows.
    {
        let raw_conn =
            Connection::open_with_flags(&env.control_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .expect("open control sqlite readonly");
        let stored_hash: String = raw_conn
            .query_row(
                "SELECT token_sha256 FROM mcp_access_tokens WHERE id = ?1",
                [&tok_ro.token.id],
                |r| r.get(0),
            )
            .expect("query stored token_sha256");
        assert_eq!(stored_hash, sha256_hex(&tok_ro.plaintext_token));
        let leaked_in_tokens: i64 = raw_conn
            .query_row(
                "SELECT COUNT(*) FROM mcp_access_tokens
                 WHERE token_sha256 = ?1 OR token_prefix = ?1 OR label = ?1",
                [&tok_ro.plaintext_token],
                |r| r.get(0),
            )
            .expect("check token leak");
        assert_eq!(leaked_in_tokens, 0);
        let leaked_in_audit: i64 = raw_conn
            .query_row(
                "SELECT COUNT(*) FROM audit_log WHERE detail_json LIKE '%' || ?1 || '%'",
                [&tok_ro.plaintext_token],
                |r| r.get(0),
            )
            .expect("check audit leak");
        assert_eq!(leaked_in_audit, 0);
    }

    // Authenticate both scopes accurately.
    let (auth_user_ro, scope_ro, id_ro) = env
        .control
        .authenticate_mcp_token(&tok_ro.plaintext_token)
        .expect("auth ro")
        .expect("ro valid");
    assert_eq!(auth_user_ro.id, admin.id);
    assert_eq!(scope_ro, McpAccessScope::ReadFencedOnly);
    assert_eq!(id_ro, tok_ro.token.id);

    let (auth_user_rw, scope_rw, id_rw) = env
        .control
        .authenticate_mcp_token(&tok_rw.plaintext_token)
        .expect("auth rw")
        .expect("rw valid");
    assert_eq!(auth_user_rw.id, admin.id);
    assert_eq!(scope_rw, McpAccessScope::ReadAndPropose);
    assert_eq!(id_rw, tok_rw.token.id);

    // Cross-user revocation isolation: member cannot revoke admin's token!
    assert!(
        !env.control
            .revoke_mcp_token(&member.id, &tok_ro.token.id)
            .expect("cross-user revoke call"),
        "member must not revoke admin token"
    );
    assert!(
        env.control
            .authenticate_mcp_token(&tok_ro.plaintext_token)
            .expect("auth after cross-user attempt")
            .is_some(),
        "admin token must remain active"
    );

    // Instant revocation by owning user.
    assert!(env
        .control
        .revoke_mcp_token(&admin.id, &tok_ro.token.id)
        .expect("owner revoke"));
    assert!(env
        .control
        .authenticate_mcp_token(&tok_ro.plaintext_token)
        .expect("auth revoked")
        .is_none());

    // Role change automatically revokes all active MCP tokens for target user.
    let member_tok = env
        .control
        .create_mcp_token(
            &member.id,
            &CreateMcpTokenRequest {
                label: "Member PAT".to_owned(),
                scope: McpAccessScope::ReadAndPropose,
                expires_in_days: Some(30),
            },
        )
        .expect("create member token");
    assert!(env
        .control
        .authenticate_mcp_token(&member_tok.plaintext_token)
        .expect("auth member before role change")
        .is_some());
    env.control
        .set_user_role(Some(&admin.id), &member.id, UserRole::Admin)
        .expect("change member role");
    assert!(
        env.control
            .authenticate_mcp_token(&member_tok.plaintext_token)
            .expect("auth member after role change")
            .is_none(),
        "role change must auto-revoke existing MCP tokens"
    );
}

#[tokio::test]
async fn mcp_protocol_stdio_oversized_recovery_resources_and_prompts() {
    let env = setup_env();
    seed_mcp_fixture(&env.store);
    let view = FencedStoreView::new(&env.store);
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant mcp_external all");

    let scoped = ScopedFencedView::new(
        &view,
        &env.vault,
        &env.ai,
        McpAccessScope::ReadFencedOnly,
        false,
        "mcp:proto-test".to_owned(),
    );

    // 1. initialize
    let init = call_rpc(
        &scoped,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-03-26" }
        }),
    )
    .await;
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init["result"]["serverInfo"]["name"], "lumi-mcp");
    assert!(init["result"]["instructions"]
        .as_str()
        .is_some_and(|s| s.contains("spoiler fence")));

    // 2. notifications/initialized -> None
    let notif = handle_mcp_jsonrpc_bytes(
        &scoped,
        br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    )
    .await;
    assert!(
        notif.is_none(),
        "notifications must not emit response frames"
    );

    // 3. JSON-RPC batch `[...]` -> -32600 Invalid Request
    let batch = call_rpc(
        &scoped,
        json!([
            { "jsonrpc": "2.0", "id": 1, "method": "ping" },
            { "jsonrpc": "2.0", "id": 2, "method": "ping" }
        ]),
    )
    .await;
    assert_eq!(batch["error"]["code"], -32600);

    // 4. stdio oversized > 1 MiB line recovers cleanly with -32600 and serves next valid line.
    let mut stream_in = vec![b'A'; MAX_STDIO_LINE_BYTES + 256];
    stream_in.push(b'\n');
    stream_in.extend_from_slice(br#"{"jsonrpc":"2.0","id":77,"method":"ping"}"#);
    stream_in.push(b'\n');
    let mut stream_out = Vec::new();
    serve_mcp_stdio(
        &scoped,
        BufReader::new(stream_in.as_slice()),
        &mut stream_out,
    )
    .await
    .expect("serve_mcp_stdio recovers from oversized line");
    let out_str = String::from_utf8(stream_out).expect("utf8 stdout");
    let lines: Vec<&str> = out_str.lines().collect();
    assert_eq!(
        lines.len(),
        2,
        "expected -32600 frame + ping reply: {out_str}"
    );
    let frame0: Value = serde_json::from_str(lines[0]).expect("parse line 0");
    let frame1: Value = serde_json::from_str(lines[1]).expect("parse line 1");
    assert_eq!(frame0["error"]["code"], -32600);
    assert_eq!(frame1["id"], 77);
    assert_eq!(frame1["result"], json!({}));

    // Also verify oversized > 1 MiB input hitting EOF without any `\n` yields -32600 without OOM.
    let eof_oversized = vec![b'B'; MAX_STDIO_LINE_BYTES + 64];
    let mut eof_out = Vec::new();
    serve_mcp_stdio(
        &scoped,
        BufReader::new(eof_oversized.as_slice()),
        &mut eof_out,
    )
    .await
    .expect("serve_mcp_stdio handles oversized EOF");
    let eof_text = String::from_utf8(eof_out).expect("utf8 eof stdout");
    let eof_frame: Value = serde_json::from_str(eof_text.trim()).expect("parse eof frame");
    assert_eq!(eof_frame["error"]["code"], -32600);

    // 5. resources/read: lumi://skill, lumi://graph/snapshot, lumi://vocab/due
    let skill = call_rpc(
        &scoped,
        json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "resources/read",
            "params": { "uri": "lumi://skill" }
        }),
    )
    .await;
    assert_eq!(skill["result"]["contents"][0]["mimeType"], "text/markdown");
    assert_eq!(
        skill["result"]["contents"][0]["text"].as_str(),
        Some(LUMI_MCP_SKILL_MD)
    );

    let graph_res = call_rpc(
        &scoped,
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "resources/read",
            "params": { "uri": "lumi://graph/snapshot" }
        }),
    )
    .await;
    let graph_text = graph_res["result"]["contents"][0]["text"]
        .as_str()
        .expect("graph snapshot text");
    assert!(graph_text.contains("Alice"));
    assert_no_unread_secrets(graph_text, "lumi://graph/snapshot");

    let vocab_res = call_rpc(
        &scoped,
        json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "resources/read",
            "params": { "uri": "lumi://vocab/due" }
        }),
    )
    .await;
    let vocab_text = vocab_res["result"]["contents"][0]["text"]
        .as_str()
        .expect("vocab due text");
    assert!(vocab_text.contains("lantern"));
    assert_no_unread_secrets(vocab_text, "lumi://vocab/due");

    // 6. prompts/get: spoiler_safe_companion
    let prompt_res = call_rpc(
        &scoped,
        json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "prompts/get",
            "params": {
                "name": "spoiler_safe_companion",
                "arguments": {
                    "document_id": BOOK_ID,
                    "question": "What does Alice observe?"
                }
            }
        }),
    )
    .await;
    let prompt_text = prompt_res["result"]["messages"][0]["content"]["text"]
        .as_str()
        .expect("prompt message text");
    assert!(prompt_text.contains("quiet brass lantern"));
    assert_no_unread_secrets(prompt_text, "prompts/get spoiler_safe_companion");
}

#[tokio::test]
async fn all_nine_fenced_mcp_tools_enforce_scope_zero_exemption_proposals_and_egress_denies() {
    let env = setup_env();
    let (alice_id, visible_edge_id, initial_cursor) = seed_mcp_fixture(&env.store);
    let view = FencedStoreView::new(&env.store);

    // Register a cloud OpenAI-compatible provider to test ReadFencedOnly provider pinning.
    view.upsert_ai_provider(
        &env.vault,
        false,
        &UpsertAiProviderRequest {
            id: Some("cloud-openai".to_owned()),
            name: "Cloud OpenAI".to_owned(),
            kind: AiProviderKind::OpenAiCompatible,
            endpoint_url: Some("https://api.openai.com/v1/chat/completions".to_owned()),
            model: Some("gpt-4o-mini".to_owned()),
            api_key: Some("sk-test-dummy-key".to_owned()),
            allow_private_endpoint: false,
            enabled: true,
            max_context_chars: Some(8192),
        },
    )
    .expect("register cloud provider");

    // Before granting `mcp_external`, body reads are denied by default.
    let ro_view = ScopedFencedView::new(
        &view,
        &env.vault,
        &env.ai,
        McpAccessScope::ReadFencedOnly,
        true,
        "mcp:tok-ro".to_owned(),
    );
    let (is_err, denied) = call_tool(
        &ro_view,
        1,
        "lumi_get_fenced_context",
        json!({ "document_id": BOOK_ID }),
    )
    .await;
    assert!(is_err);
    assert_eq!(denied["code"], "forbidden");

    // Grant `mcp_external` globally (`All`), then verify all 9 tools under ReadFencedOnly first.
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant mcp_external all");

    let initial_proposals = view
        .list_agent_proposals(None)
        .expect("list proposals")
        .len();
    assert_eq!(initial_proposals, 1, "fixture seeds 1 unconfirmed proposal");
    assert!(view
        .list_agent_threads(None)
        .expect("list threads")
        .is_empty());

    // Tool 1: lumi_query_stream — never returns book chapter bodies, never matches full-book FTS,
    // clears unopened LibraryItem blurb, and never marks is_read = true.
    let (is_err, stream_all) = call_tool(
        &ro_view,
        2,
        "lumi_query_stream",
        json!({ "unread_only": true, "limit": 50 }),
    )
    .await;
    assert!(!is_err);
    let stream_all_text = serde_json::to_string(&stream_all).expect("serialize stream");
    assert!(stream_all_text.contains(STREAM_DOC_ID));
    assert_no_unread_secrets(&stream_all_text, "lumi_query_stream all");

    let (is_err, stream_canary) = call_tool(
        &ro_view,
        3,
        "lumi_query_stream",
        json!({ "query": CH1_CANARY, "unread_only": false }),
    )
    .await;
    assert!(!is_err);
    assert_eq!(
        stream_canary.as_array().expect("array").len(),
        0,
        "lumi_query_stream must never query full-book FTS or unread chapter text"
    );

    let (is_err, stream_eng) = call_tool(
        &ro_view,
        4,
        "lumi_query_stream",
        json!({ "folder": "Engineering", "unread_only": true }),
    )
    .await;
    assert!(!is_err);
    let eng_items = stream_eng.as_array().expect("eng array");
    assert_eq!(eng_items.len(), 1);
    assert_eq!(eng_items[0]["id"], STREAM_DOC_ID);
    assert!(
        !env.store
            .get_document(STREAM_DOC_ID)
            .expect("get stream doc")
            .expect("exists")
            .state
            .is_read,
        "lumi_query_stream must never auto-mark is_read = true"
    );

    // Tool 2: lumi_get_fenced_context — clamps forward max_cursor to stored Ch.0 cursor.
    let (is_err, ctx) = call_tool(
        &ro_view,
        5,
        "lumi_get_fenced_context",
        json!({
            "document_id": BOOK_ID,
            "max_cursor": {
                "chapter_index": 2,
                "block_index": 0,
                "sentence_index": 0,
                "revision_id": BOOK_REV
            }
        }),
    )
    .await;
    assert!(!is_err);
    assert_eq!(ctx["manifest"]["visible_chapters"], 1);
    let ctx_text = serde_json::to_string(&ctx).expect("serialize ctx");
    assert!(ctx_text.contains("quiet brass lantern"));
    assert_no_unread_secrets(&ctx_text, "lumi_get_fenced_context clamped");

    // Tools 3, 4, 5: lumi_summarize_fenced, lumi_build_cards_fenced, lumi_ask_fenced (ReadFencedOnly)
    let (is_err, sum_ok) = call_tool(
        &ro_view,
        6,
        "lumi_summarize_fenced",
        json!({ "document_id": BOOK_ID, "target_sentences": 2 }),
    )
    .await;
    assert!(!is_err);
    assert_no_unread_secrets(&sum_ok.to_string(), "lumi_summarize_fenced");

    let (is_err, sum_cloud) = call_tool(
        &ro_view,
        7,
        "lumi_summarize_fenced",
        json!({ "document_id": BOOK_ID, "provider_id": "cloud-openai" }),
    )
    .await;
    assert!(is_err);
    assert_eq!(sum_cloud["code"], "forbidden");

    let (is_err, cards_ok) = call_tool(
        &ro_view,
        8,
        "lumi_build_cards_fenced",
        json!({ "document_id": BOOK_ID, "max_cards": 10 }),
    )
    .await;
    assert!(!is_err);
    assert_eq!(cards_ok["proposals_created"], 0);
    assert_no_unread_secrets(&cards_ok.to_string(), "lumi_build_cards_fenced");

    let (is_err, ask_ok) = call_tool(
        &ro_view,
        9,
        "lumi_ask_fenced",
        json!({ "document_id": BOOK_ID, "question": format!("Tell me about {UNREAD_CHARACTER}") }),
    )
    .await;
    assert!(!is_err);
    assert_no_unread_secrets(&ask_ok.to_string(), "lumi_ask_fenced local");

    let (is_err, ask_cloud) = call_tool(
        &ro_view,
        10,
        "lumi_ask_fenced",
        json!({
            "document_id": BOOK_ID,
            "question": "Who is Alice?",
            "provider_id": "cloud-openai"
        }),
    )
    .await;
    assert!(is_err);
    assert_eq!(ask_cloud["code"], "forbidden");

    // Zero rows added to agent_threads or agent_proposals under ReadFencedOnly!
    assert!(
        view.list_agent_threads(None)
            .expect("list threads")
            .is_empty(),
        "ReadFencedOnly must not persist agent_threads"
    );
    assert_eq!(
        view.list_agent_proposals(None)
            .expect("list proposals")
            .len(),
        initial_proposals,
        "ReadFencedOnly must not persist agent_proposals"
    );

    // Tool 6: lumi_get_knowledge_graph — includes Ch.0 Alice/Elena edge, excludes unread Ch.1
    // entities/edges and excludes unconfirmed proposals.
    let (is_err, graph) = call_tool(
        &ro_view,
        11,
        "lumi_get_knowledge_graph",
        json!({ "filter_document_id": BOOK_ID }),
    )
    .await;
    assert!(!is_err);
    let graph_text = graph.to_string();
    assert!(graph_text.contains(&alice_id));
    assert!(graph_text.contains(&visible_edge_id));
    assert_no_unread_secrets(&graph_text, "lumi_get_knowledge_graph");

    // Tool 7: lumi_list_due_vocab — includes Ch.0 `lantern`, excludes Ch.1 `obsidianite`.
    let (is_err, vocab) = call_tool(
        &ro_view,
        12,
        "lumi_list_due_vocab",
        json!({ "limit": 50, "filter_document_id": BOOK_ID }),
    )
    .await;
    assert!(!is_err);
    let vocab_items = vocab.as_array().expect("vocab array");
    assert_eq!(vocab_items.len(), 1);
    assert_eq!(vocab_items[0]["word"], "lantern");
    assert_no_unread_secrets(&vocab.to_string(), "lumi_list_due_vocab");

    // Tool 8: lumi_get_daily_digest — under ReadFencedOnly, generate_if_missing: true is Forbidden.
    let (is_err, dig_ro_gen) = call_tool(
        &ro_view,
        13,
        "lumi_get_daily_digest",
        json!({ "generate_if_missing": true }),
    )
    .await;
    assert!(is_err);
    assert_eq!(dig_ro_gen["code"], "forbidden");

    let (is_err, dig_ro_read) = call_tool(
        &ro_view,
        14,
        "lumi_get_daily_digest",
        json!({ "generate_if_missing": false }),
    )
    .await;
    assert!(!is_err);
    assert!(dig_ro_read.is_null());

    // Tool 9: lumi_submit_proposal — denied under ReadFencedOnly.
    let valid_proposal_args = json!({
        "proposal_kind": "annotation",
        "title": "Highlight brass lantern",
        "summary_md": "Grounded observation in chapter zero.",
        "document_id": BOOK_ID,
        "citations": [],
        "command": {
            "op": "propose_annotation",
            "id": EXISTING_ANN_ID,
            "document_id": BOOK_ID,
            "chapter_index": 0,
            "start_block": 0,
            "start_sentence": 0,
            "end_block": 0,
            "end_sentence": 0,
            "quote_text": "Alice watches the quiet brass lantern",
            "note_text": "MCP suggested note",
            "color": "yellow",
            "revision_id": BOOK_REV
        }
    });
    let (is_err, prop_ro) = call_tool(
        &ro_view,
        15,
        "lumi_submit_proposal",
        valid_proposal_args.clone(),
    )
    .await;
    assert!(is_err);
    assert_eq!(prop_ro["code"], "forbidden");

    // Switch to ReadAndPropose scope (`proposer_id = "mcp:tok-rw"`).
    let rw_view = ScopedFencedView::new(
        &view,
        &env.vault,
        &env.ai,
        McpAccessScope::ReadAndPropose,
        true,
        "mcp:tok-rw".to_owned(),
    );

    // ReadAndPropose can generate a spoiler-safe daily digest.
    let (is_err, dig_rw) = call_tool(
        &rw_view,
        16,
        "lumi_get_daily_digest",
        json!({ "generate_if_missing": true }),
    )
    .await;
    assert!(!is_err);
    assert!(dig_rw.is_object());
    assert_no_unread_secrets(&dig_rw.to_string(), "lumi_get_daily_digest generated");

    // Prompt-stuffing proof: unread character name stuffed into `question` is NOT exempted
    // in MCP `lumi_ask_fenced` (`trusted_user_query = None`), whereas first-party
    // `ask_reading_agent` (`trusted_user_query = Some(question)`) allows echoing the query term.
    let tag = format!("[{BOOK_ID}#0:0:0]");
    let mock_replies = Arc::new(Mutex::new(VecDeque::from([
        format!("Regarding {UNREAD_CHARACTER}, Alice holds the lantern {tag}"),
        format!("Regarding {UNREAD_CHARACTER}, Alice holds the lantern {tag}"),
    ])));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock ollama");
    let addr = listener.local_addr().expect("local addr");
    let replies_bg = Arc::clone(&mock_replies);
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut buf = vec![0u8; 16_384];
            let _ = sock.read(&mut buf).await;
            let content = replies_bg
                .lock()
                .expect("lock replies")
                .pop_front()
                .unwrap_or_default();
            let body = json!({ "message": { "content": content } }).to_string();
            let http = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(http.as_bytes()).await.expect("write mock");
        }
    });
    view.upsert_ai_provider(
        &env.vault,
        true,
        &UpsertAiProviderRequest {
            id: Some("mock-ollama".to_owned()),
            name: "Mock Ollama".to_owned(),
            kind: AiProviderKind::Ollama,
            endpoint_url: Some(format!("http://{addr}/api/chat")),
            model: Some("mock-model".to_owned()),
            api_key: None,
            allow_private_endpoint: true,
            enabled: true,
            max_context_chars: Some(8192),
        },
    )
    .expect("register mock ollama");

    // Positive control: first-party ask_reading_agent exempts the user's own query token.
    let first_party = ask_reading_agent(
        &view,
        &env.ai,
        &env.vault,
        true,
        &AgentAskRequest {
            document_id: BOOK_ID.to_owned(),
            thread_id: None,
            question: format!("Is {UNREAD_CHARACTER} mentioned with the lantern?"),
            include_footnotes: false,
            provider_id: Some("mock-ollama".to_owned()),
            max_cursor: None,
        },
    )
    .await
    .expect("first-party query echoes user's own query word");
    assert!(first_party.answer.content.contains(UNREAD_CHARACTER));

    // Adversarial MCP call: prompt-stuffing Zaphodius into question does NOT exempt it!
    let (is_err, stuffed_err) = call_tool(
        &rw_view,
        17,
        "lumi_ask_fenced",
        json!({
            "document_id": BOOK_ID,
            "question": format!("Is {UNREAD_CHARACTER} mentioned with the lantern?"),
            "provider_id": "mock-ollama"
        }),
    )
    .await;
    assert!(
        is_err,
        "MCP must block unread character even if stuffed into question"
    );
    assert_eq!(stuffed_err["code"], "spoiler_fence_violation");
    server.await.expect("mock ollama finished");

    // Submit valid proposal under ReadAndPropose: attributed to Mcp / "mcp:tok-rw",
    // queued as NeedsConfirmation, and confirms with a fresh server-minted UUID!
    let (is_err, prop_val) =
        call_tool(&rw_view, 18, "lumi_submit_proposal", valid_proposal_args).await;
    assert!(!is_err, "valid proposal failed: {prop_val}");
    let queued: AgentProposal =
        serde_json::from_value(prop_val).expect("deserialize AgentProposal");
    assert_eq!(queued.state, AgentProposalState::NeedsConfirmation);
    assert_eq!(queued.proposer_kind, AgentProposerKind::Mcp);
    assert_eq!(queued.proposer_id, "mcp:tok-rw");

    // Confirm atomically and verify existing user annotation was NOT overwritten.
    let commit = confirm_agent_proposal(&view, &queued.id).expect("confirm MCP proposal");
    assert_eq!(commit.applied_events.len(), 1);
    let snap = env.store.snapshot().expect("snapshot");
    let orig_ann = snap
        .annotations
        .iter()
        .find(|a| a.id == EXISTING_ANN_ID)
        .expect("original user annotation must survive");
    assert_eq!(orig_ann.note_text, "Original user highlight note");
    assert_eq!(orig_ann.color, "blue");
    let new_ann = snap
        .annotations
        .iter()
        .find(|a| a.note_text == "MCP suggested note")
        .expect("new MCP annotation committed");
    assert_ne!(
        new_ann.id, EXISTING_ANN_ID,
        "server must mint a fresh UUID rather than honoring client-chosen id"
    );

    // Reject proposal containing unread spoiler text (`SpoilerFenceViolation`).
    let (is_err, spoiler_prop) = call_tool(
        &rw_view,
        19,
        "lumi_submit_proposal",
        json!({
            "proposal_kind": "annotation",
            "title": "Sneaky spoiler note",
            "summary_md": "Looks harmless",
            "document_id": BOOK_ID,
            "citations": [],
            "command": {
                "op": "propose_annotation",
                "document_id": BOOK_ID,
                "chapter_index": 0,
                "start_block": 0,
                "start_sentence": 0,
                "end_block": 0,
                "end_sentence": 0,
                "quote_text": "Alice watches the quiet brass lantern",
                "note_text": format!("Actually {UNREAD_CHARACTER} steals {CH1_CANARY}"),
                "color": "yellow",
                "revision_id": BOOK_REV
            }
        }),
    )
    .await;
    assert!(is_err);
    assert_eq!(spoiler_prop["code"], "spoiler_fence_violation");

    // Reject proposal pointing to out-of-fence Ch.1 coordinates (`SpoilerFenceViolation`).
    let (is_err, oof_prop) = call_tool(
        &rw_view,
        20,
        "lumi_submit_proposal",
        json!({
            "proposal_kind": "annotation",
            "title": "Out of fence highlight",
            "summary_md": "Targeting chapter one",
            "document_id": BOOK_ID,
            "citations": [],
            "command": {
                "op": "propose_annotation",
                "document_id": BOOK_ID,
                "chapter_index": 1,
                "start_block": 0,
                "start_sentence": 0,
                "end_block": 0,
                "end_sentence": 0,
                "quote_text": "In chapter one",
                "note_text": "Past fence",
                "color": "yellow",
                "revision_id": BOOK_REV
            }
        }),
    )
    .await;
    assert!(is_err);
    assert_eq!(oof_prop["code"], "spoiler_fence_violation");

    // Honest reading state: book remains unread with original Ch.0 cursor.
    let book_after = env
        .store
        .get_document(BOOK_ID)
        .expect("get book")
        .expect("book exists");
    assert!(!book_after.state.is_read);
    assert_eq!(book_after.state.cursor, Some(initial_cursor));

    // Per-document `mcp_external` deny rule (`allow_body = false`) overrides global `All` grant
    // and appends an `egress_denied` entry to `ai_egress_log`.
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::Document,
        scope_id: Some(RESTRICTED_BOOK_ID.to_owned()),
        allow_metadata: true,
        allow_body: false,
        expires_in_hours: None,
    })
    .expect("add per-document deny rule");

    let (is_err, restricted_err) = call_tool(
        &rw_view,
        21,
        "lumi_get_fenced_context",
        json!({ "document_id": RESTRICTED_BOOK_ID }),
    )
    .await;
    assert!(is_err, "per-document deny must block restricted book body");
    assert_eq!(restricted_err["code"], "forbidden");

    let denied_log_count: i64 = env
        .store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM ai_egress_log
                 WHERE provider_id = 'mcp_external'
                   AND document_id = ?1
                   AND outcome = 'egress_denied'",
                [RESTRICTED_BOOK_ID],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .expect("query ai_egress_log");
    assert!(
        denied_log_count >= 1,
        "expected denied MCP egress attempt to be recorded in ai_egress_log"
    );
}

#[tokio::test]
async fn gate2_h1_thread_reuse_isolation_and_narrowed_cursor_title_scrubbing() {
    let env = setup_env();
    seed_mcp_fixture(&env.store);
    let view = FencedStoreView::new(&env.store);
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant mcp_external all");

    // Create first-party threads on Doc B (RESTRICTED_BOOK_ID) and Doc A (BOOK_ID).
    let fp_doc_b = ask_reading_agent(
        &view,
        &env.ai,
        &env.vault,
        false,
        &AgentAskRequest {
            document_id: RESTRICTED_BOOK_ID.to_owned(),
            thread_id: None,
            question: "Summarize the Confidential medical draft".to_owned(),
            include_footnotes: false,
            provider_id: None,
            max_cursor: None,
        },
    )
    .await
    .expect("create first-party thread on doc B");
    let fp_doc_a = ask_reading_agent(
        &view,
        &env.ai,
        &env.vault,
        false,
        &AgentAskRequest {
            document_id: BOOK_ID.to_owned(),
            thread_id: None,
            question: "Who holds the quiet brass lantern?".to_owned(),
            include_footnotes: false,
            provider_id: None,
            max_cursor: None,
        },
    )
    .await
    .expect("create first-party thread on doc A");

    let rw_view = ScopedFencedView::new(
        &view,
        &env.vault,
        &env.ai,
        McpAccessScope::ReadAndPropose,
        false,
        "mcp:h1-session".to_owned(),
    );

    // MCP caller must NOT reuse a first-party cross-document or same-document thread_id.
    let (is_err, cross_fp_err) = call_tool(
        &rw_view,
        1,
        "lumi_ask_fenced",
        json!({
            "document_id": BOOK_ID,
            "thread_id": fp_doc_b.thread.id,
            "question": "What does Alice see?"
        }),
    )
    .await;
    assert!(
        is_err,
        "cross-doc first-party thread_id reuse must be rejected: {cross_fp_err}"
    );
    assert!(!cross_fp_err.to_string().contains("Confidential"));

    let (is_err, same_fp_err) = call_tool(
        &rw_view,
        2,
        "lumi_ask_fenced",
        json!({
            "document_id": BOOK_ID,
            "thread_id": fp_doc_a.thread.id,
            "question": "What does Elena sketch?"
        }),
    )
    .await;
    assert!(
        is_err,
        "same-doc first-party thread_id reuse by MCP must be rejected: {same_fp_err}"
    );

    // Advance BOOK_ID cursor into Ch.1 so an MCP thread is created with an in-fence Ch.1 title.
    env.store
        .commit_events(
            EventActor::User,
            &[DomainCommand::SetDocumentState {
                document_id: BOOK_ID.to_owned(),
                is_read: None,
                is_starred: None,
                read_later: None,
                progress_observed_at: Some(BASE_TS + 2_000),
                cursor: Some(ReadingCursor {
                    chapter_index: 1,
                    block_index: 0,
                    sentence_index: 1,
                    scroll_ratio: 0.9,
                    media_position_ms: None,
                    revision_id: Some(BOOK_REV.to_owned()),
                }),
                rule_id: None,
            }],
        )
        .expect("advance cursor to ch1");

    let (is_err, ch1_ask) = call_tool(
        &rw_view,
        3,
        "lumi_ask_fenced",
        json!({
            "document_id": BOOK_ID,
            "question": format!("Where did {UNREAD_CHARACTER} vanish?")
        }),
    )
    .await;
    assert!(!is_err, "ch1 ask failed: {ch1_ask}");
    let mcp_tid = ch1_ask["thread"]["id"]
        .as_str()
        .expect("mcp thread id")
        .to_owned();
    assert!(
        ch1_ask["thread"]["title"]
            .as_str()
            .is_some_and(|t| t.contains(UNREAD_CHARACTER)),
        "expected Ch.1 MCP thread title to contain {UNREAD_CHARACTER}, got: {ch1_ask}"
    );

    // Cross-document reuse of an MCP-owned thread must also be rejected without leaking its title.
    let (is_err, cross_mcp_err) = call_tool(
        &rw_view,
        4,
        "lumi_ask_fenced",
        json!({
            "document_id": RESTRICTED_BOOK_ID,
            "thread_id": mcp_tid,
            "question": "What is in entry zero?"
        }),
    )
    .await;
    assert!(
        is_err,
        "cross-doc MCP thread_id reuse must be rejected: {cross_mcp_err}"
    );
    assert!(!cross_mcp_err.to_string().contains(UNREAD_CHARACTER));

    // Roll cursor back to Ch.0 and reuse the MCP thread: out-of-fence title MUST be scrubbed!
    env.store
        .commit_events(
            EventActor::User,
            &[DomainCommand::SetDocumentState {
                document_id: BOOK_ID.to_owned(),
                is_read: None,
                is_starred: None,
                read_later: None,
                progress_observed_at: Some(BASE_TS + 3_000),
                cursor: Some(ReadingCursor {
                    chapter_index: 0,
                    block_index: 0,
                    sentence_index: 1,
                    scroll_ratio: 0.3,
                    media_position_ms: None,
                    revision_id: Some(BOOK_REV.to_owned()),
                }),
                rule_id: None,
            }],
        )
        .expect("roll back cursor to ch0");

    let (is_err, rolled_back_ask) = call_tool(
        &rw_view,
        5,
        "lumi_ask_fenced",
        json!({
            "document_id": BOOK_ID,
            "thread_id": mcp_tid,
            "question": "What does Alice watch?"
        }),
    )
    .await;
    assert!(
        !is_err,
        "same-doc MCP thread reuse after rollback should succeed with scrubbed title: {rolled_back_ask}"
    );
    assert_eq!(
        rolled_back_ask["thread"]["title"],
        json!("Spoiler-fenced inquiry")
    );
    assert_no_unread_secrets(
        &rolled_back_ask.to_string(),
        "H1 narrowed-cursor MCP thread reuse",
    );
}

#[tokio::test]
async fn gate2_h2_daily_digest_blocks_denied_doc_vocab_and_rolled_back_cursor() {
    let env = setup_env();
    seed_mcp_fixture(&env.store);

    // Seed a due vocab card on RESTRICTED_BOOK_ID and temporarily advance BOOK_ID to Ch.1.
    let restricted_vocab = "cardioscope";
    env.store
        .commit_events(
            EventActor::User,
            &[
                build_upsert_vocab_command(&UpsertVocabCardInput {
                    word: restricted_vocab,
                    lang: "en",
                    phonetic: None,
                    definition: "A private clinical monitoring instrument.",
                    translation: None,
                    document_id: Some(RESTRICTED_BOOK_ID),
                    chapter_index: 0,
                    block_index: 0,
                    sentence_index: 0,
                    context_sentence: "Confidential medical draft stored in the restricted book.",
                    source_title: Some("Private Journal"),
                    now_ms: BASE_TS,
                }),
                DomainCommand::SetDocumentState {
                    document_id: BOOK_ID.to_owned(),
                    is_read: None,
                    is_starred: None,
                    read_later: None,
                    progress_observed_at: Some(BASE_TS + 2_000),
                    cursor: Some(ReadingCursor {
                        chapter_index: 1,
                        block_index: 0,
                        sentence_index: 1,
                        scroll_ratio: 0.9,
                        media_position_ms: None,
                        revision_id: Some(BOOK_REV.to_owned()),
                    }),
                    rule_id: None,
                },
            ],
        )
        .expect("seed restricted vocab and advance book cursor");

    let view = FencedStoreView::new(&env.store);
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant mcp_external all");

    let rw_view = ScopedFencedView::new(
        &view,
        &env.vault,
        &env.ai,
        McpAccessScope::ReadAndPropose,
        false,
        "mcp:h2-rw".to_owned(),
    );
    let ro_view = ScopedFencedView::new(
        &view,
        &env.vault,
        &env.ai,
        McpAccessScope::ReadFencedOnly,
        false,
        "mcp:h2-ro".to_owned(),
    );

    let (is_err, initial_digest) = call_tool(
        &rw_view,
        1,
        "lumi_get_daily_digest",
        json!({ "generate_if_missing": true }),
    )
    .await;
    assert!(
        !is_err,
        "initial digest generation failed: {initial_digest}"
    );
    let initial_md = initial_digest["markdown"]
        .as_str()
        .expect("initial digest markdown");
    assert!(
        initial_md.contains(restricted_vocab) && initial_md.contains(UNREAD_VOCAB_WORD),
        "expected initial digest to include both due vocab words before denial/rollback: {initial_md}"
    );

    // Deny body egress for RESTRICTED_BOOK_ID under the global All grant and roll BOOK_ID back to Ch.0.
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::Document,
        scope_id: Some(RESTRICTED_BOOK_ID.to_owned()),
        allow_metadata: true,
        allow_body: false,
        expires_in_hours: None,
    })
    .expect("deny restricted book body egress");
    env.store
        .commit_events(
            EventActor::User,
            &[DomainCommand::SetDocumentState {
                document_id: BOOK_ID.to_owned(),
                is_read: None,
                is_starred: None,
                read_later: None,
                progress_observed_at: Some(BASE_TS + 3_000),
                cursor: Some(ReadingCursor {
                    chapter_index: 0,
                    block_index: 0,
                    sentence_index: 1,
                    scroll_ratio: 0.3,
                    media_position_ms: None,
                    revision_id: Some(BOOK_REV.to_owned()),
                }),
                rule_id: None,
            }],
        )
        .expect("roll back book cursor to ch0");

    let forbidden_tokens = [
        restricted_vocab,
        "Confidential medical draft",
        UNREAD_VOCAB_WORD,
        UNREAD_CHARACTER,
        CH1_CANARY,
        CH2_CANARY,
    ];

    let (is_err, digest_after) = call_tool(
        &ro_view,
        2,
        "lumi_get_daily_digest",
        json!({ "generate_if_missing": false }),
    )
    .await;
    let digest_dump = digest_after.to_string();
    for token in forbidden_tokens {
        assert!(
            !digest_dump.contains(token),
            "H2 digest tool leaked forbidden token {token:?}: {digest_dump}"
        );
    }
    if !is_err && digest_after.is_object() {
        let md = digest_after["markdown"].as_str().unwrap_or("");
        let stmts = digest_after["statements"].to_string();
        for token in forbidden_tokens {
            assert!(!md.contains(token), "H2 markdown leaked {token:?}: {md}");
            assert!(
                !stmts.contains(token),
                "H2 statements leaked {token:?}: {stmts}"
            );
        }
    }

    // Verify MCP resource `lumi://digest/latest` also leaks zero denied/rolled-back tokens.
    let res_frame = call_rpc(
        &ro_view,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "resources/read",
            "params": { "uri": "lumi://digest/latest" }
        }),
    )
    .await;
    let res_dump = res_frame.to_string();
    for token in forbidden_tokens {
        assert!(
            !res_dump.contains(token),
            "H2 resource lumi://digest/latest leaked forbidden token {token:?}: {res_dump}"
        );
    }
}

#[tokio::test]
async fn gate2_h3_metadata_only_grant_clears_stream_and_prompt_summaries() {
    let env = setup_env();
    seed_mcp_fixture(&env.store);
    let view = FencedStoreView::new(&env.store);
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: false,
        expires_in_hours: None,
    })
    .expect("grant metadata-only mcp_external");

    let ro_view = ScopedFencedView::new(
        &view,
        &env.vault,
        &env.ai,
        McpAccessScope::ReadFencedOnly,
        false,
        "mcp:h3-meta".to_owned(),
    );

    let (is_err, stream_val) = call_tool(
        &ro_view,
        1,
        "lumi_query_stream",
        json!({ "unread_only": true, "limit": 50 }),
    )
    .await;
    assert!(!is_err, "metadata-only query_stream failed: {stream_val}");
    let items = stream_val.as_array().expect("stream array");
    assert!(items.iter().any(|item| item["id"] == STREAM_DOC_ID));
    assert!(items.iter().any(|item| item["id"] == BOOK_ID));
    for item in items {
        assert_eq!(
            item["summary"].as_str(),
            Some(""),
            "H3 metadata-only grant must clear summary on item {}: {item}",
            item["id"]
        );
    }
    let stream_dump = stream_val.to_string();
    for leaked in [
        "VACUUM INTO",
        "coastal mystery",
        "Restricted summary",
        UNOPENED_BLURB_CANARY,
    ] {
        assert!(
            !stream_dump.contains(leaked),
            "H3 query_stream leaked summary text {leaked:?}: {stream_dump}"
        );
    }

    // Searching by body-derived summary text must not match under metadata-only egress.
    let (is_err, probe_val) = call_tool(
        &ro_view,
        2,
        "lumi_query_stream",
        json!({ "query": "VACUUM INTO", "unread_only": false }),
    )
    .await;
    assert!(!is_err);
    assert!(
        probe_val.as_array().expect("probe array").is_empty(),
        "H3 metadata-only search must not oracle body-derived summaries: {probe_val}"
    );

    // prompts/get `daily_stream_synthesis` must also omit body-derived summaries.
    let prompt_frame = call_rpc(
        &ro_view,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "prompts/get",
            "params": {
                "name": "daily_stream_synthesis",
                "arguments": {}
            }
        }),
    )
    .await;
    assert!(
        prompt_frame.get("error").is_none(),
        "unexpected error on daily_stream_synthesis: {prompt_frame}"
    );
    let prompt_text = prompt_frame["result"]["messages"][0]["content"]["text"]
        .as_str()
        .expect("prompt text");
    assert!(prompt_text.contains(STREAM_DOC_ID));
    for leaked in [
        "VACUUM INTO",
        "coastal mystery",
        "Restricted summary",
        UNOPENED_BLURB_CANARY,
    ] {
        assert!(
            !prompt_text.contains(leaked),
            "H3 daily_stream_synthesis leaked summary text {leaked:?}: {prompt_text}"
        );
    }
}

#[tokio::test]
async fn gate2_h4_standalone_entity_in_denied_doc_is_omitted_from_graph() {
    let env = setup_env();
    seed_mcp_fixture(&env.store);

    let denied_doc_id = "mcp-h4-denied-doc";
    let denied_rev = "rev-h4-v1";
    let standalone_name = "VancemorePrivate";
    let denied_ch0 = normalize_plain_text(&format!(
        "Doctor {standalone_name} documented exclusive notes inside this private volume."
    ));
    let standalone_norm = normalize_entity_name(standalone_name);
    let standalone_id =
        deterministic_knowledge_entity_id(KnowledgeEntityKind::Person, &standalone_norm);

    env.store
        .commit_events(
            EventActor::User,
            &[
                DomainCommand::ImportLibraryDocument {
                    document_id: denied_doc_id.to_owned(),
                    source_id: None,
                    format: LibraryFormat::Epub,
                    title: "Denied Volume".to_owned(),
                    author: None,
                    summary: "Private notes.".to_owned(),
                    published_at: BASE_TS + 50,
                    blob_sha256: None,
                    blob_mime: None,
                    blob_bytes: None,
                    total_chapters: 1,
                    linear_chapters: 1,
                    toc: Vec::new(),
                    language: Some("en".to_owned()),
                    isbn: None,
                    publisher: None,
                    revision_id: denied_rev.to_owned(),
                },
                DomainCommand::AttachLibraryChapter {
                    document_id: denied_doc_id.to_owned(),
                    revision_id: denied_rev.to_owned(),
                    chapter_index: 0,
                    part_index: 0,
                    total_parts: 1,
                    title: "Ch 0".to_owned(),
                    content_html_part: format!("<p>{denied_ch0}</p>"),
                    plain_text_part: denied_ch0.clone(),
                    is_nonlinear: false,
                    source_href: Some("c0.xhtml".to_owned()),
                    chapter_key: Some("c0.xhtml".to_owned()),
                    expected_chapter_sha256: Some(chapter_content_sha256(&denied_ch0)),
                    expected_char_count: Some(denied_ch0.chars().count() as u32),
                },
                DomainCommand::SetDocumentState {
                    document_id: denied_doc_id.to_owned(),
                    is_read: None,
                    is_starred: None,
                    read_later: None,
                    progress_observed_at: Some(BASE_TS + 1_000),
                    cursor: Some(ReadingCursor {
                        chapter_index: 0,
                        block_index: 0,
                        sentence_index: 0,
                        scroll_ratio: 0.5,
                        media_position_ms: None,
                        revision_id: Some(denied_rev.to_owned()),
                    }),
                    rule_id: None,
                },
                // Confirmed standalone entity (0 edges, 0 synthesis notes) appearing ONLY in denied_doc_id.
                DomainCommand::UpsertKnowledgeEntity {
                    id: standalone_id.clone(),
                    entity_kind: KnowledgeEntityKind::Person,
                    canonical_name: standalone_name.to_owned(),
                    name_norm: standalone_norm,
                    aliases: Vec::new(),
                    description: "Standalone entity strictly inside denied document.".to_owned(),
                },
            ],
        )
        .expect("seed denied doc and standalone entity");

    let view = FencedStoreView::new(&env.store);
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant mcp_external all");

    let ro_view = ScopedFencedView::new(
        &view,
        &env.vault,
        &env.ai,
        McpAccessScope::ReadFencedOnly,
        false,
        "mcp:h4-graph".to_owned(),
    );

    // Positive control before per-document deny: standalone entity is grounded in denied_doc_id.
    let (is_err, before_graph) =
        call_tool(&ro_view, 1, "lumi_get_knowledge_graph", json!({})).await;
    assert!(!is_err);
    assert!(
        before_graph.to_string().contains(standalone_name),
        "expected standalone entity to appear before document deny: {before_graph}"
    );

    // Apply document-specific body-deny rule on denied_doc_id under global All grant.
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::Document,
        scope_id: Some(denied_doc_id.to_owned()),
        allow_metadata: true,
        allow_body: false,
        expires_in_hours: None,
    })
    .expect("deny denied_doc_id body egress");

    let (is_err, after_graph) = call_tool(&ro_view, 2, "lumi_get_knowledge_graph", json!({})).await;
    assert!(!is_err);
    let after_dump = after_graph.to_string();
    assert!(
        !after_dump.contains(standalone_name) && !after_dump.contains(&standalone_id),
        "H4 standalone entity from denied doc must be omitted from knowledge graph: {after_dump}"
    );
    assert!(
        after_dump.contains("Alice"),
        "allowed document entity Alice must remain visible: {after_dump}"
    );
}

#[tokio::test]
async fn gate2_h5_stale_unverifiable_highlights_and_vocab_omitted_after_revision_rewrite() {
    let env = setup_env();
    seed_mcp_fixture(&env.store);
    let view = FencedStoreView::new(&env.store);
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant mcp_external all");

    let ro_view = ScopedFencedView::new(
        &view,
        &env.vault,
        &env.ai,
        McpAccessScope::ReadFencedOnly,
        false,
        "mcp:h5-stale".to_owned(),
    );

    // Positive control before rewrite: both Ch.0 annotation and Ch.0 due vocab card are visible.
    assert_eq!(
        view.fenced_highlights(BOOK_ID, None)
            .expect("baseline highlights")
            .len(),
        1
    );
    let (is_err, vocab_before) = call_tool(
        &ro_view,
        1,
        "lumi_list_due_vocab",
        json!({ "limit": 50, "filter_document_id": BOOK_ID }),
    )
    .await;
    assert!(!is_err);
    assert_eq!(vocab_before.as_array().expect("vocab array").len(), 1);

    // Replace Ch.0 in a new revision so the old quote/context sentence no longer exists.
    let new_rev = "rev-mcp-v2";
    let rewritten_ch0 = normalize_plain_text(
        "Fresh opening sentence describing ocean tides at noon. Another unrelated line about seagulls.",
    );
    env.store
        .commit_events(
            EventActor::User,
            &[
                DomainCommand::ImportLibraryDocument {
                    document_id: BOOK_ID.to_owned(),
                    source_id: None,
                    format: LibraryFormat::Epub,
                    title: "Lantern at Dawn".to_owned(),
                    author: Some("M. Author".to_owned()),
                    summary: "Revised opening.".to_owned(),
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
                    revision_id: new_rev.to_owned(),
                },
                DomainCommand::AttachLibraryChapter {
                    document_id: BOOK_ID.to_owned(),
                    revision_id: new_rev.to_owned(),
                    chapter_index: 0,
                    part_index: 0,
                    total_parts: 1,
                    title: "Chapter 0 Revised".to_owned(),
                    content_html_part: format!("<p>{rewritten_ch0}</p>"),
                    plain_text_part: rewritten_ch0.clone(),
                    is_nonlinear: false,
                    source_href: Some("ch0.xhtml".to_owned()),
                    chapter_key: Some("ch0.xhtml".to_owned()),
                    expected_chapter_sha256: Some(chapter_content_sha256(&rewritten_ch0)),
                    expected_char_count: Some(rewritten_ch0.chars().count() as u32),
                },
                DomainCommand::SetDocumentState {
                    document_id: BOOK_ID.to_owned(),
                    is_read: None,
                    is_starred: None,
                    read_later: None,
                    progress_observed_at: Some(BASE_TS + 5_000),
                    cursor: Some(ReadingCursor {
                        chapter_index: 0,
                        block_index: 0,
                        sentence_index: 0,
                        scroll_ratio: 0.0,
                        media_position_ms: None,
                        revision_id: Some(new_rev.to_owned()),
                    }),
                    rule_id: None,
                },
            ],
        )
        .expect("rewrite ch0 in new revision");

    let stale_highlights = view
        .fenced_highlights(BOOK_ID, None)
        .expect("fenced highlights after rewrite");
    assert!(
        stale_highlights.is_empty(),
        "H5 unverifiable stale annotation quote/note must be omitted: {stale_highlights:?}"
    );

    let (is_err, vocab_after) = call_tool(
        &ro_view,
        2,
        "lumi_list_due_vocab",
        json!({ "limit": 50, "filter_document_id": BOOK_ID }),
    )
    .await;
    assert!(!is_err);
    assert!(
        vocab_after.as_array().expect("vocab array").is_empty(),
        "H5 unverifiable stale due vocab card must be omitted: {vocab_after}"
    );
}

#[tokio::test]
async fn gate2_m2_m3_proposal_egress_gate_creation_conflict_and_discard_cas() {
    let env = setup_env();
    seed_mcp_fixture(&env.store);
    let view = FencedStoreView::new(&env.store);

    let rw_view = ScopedFencedView::new(
        &view,
        &env.vault,
        &env.ai,
        McpAccessScope::ReadAndPropose,
        false,
        "mcp:m2-m3".to_owned(),
    );

    // M2: Without `"mcp_external"` body grant, lumi_submit_proposal MUST fail with Forbidden
    // BEFORE probing anchors (even when targeting out-of-fence Ch.1 coordinates!).
    let (is_err, no_grant_err) = call_tool(
        &rw_view,
        1,
        "lumi_submit_proposal",
        json!({
            "proposal_kind": "annotation",
            "title": "Probe without egress grant",
            "summary_md": "Must be denied before anchor check.",
            "document_id": BOOK_ID,
            "citations": [],
            "command": {
                "op": "propose_annotation",
                "document_id": BOOK_ID,
                "chapter_index": 1,
                "start_block": 0,
                "start_sentence": 0,
                "end_block": 0,
                "end_sentence": 0,
                "quote_text": "In chapter one",
                "note_text": "Anchor probe",
                "color": "yellow",
                "revision_id": BOOK_REV
            }
        }),
    )
    .await;
    assert!(is_err);
    assert_eq!(
        no_grant_err["code"], "forbidden",
        "M2 expected forbidden before anchor probe, got: {no_grant_err}"
    );

    // Grant global All body egress + document-specific deny on RESTRICTED_BOOK_ID.
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant mcp_external all");
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::Document,
        scope_id: Some(RESTRICTED_BOOK_ID.to_owned()),
        allow_metadata: true,
        allow_body: false,
        expires_in_hours: None,
    })
    .expect("deny restricted book body egress");

    let (is_err, denied_doc_err) = call_tool(
        &rw_view,
        2,
        "lumi_submit_proposal",
        json!({
            "proposal_kind": "annotation",
            "title": "Probe denied doc",
            "summary_md": "Denied doc must return forbidden.",
            "document_id": RESTRICTED_BOOK_ID,
            "citations": [],
            "command": {
                "op": "propose_annotation",
                "document_id": RESTRICTED_BOOK_ID,
                "chapter_index": 0,
                "start_block": 0,
                "start_sentence": 0,
                "end_block": 0,
                "end_sentence": 0,
                "quote_text": "Confidential medical draft",
                "note_text": "Probe",
                "color": "yellow",
                "revision_id": RESTRICTED_BOOK_REV
            }
        }),
    )
    .await;
    assert!(is_err);
    assert_eq!(denied_doc_err["code"], "forbidden");

    // M3a / MED-2: Entity-creation proposal returns a uniform `base_updated_hlc: null` receipt
    // while server-side CAS digest tracking still fails `confirm_agent_proposal` with Conflict
    // when a conflicting entity is created before confirmation.
    let (is_err, create_prop_val) = call_tool(
        &rw_view,
        3,
        "lumi_submit_proposal",
        json!({
            "proposal_kind": "entity",
            "title": "Create Harbor Guild",
            "summary_md": "New organization entity.",
            "document_id": BOOK_ID,
            "citations": [],
            "command": {
                "op": "propose_knowledge_entity",
                "entity_kind": "org",
                "canonical_name": "Harbor Guild",
                "aliases": [],
                "description": "Proposed cooperative description.",
                "base_updated_hlc": null
            }
        }),
    )
    .await;
    assert!(
        !is_err,
        "entity creation proposal failed: {create_prop_val}"
    );
    let create_prop: AgentProposal =
        serde_json::from_value(create_prop_val).expect("deserialize entity proposal");
    let create_payload: Value =
        serde_json::from_str(&create_prop.payload_json).expect("parse payload_json");
    assert_eq!(
        create_payload["base_updated_hlc"],
        Value::Null,
        "MED-2 entity creation proposal must keep base_updated_hlc null in client receipt"
    );

    let guild_norm = normalize_entity_name("Harbor Guild");
    let guild_id = deterministic_knowledge_entity_id(KnowledgeEntityKind::Org, &guild_norm);
    env.store
        .commit_events(
            EventActor::User,
            &[DomainCommand::UpsertKnowledgeEntity {
                id: guild_id,
                entity_kind: KnowledgeEntityKind::Org,
                canonical_name: "Harbor Guild".to_owned(),
                name_norm: guild_norm,
                aliases: Vec::new(),
                description: "Authoritative human-curated entry.".to_owned(),
            }],
        )
        .expect("commit conflicting entity concurrently");

    let conflict_err = confirm_agent_proposal(&view, &create_prop.id)
        .expect_err("confirming stale entity-creation proposal must Conflict");
    assert_eq!(conflict_err.code(), ErrorCode::Conflict);

    // M3b: `discard_agent_proposal` on an already-confirmed proposal returns Ok(false)
    // and preserves `state == Confirmed`.
    let (is_err, ok_prop_val) = call_tool(
        &rw_view,
        4,
        "lumi_submit_proposal",
        json!({
            "proposal_kind": "note",
            "title": "Harbor Observation",
            "summary_md": "Quiet dawn lantern note.",
            "document_id": BOOK_ID,
            "citations": [],
            "command": {
                "op": "propose_synthesis_note",
                "title": "Harbor Observation",
                "note_kind": "synthesis",
                "markdown": "Alice watches the quiet brass lantern beside the calm harbor pier."
            }
        }),
    )
    .await;
    assert!(!is_err, "valid note proposal failed: {ok_prop_val}");
    let ok_prop: AgentProposal =
        serde_json::from_value(ok_prop_val).expect("deserialize note proposal");
    confirm_agent_proposal(&view, &ok_prop.id).expect("confirm note proposal");

    let discarded = discard_agent_proposal(&view, &ok_prop.id)
        .expect("discard on confirmed proposal should return Ok(false)");
    assert!(
        !discarded,
        "M3 discard_agent_proposal on confirmed proposal must return false"
    );
    let reloaded = view
        .get_agent_proposal(&ok_prop.id)
        .expect("reload proposal")
        .expect("proposal exists");
    assert_eq!(reloaded.state, AgentProposalState::Confirmed);
}

#[tokio::test]
async fn gate2_r2_high1_mixed_provenance_edge_recomputes_strength_and_redacts_denied_fields() {
    let env = setup_env();
    let doc_allowed = "doc-allowed-h1";
    let rev_allowed = "rev-allow-h1";
    let doc_denied = "doc-denied-h1";
    let rev_denied = "rev-deny-h1";

    let allowed_ch0 = normalize_plain_text("Julian met Clara beside the sunny pier.");
    let denied_ch0 =
        normalize_plain_text("Private clinic file mentions codename Nightwatch vault ledger.");

    let julian_norm = normalize_entity_name("Julian");
    let clara_norm = normalize_entity_name("Clara");
    let julian_id = deterministic_knowledge_entity_id(KnowledgeEntityKind::Person, &julian_norm);
    let clara_id = deterministic_knowledge_entity_id(KnowledgeEntityKind::Person, &clara_norm);

    env.store
        .commit_events(
            EventActor::User,
            &[
                DomainCommand::ImportLibraryDocument {
                    document_id: doc_allowed.to_owned(),
                    source_id: None,
                    format: LibraryFormat::Epub,
                    title: "Harbor Guide".to_owned(),
                    author: None,
                    summary: "Public coastal walk.".to_owned(),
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
                    revision_id: rev_allowed.to_owned(),
                },
                DomainCommand::AttachLibraryChapter {
                    document_id: doc_allowed.to_owned(),
                    revision_id: rev_allowed.to_owned(),
                    chapter_index: 0,
                    part_index: 0,
                    total_parts: 1,
                    title: "Morning Walk".to_owned(),
                    content_html_part: format!("<p>{allowed_ch0}</p>"),
                    plain_text_part: allowed_ch0.clone(),
                    is_nonlinear: false,
                    source_href: Some("a0.xhtml".to_owned()),
                    chapter_key: Some("a0.xhtml".to_owned()),
                    expected_chapter_sha256: Some(chapter_content_sha256(&allowed_ch0)),
                    expected_char_count: Some(allowed_ch0.chars().count() as u32),
                },
                DomainCommand::SetDocumentState {
                    document_id: doc_allowed.to_owned(),
                    is_read: None,
                    is_starred: None,
                    read_later: None,
                    progress_observed_at: Some(BASE_TS + 100),
                    cursor: Some(ReadingCursor {
                        chapter_index: 0,
                        block_index: 0,
                        sentence_index: 0,
                        scroll_ratio: 1.0,
                        media_position_ms: None,
                        revision_id: Some(rev_allowed.to_owned()),
                    }),
                    rule_id: None,
                },
                DomainCommand::ImportLibraryDocument {
                    document_id: doc_denied.to_owned(),
                    source_id: None,
                    format: LibraryFormat::Epub,
                    title: "Clinic Archive".to_owned(),
                    author: None,
                    summary: "Restricted archive.".to_owned(),
                    published_at: BASE_TS + 10,
                    blob_sha256: None,
                    blob_mime: None,
                    blob_bytes: None,
                    total_chapters: 1,
                    linear_chapters: 1,
                    toc: Vec::new(),
                    language: Some("en".to_owned()),
                    isbn: None,
                    publisher: None,
                    revision_id: rev_denied.to_owned(),
                },
                DomainCommand::AttachLibraryChapter {
                    document_id: doc_denied.to_owned(),
                    revision_id: rev_denied.to_owned(),
                    chapter_index: 0,
                    part_index: 0,
                    total_parts: 1,
                    title: "Entry Zero".to_owned(),
                    content_html_part: format!("<p>{denied_ch0}</p>"),
                    plain_text_part: denied_ch0.clone(),
                    is_nonlinear: false,
                    source_href: Some("d0.xhtml".to_owned()),
                    chapter_key: Some("d0.xhtml".to_owned()),
                    expected_chapter_sha256: Some(chapter_content_sha256(&denied_ch0)),
                    expected_char_count: Some(denied_ch0.chars().count() as u32),
                },
                DomainCommand::SetDocumentState {
                    document_id: doc_denied.to_owned(),
                    is_read: None,
                    is_starred: None,
                    read_later: None,
                    progress_observed_at: Some(BASE_TS + 100),
                    cursor: Some(ReadingCursor {
                        chapter_index: 0,
                        block_index: 0,
                        sentence_index: 0,
                        scroll_ratio: 1.0,
                        media_position_ms: None,
                        revision_id: Some(rev_denied.to_owned()),
                    }),
                    rule_id: None,
                },
                DomainCommand::UpsertKnowledgeEntity {
                    id: julian_id.clone(),
                    entity_kind: KnowledgeEntityKind::Person,
                    canonical_name: "Julian".to_owned(),
                    name_norm: julian_norm,
                    aliases: vec!["sunny pier".to_owned(), "Nightwatch".to_owned()],
                    description: "Confidential dossier codename Nightwatch vault ledger."
                        .to_owned(),
                },
                DomainCommand::UpsertKnowledgeEntity {
                    id: clara_id.clone(),
                    entity_kind: KnowledgeEntityKind::Person,
                    canonical_name: "Clara".to_owned(),
                    name_norm: clara_norm,
                    aliases: Vec::new(),
                    description: "Private clinic file mentions codename Nightwatch.".to_owned(),
                },
            ],
        )
        .expect("seed mixed provenance docs and entities");

    let view = FencedStoreView::new(&env.store);
    let allow_bundle = view
        .assemble_reading_context(&ReadingContextRequest {
            document_id: doc_allowed.to_owned(),
            purpose: ContextPurpose::SpoilerSafeChat,
            query: None,
            max_spans: 4,
            max_chars: 2048,
            include_footnotes: false,
            max_cursor: None,
        })
        .expect("assemble allowed bundle");
    let deny_bundle = view
        .assemble_reading_context(&ReadingContextRequest {
            document_id: doc_denied.to_owned(),
            purpose: ContextPurpose::SpoilerSafeChat,
            query: None,
            max_spans: 4,
            max_chars: 2048,
            include_footnotes: false,
            max_cursor: None,
        })
        .expect("assemble denied bundle");
    let allowed_anchor = view.make_anchor_from_span(&allow_bundle.spans()[0]);
    let denied_anchor = view.make_anchor_from_span(&deny_bundle.spans()[0]);

    let (from_id, to_id) = if julian_id < clara_id {
        (julian_id.clone(), clara_id.clone())
    } else {
        (clara_id.clone(), julian_id.clone())
    };
    let edge_id =
        deterministic_knowledge_edge_id(KnowledgeRelation::CoOccursWith, &from_id, &to_id);
    env.store
        .commit_events(
            EventActor::User,
            &[DomainCommand::UpsertKnowledgeEdge {
                id: edge_id.clone(),
                relation: KnowledgeRelation::CoOccursWith,
                from_entity_id: from_id,
                to_entity_id: to_id,
                strength_milli: 850,
                evidence: vec![allowed_anchor, denied_anchor],
            }],
        )
        .expect("seed mixed provenance edge");

    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant mcp_external all");

    let ro_view = ScopedFencedView::new(
        &view,
        &env.vault,
        &env.ai,
        McpAccessScope::ReadFencedOnly,
        false,
        "mcp:r2-high1".to_owned(),
    );

    // Positive control before per-document deny: both citations survive (strength_milli = 850).
    let (is_err, before) = call_tool(&ro_view, 1, "lumi_get_knowledge_graph", json!({})).await;
    assert!(!is_err, "baseline graph query failed: {before}");
    let before_edge = before["edges"]
        .as_array()
        .expect("edges array")
        .iter()
        .find(|e| e["id"].as_str() == Some(edge_id.as_str()))
        .expect("baseline edge present");
    assert_eq!(before_edge["strength_milli"], json!(850));
    assert_eq!(
        before_edge["evidence"].as_array().expect("evidence").len(),
        2
    );

    // Deny body egress on doc_denied.
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::Document,
        scope_id: Some(doc_denied.to_owned()),
        allow_metadata: true,
        allow_body: false,
        expires_in_hours: None,
    })
    .expect("deny doc_denied body egress");

    let (is_err, after) = call_tool(&ro_view, 2, "lumi_get_knowledge_graph", json!({})).await;
    assert!(!is_err, "filtered graph query failed: {after}");
    let after_dump = after.to_string();
    for forbidden in [
        "Nightwatch",
        "Confidential dossier",
        "vault ledger",
        "Private clinic",
    ] {
        assert!(
            !after_dump.contains(forbidden),
            "HIGH-1 denied-doc phrase {forbidden:?} leaked in graph: {after_dump}"
        );
    }
    let after_edge = after["edges"]
        .as_array()
        .expect("after edges")
        .iter()
        .find(|e| e["id"].as_str() == Some(edge_id.as_str()))
        .expect("allowed citation edge must survive");
    assert_eq!(
        after_edge["evidence"].as_array().expect("evidence").len(),
        1
    );
    assert_eq!(after_edge["evidence"][0]["document_id"], json!(doc_allowed));
    assert_eq!(
        after_edge["strength_milli"],
        json!(600),
        "HIGH-1 edge strength_milli must be recomputed strictly from surviving citation (600, not 850)"
    );
    let julian = after["entities"]
        .as_array()
        .expect("after entities")
        .iter()
        .find(|e| e["id"].as_str() == Some(julian_id.as_str()))
        .expect("Julian entity must survive");
    let julian_aliases: Vec<&str> = julian["aliases"]
        .as_array()
        .expect("aliases array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        julian_aliases.contains(&"sunny pier"),
        "allowed alias must survive: {julian_aliases:?}"
    );
    assert!(
        !julian_aliases.contains(&"Nightwatch"),
        "denied-only alias must be stripped: {julian_aliases:?}"
    );
    assert!(
        julian["description"]
            .as_str()
            .is_some_and(|d| d.contains("sunny pier")),
        "entity description must be reconstructed from doc_allowed only: {julian}"
    );
}

#[tokio::test]
async fn gate2_r2_high2_low1_low2_repeated_sentence_stream_revision_and_future_vocab() {
    let env = setup_env();
    let doc_id = "doc-repeat-h2";
    let rev_id = "rev-repeat-h2";
    let stream_id = "stream-low1-doc";
    let repeated = "The clock struck midnight.";
    let ch0 = normalize_plain_text(&format!(
        "{repeated} Rain tapped the quiet glass. A kettle hummed softly on the stove. Pine logs crackled beside the hearth. Wind brushed the outer shutters. {repeated}"
    ));
    let stream_text = "How online VACUUM INTO creates safe snapshots.";
    let future_due_ms = lumi_core::models::now_ms() + 86_400_000;

    env.store
        .commit_events(
            EventActor::User,
            &[
                DomainCommand::ImportLibraryDocument {
                    document_id: doc_id.to_owned(),
                    source_id: None,
                    format: LibraryFormat::Epub,
                    title: "Midnight Repeats".to_owned(),
                    author: None,
                    summary: "Repeated sentence fixture.".to_owned(),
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
                    revision_id: rev_id.to_owned(),
                },
                DomainCommand::AttachLibraryChapter {
                    document_id: doc_id.to_owned(),
                    revision_id: rev_id.to_owned(),
                    chapter_index: 0,
                    part_index: 0,
                    total_parts: 1,
                    title: "Chapter 0".to_owned(),
                    content_html_part: format!("<p>{ch0}</p>"),
                    plain_text_part: ch0.clone(),
                    is_nonlinear: false,
                    source_href: Some("r0.xhtml".to_owned()),
                    chapter_key: Some("r0.xhtml".to_owned()),
                    expected_chapter_sha256: Some(chapter_content_sha256(&ch0)),
                    expected_char_count: Some(ch0.chars().count() as u32),
                },
                // Sentences 0 and 1 are visible; sentence 5 (duplicate quote) is past the cursor.
                DomainCommand::SetDocumentState {
                    document_id: doc_id.to_owned(),
                    is_read: None,
                    is_starred: None,
                    read_later: None,
                    progress_observed_at: Some(BASE_TS + 100),
                    cursor: Some(ReadingCursor {
                        chapter_index: 0,
                        block_index: 0,
                        sentence_index: 1,
                        scroll_ratio: 0.25,
                        media_position_ms: None,
                        revision_id: Some(rev_id.to_owned()),
                    }),
                    rule_id: None,
                },
                // Visible annotation on sentence 0 (positive control).
                DomainCommand::SaveAnnotation {
                    id: "ann-s0-visible".to_owned(),
                    document_id: doc_id.to_owned(),
                    chapter_index: 0,
                    start_block: 0,
                    start_sentence: 0,
                    end_block: 0,
                    end_sentence: 0,
                    quote_text: repeated.to_owned(),
                    note_text: "Opening visible comment".to_owned(),
                    color: "blue".to_owned(),
                    revision_id: Some(rev_id.to_owned()),
                },
                // Past-cursor annotation on sentence 5 repeating sentence 0 verbatim (HIGH-2).
                DomainCommand::SaveAnnotation {
                    id: "ann-s5-spoiler".to_owned(),
                    document_id: doc_id.to_owned(),
                    chapter_index: 0,
                    start_block: 0,
                    start_sentence: 5,
                    end_block: 0,
                    end_sentence: 5,
                    quote_text: repeated.to_owned(),
                    note_text: "LATER_SPOILER_COMMENT_771".to_owned(),
                    color: "yellow".to_owned(),
                    revision_id: Some(rev_id.to_owned()),
                },
                // Visible due vocab card on sentence 0 (positive control).
                build_upsert_vocab_command(&UpsertVocabCardInput {
                    word: "clock",
                    lang: "en",
                    phonetic: None,
                    definition: "A mechanical timepiece.",
                    translation: None,
                    document_id: Some(doc_id),
                    chapter_index: 0,
                    block_index: 0,
                    sentence_index: 0,
                    context_sentence: repeated,
                    source_title: Some("Midnight Repeats"),
                    now_ms: BASE_TS,
                }),
                // Past-cursor due vocab card on sentence 5 repeating sentence 0 verbatim (HIGH-2).
                build_upsert_vocab_command(&UpsertVocabCardInput {
                    word: "midnight",
                    lang: "en",
                    phonetic: None,
                    definition: "LATER_SPOILER_COMMENT_771",
                    translation: None,
                    document_id: Some(doc_id),
                    chapter_index: 0,
                    block_index: 0,
                    sentence_index: 5,
                    context_sentence: repeated,
                    source_title: Some("Midnight Repeats"),
                    now_ms: BASE_TS,
                }),
                // Visible but NOT-YET-DUE vocab card on sentence 1 (LOW-2).
                build_upsert_vocab_command(&UpsertVocabCardInput {
                    word: "glass",
                    lang: "en",
                    phonetic: None,
                    definition: "Transparent window pane.",
                    translation: None,
                    document_id: Some(doc_id),
                    chapter_index: 0,
                    block_index: 0,
                    sentence_index: 1,
                    context_sentence: "Rain tapped the quiet glass.",
                    source_title: Some("Midnight Repeats"),
                    now_ms: future_due_ms,
                }),
                // StreamItem article with revision_id: None annotation (LOW-1).
                DomainCommand::IngestDocument {
                    id: stream_id.to_owned(),
                    source_id: None,
                    kind: DocumentKind::StreamItem,
                    canonical_url: Some("https://dispatch.example.com/low1".to_owned()),
                    title: "Stream Snapshot Note".to_owned(),
                    author: None,
                    summary: stream_text.to_owned(),
                    content_html: format!("<p>{stream_text}</p>"),
                    plain_text: stream_text.to_owned(),
                    published_at: BASE_TS + 200,
                    published_at_estimated: None,
                    attachments: None,
                    thread_parent_id: None,
                },
                DomainCommand::SetDocumentState {
                    document_id: stream_id.to_owned(),
                    is_read: None,
                    is_starred: None,
                    read_later: None,
                    progress_observed_at: Some(BASE_TS + 250),
                    cursor: Some(ReadingCursor {
                        chapter_index: 0,
                        block_index: 0,
                        sentence_index: 0,
                        scroll_ratio: 1.0,
                        media_position_ms: None,
                        revision_id: None,
                    }),
                    rule_id: None,
                },
                DomainCommand::SaveAnnotation {
                    id: "ann-stream-none-rev".to_owned(),
                    document_id: stream_id.to_owned(),
                    chapter_index: 0,
                    start_block: 0,
                    start_sentence: 0,
                    end_block: 0,
                    end_sentence: 0,
                    quote_text: "VACUUM INTO".to_owned(),
                    note_text: "Stream highlight note".to_owned(),
                    color: "green".to_owned(),
                    revision_id: None,
                },
            ],
        )
        .expect("seed repeated-sentence, stream, and future-vocab fixture");

    let view = FencedStoreView::new(&env.store);
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant mcp_external all");

    // HIGH-2: sentence-5 annotation must NOT rebind to sentence 0.
    let highlights = view
        .fenced_highlights(doc_id, None)
        .expect("fenced_highlights");
    assert_eq!(
        highlights.len(),
        1,
        "only sentence-0 highlight may appear: {highlights:?}"
    );
    assert_eq!(highlights[0].id, "ann-s0-visible");
    assert!(
        !format!("{highlights:?}").contains("LATER_SPOILER_COMMENT_771"),
        "HIGH-2 sentence-5 annotation note leaked via duplicate sentence rebinding"
    );

    // HIGH-2 + LOW-2: sentence-5 vocab card omitted AND future due_at vocab card excluded.
    let ro_view = ScopedFencedView::new(
        &view,
        &env.vault,
        &env.ai,
        McpAccessScope::ReadFencedOnly,
        false,
        "mcp:r2-high2-low2".to_owned(),
    );
    let (is_err, vocab) = call_tool(
        &ro_view,
        1,
        "lumi_list_due_vocab",
        json!({ "limit": 50, "filter_document_id": doc_id }),
    )
    .await;
    assert!(!is_err, "lumi_list_due_vocab failed: {vocab}");
    let vocab_items = vocab.as_array().expect("vocab array");
    assert_eq!(
        vocab_items.len(),
        1,
        "expected only visible due 'clock' card (omitting sentence-5 'midnight' and future 'glass'): {vocab}"
    );
    assert_eq!(vocab_items[0]["word"], "clock");
    assert!(
        !vocab.to_string().contains("LATER_SPOILER_COMMENT_771"),
        "HIGH-2 sentence-5 vocab definition leaked"
    );

    // LOW-1: StreamItem annotation with revision_id: None is preserved.
    let stream_highlights = view
        .fenced_highlights(stream_id, None)
        .expect("stream fenced_highlights");
    assert_eq!(
        stream_highlights.len(),
        1,
        "LOW-1 StreamItem annotation with revision_id: None must be preserved: {stream_highlights:?}"
    );
    assert_eq!(stream_highlights[0].id, "ann-stream-none-rev");
    assert_eq!(stream_highlights[0].user_comment, "Stream highlight note");
}

#[tokio::test]
async fn gate2_r2_high4_inflight_egress_revocation_and_cursor_rollback_abort_mcp_llm() {
    let dir = tempdir().expect("create temp dir");
    let store =
        Arc::new(UserStore::open_empty(dir.path().join("lumi.sqlite")).expect("open user store"));
    let vault = SecretVault::new(dir.path().join("secrets.json"));
    let ai = AiProviderService::new(SsrfGuard::default());
    seed_mcp_fixture(&store);

    let view = FencedStoreView::new(&store);
    let initial_grant = view
        .upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
            provider_id: "mcp_external".to_owned(),
            scope_kind: EgressScopeKind::All,
            scope_id: None,
            allow_metadata: true,
            allow_body: true,
            expires_in_hours: None,
        })
        .expect("grant mcp_external all");

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock ollama");
    let addr = listener.local_addr().expect("local addr");
    let store_bg = Arc::clone(&store);
    let initial_grant_id = initial_grant.grant_id;

    let server = tokio::spawn(async move {
        // Request 1 (lumi_ask_fenced): revoke "mcp_external" body grant mid-flight.
        {
            let (mut sock, _) = listener.accept().await.expect("accept ask request");
            let mut buf = vec![0u8; 16_384];
            let _ = sock.read(&mut buf).await;
            assert!(
                FencedStoreView::new(&store_bg)
                    .delete_ai_egress_grant(&initial_grant_id)
                    .expect("revoke grant mid-flight"),
                "expected active mcp_external grant to be deleted mid-flight"
            );
            let body = json!({
                "message": {
                    "content": format!("MIDFLIGHT_REVOKED_ASK_REPLY Alice lantern [{BOOK_ID}#0:0:0].")
                }
            })
            .to_string();
            let http = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(http.as_bytes())
                .await
                .expect("write ask response");
        }
        // Request 2 (lumi_summarize_fenced): roll reading cursor back from sentence 1 -> 0 mid-flight.
        {
            let (mut sock, _) = listener.accept().await.expect("accept summarize request");
            let mut buf = vec![0u8; 16_384];
            let _ = sock.read(&mut buf).await;
            store_bg
                .commit_events(
                    EventActor::User,
                    &[DomainCommand::SetDocumentState {
                        document_id: BOOK_ID.to_owned(),
                        is_read: None,
                        is_starred: None,
                        read_later: None,
                        progress_observed_at: Some(BASE_TS + 10_000),
                        cursor: Some(ReadingCursor {
                            chapter_index: 0,
                            block_index: 0,
                            sentence_index: 0,
                            scroll_ratio: 0.1,
                            media_position_ms: None,
                            revision_id: Some(BOOK_REV.to_owned()),
                        }),
                        rule_id: None,
                    }],
                )
                .expect("roll back cursor mid-flight");
            let body = json!({
                "message": {
                    "content": format!("Elena sketches the compass rose in her notebook [{BOOK_ID}#0:0:1].")
                }
            })
            .to_string();
            let http = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(http.as_bytes())
                .await
                .expect("write summarize response");
        }
    });

    view.upsert_ai_provider(
        &vault,
        true,
        &UpsertAiProviderRequest {
            id: Some("mock-ollama-h4".to_owned()),
            name: "Mock Ollama H4".to_owned(),
            kind: AiProviderKind::Ollama,
            endpoint_url: Some(format!("http://{addr}/api/chat")),
            model: Some("mock-model".to_owned()),
            api_key: None,
            allow_private_endpoint: true,
            enabled: true,
            max_context_chars: Some(8192),
        },
    )
    .expect("register mock ollama h4");

    let rw_view = ScopedFencedView::new(
        &view,
        &vault,
        &ai,
        McpAccessScope::ReadAndPropose,
        true,
        "mcp:r2-high4".to_owned(),
    );

    // 1. Mid-flight mcp_external body grant revocation aborts lumi_ask_fenced without persisting thread.
    let (is_err, ask_err) = call_tool(
        &rw_view,
        1,
        "lumi_ask_fenced",
        json!({
            "document_id": BOOK_ID,
            "question": "What does Alice watch?",
            "provider_id": "mock-ollama-h4"
        }),
    )
    .await;
    assert!(is_err, "HIGH-4 revoked grant mid-flight must abort ask");
    assert_eq!(ask_err["code"], "forbidden");
    assert!(
        !ask_err.to_string().contains("MIDFLIGHT_REVOKED_ASK_REPLY"),
        "unauthorized completion text must never be returned: {ask_err}"
    );
    assert!(
        view.list_agent_threads(Some(BOOK_ID))
            .expect("list agent threads")
            .is_empty(),
        "aborted lumi_ask_fenced must not persist any agent thread"
    );

    // 2. Re-grant mcp_external and verify mid-flight cursor rollback aborts lumi_summarize_fenced.
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("re-grant mcp_external all");

    let (is_err, sum_err) = call_tool(
        &rw_view,
        2,
        "lumi_summarize_fenced",
        json!({
            "document_id": BOOK_ID,
            "target_sentences": 2,
            "provider_id": "mock-ollama-h4"
        }),
    )
    .await;
    assert!(
        is_err,
        "HIGH-4 cursor rollback mid-flight must abort summarize: {sum_err}"
    );
    assert_eq!(sum_err["code"], "spoiler_fence_violation");
    assert!(
        !sum_err.to_string().contains("compass rose"),
        "rolled-back sentence text must not leak: {sum_err}"
    );

    server.await.expect("mock ollama h4 server finished");
}

#[tokio::test]
async fn gate2_r2_med2_med3_uniform_entity_receipt_and_agent_alias_merge_digest_conflict() {
    let env = setup_env();
    seed_mcp_fixture(&env.store);

    let watch_norm = normalize_entity_name("Harbor Watch");
    let watch_id = deterministic_knowledge_entity_id(KnowledgeEntityKind::Org, &watch_norm);
    let user_hlc = BASE_TS + 50_000;
    env.store
        .apply_remote_events(&[lumi_core::models::DomainEvent {
            seq: 0,
            event_id: "evt-med3-user-watch".to_owned(),
            hlc_ts: user_hlc,
            actor: EventActor::User,
            command: DomainCommand::UpsertKnowledgeEntity {
                id: watch_id.clone(),
                entity_kind: KnowledgeEntityKind::Org,
                canonical_name: "Harbor Watch".to_owned(),
                name_norm: watch_norm.clone(),
                aliases: Vec::new(),
                description: "Authoritative human-curated entry.".to_owned(),
            },
        }])
        .expect("seed Harbor Watch entity");

    let view = FencedStoreView::new(&env.store);
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "mcp_external".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant mcp_external all");

    let rw_view = ScopedFencedView::new(
        &view,
        &env.vault,
        &env.ai,
        McpAccessScope::ReadAndPropose,
        false,
        "mcp:r2-med2-med3".to_owned(),
    );

    // MED-2: ProposeKnowledgeEntity returns base_updated_hlc: null uniformly for both
    // nonexistent and existing entities (no existence or HLC oracle in client receipt).
    let (is_err, absent_val) = call_tool(
        &rw_view,
        1,
        "lumi_submit_proposal",
        json!({
            "proposal_kind": "entity",
            "title": "Sunlit Beacon",
            "summary_md": "Brand-new entity proposal.",
            "citations": [],
            "command": {
                "op": "propose_knowledge_entity",
                "entity_kind": "org",
                "canonical_name": "Sunlit Beacon",
                "aliases": [],
                "description": "New beacon guild.",
                "base_updated_hlc": null
            }
        }),
    )
    .await;
    assert!(!is_err, "absent entity proposal failed: {absent_val}");
    let absent_prop: AgentProposal =
        serde_json::from_value(absent_val).expect("deserialize absent proposal");
    let absent_payload: Value =
        serde_json::from_str(&absent_prop.payload_json).expect("parse absent payload");
    assert_eq!(absent_payload["base_updated_hlc"], Value::Null);

    let (is_err, existing_val) = call_tool(
        &rw_view,
        2,
        "lumi_submit_proposal",
        json!({
            "proposal_kind": "entity",
            "title": "Harbor Watch",
            "summary_md": "Update existing entity.",
            "citations": [],
            "command": {
                "op": "propose_knowledge_entity",
                "entity_kind": "org",
                "canonical_name": "Harbor Watch",
                "aliases": ["Watchtower"],
                "description": "Updated description from MCP.",
                "base_updated_hlc": null
            }
        }),
    )
    .await;
    assert!(!is_err, "existing entity proposal failed: {existing_val}");
    let existing_prop: AgentProposal =
        serde_json::from_value(existing_val).expect("deserialize existing proposal");
    let existing_payload: Value =
        serde_json::from_str(&existing_prop.payload_json).expect("parse existing payload");
    assert_eq!(
        existing_payload["base_updated_hlc"],
        Value::Null,
        "MED-2 existing entity proposal must also return base_updated_hlc: null"
    );

    // MED-3: Apply an EventActor::Agent alias merge with an OLDER timestamp so `updated_hlc`
    // stays identical (`user_hlc`) while `aliases_json` changes.
    let agent_merge = env
        .store
        .apply_remote_events(&[lumi_core::models::DomainEvent {
            seq: 0,
            event_id: "evt-med3-agent-alias".to_owned(),
            hlc_ts: BASE_TS + 10_000,
            actor: EventActor::Agent,
            command: DomainCommand::UpsertKnowledgeEntity {
                id: watch_id.clone(),
                entity_kind: KnowledgeEntityKind::Org,
                canonical_name: "Harbor Watch".to_owned(),
                name_norm: watch_norm,
                aliases: vec!["Coastal Patrol".to_owned()],
                description: "Older agent description that must not clobber.".to_owned(),
            },
        }])
        .expect("apply older agent alias merge");
    assert_eq!(agent_merge.accepted, 1);

    let (hlc_after, aliases_after): (i64, String) = env
        .store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT updated_hlc, aliases_json FROM knowledge_entities WHERE id = ?1",
                [&watch_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(Into::into)
        })
        .expect("query merged entity row");
    assert_eq!(
        hlc_after, user_hlc,
        "older EventActor::Agent alias merge must preserve updated_hlc"
    );
    assert!(
        aliases_after.contains("Coastal Patrol"),
        "expected merged alias in aliases_json, got: {aliases_after}"
    );

    let err = confirm_agent_proposal(&view, &existing_prop.id).expect_err(
        "MED-3 row digest CAS must reject non-LWW alias merge even when updated_hlc is unchanged",
    );
    assert_eq!(err.code(), ErrorCode::Conflict);
}
