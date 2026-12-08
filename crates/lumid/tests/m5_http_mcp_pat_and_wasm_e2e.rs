//! Milestone M5 production Axum HTTP router end-to-end integration & adversarial isolation tests:
//! - Server-wide Admin-only plugin trust-root governance, signed `Wasm32` package installation,
//!   fuel-metered evaluation within the spoiler fence, and immediate runtime revocation + vault wipe.
//! - Scoped MCP PAT lifecycle (`ReadFencedOnly` vs `ReadAndPropose`), PAT-only `POST /api/v1/mcp`
//!   (Cookie rejection, PAT self-escalation rejection, strict tenant isolation, zero spoiler leakage,
//!   honest reading state `is_read = false`, human-confirmed proposals, instant PAT revocation).
//! - Admin-only online hot backup self-check (`POST /api/v1/maintenance/backup-selfcheck`) with
//!   RAII staging cleanup.

#![forbid(unsafe_code)]

use std::fs;
use std::sync::Arc;

use axum::{
    body::{to_bytes, Body, Bytes},
    http::{header, request::Builder, Method, Request, StatusCode},
    response::Response,
    Router,
};
use lumi_core::{
    coordinates::{chapter_content_sha256, normalize_plain_text},
    fetcher::{FetchConfig, DEFAULT_POLL_INTERVAL_MS},
    models::{
        AddPluginTrustRootRequest, AgentProposalKind, AiEgressGrant, AuthSuccessResponse,
        BackupVerifyReport, Capability, CapabilityRequest, CommitBatchRequest, CommitBatchResponse,
        CreateMcpTokenRequest, CreateMcpTokenResponse, DocumentView, DomainCommand,
        EgressScopeKind, EvaluatePluginRequest, EvaluatePluginResponse,
        GrantPluginCapabilitiesRequest, InstallPluginPackageRequest, InviteCreatedResponse,
        KnowledgeGraphSnapshot, LibraryFormat, McpAccessScope, PluginContribution, PluginDomain,
        PluginManifestV1, PluginRecord, PluginRuntime, PluginTrustRoot, PutPluginSecretRequest,
        ReadingCursor, TocEntry, UpsertAiEgressGrantRequest, UserRole,
    },
    net::SsrfGuard,
    plugin::{
        generate_plugin_keypair, plugin_vault_key, sign_plugin_package, PLUGIN_SCHEMA_VERSION,
    },
};
use lumid::{routes::build_router, tenant::AppState};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use tempfile::{tempdir, TempDir};
use tower::ServiceExt as _;

const ADMIN_PASS: &str = "zephyr-admin-pass-12345";
const MEMBER_PASS: &str = "alice-member-pass-12345";
const UNREAD_CH1_CANARY: &str = "LUMI_M5_HTTP_UNREAD_CANARY_9941";
const ZEPHYR_PRIVATE_CANARY: &str = "ZEPHYR_TENANT_PRIVATE_SECRET_7732";

struct TestApp {
    state: Arc<AppState>,
    router: Router,
    dir: TempDir,
}

impl TestApp {
    fn new() -> Self {
        let dir = tempdir().expect("create isolated lumid data directory");
        let state = AppState::open_with_guard(
            dir.path(),
            SsrfGuard::default(),
            FetchConfig::default(),
            DEFAULT_POLL_INTERVAL_MS,
        )
        .expect("open lumid state");
        let router = build_router(Arc::clone(&state));
        Self { state, router, dir }
    }

    fn api<'a>(&'a self, token: Option<&'a str>) -> Api<'a> {
        Api {
            router: &self.router,
            token,
        }
    }

    async fn setup_admin_and_member(&self) -> (AuthSuccessResponse, AuthSuccessResponse) {
        let anon = self.api(None);
        let admin: AuthSuccessResponse = anon
            .post_json(
                "/auth/setup",
                &json!({ "username": "zephyr", "password": ADMIN_PASS }),
                StatusCode::OK,
            )
            .await;
        let invite: InviteCreatedResponse = self
            .api(Some(&admin.session_token))
            .post_json("/admin/invites", &json!({}), StatusCode::CREATED)
            .await;
        let member: AuthSuccessResponse = anon
            .post_json(
                "/auth/activate",
                &json!({
                    "invite_code": invite.invite_code,
                    "username": "alice",
                    "password": MEMBER_PASS,
                }),
                StatusCode::OK,
            )
            .await;
        assert_eq!(admin.user.role, UserRole::Admin);
        assert_eq!(member.user.role, UserRole::Member);
        (admin, member)
    }
}

struct Api<'a> {
    router: &'a Router,
    token: Option<&'a str>,
}

impl Api<'_> {
    fn request(&self, method: Method, path: &str) -> Builder {
        let req = Request::builder()
            .method(method)
            .uri(format!("/api/v1{path}"));
        if let Some(tok) = self.token {
            req.header(header::AUTHORIZATION, format!("Bearer {tok}"))
        } else {
            req
        }
    }

    async fn send(&self, req: Builder, body: Body) -> Response {
        self.router
            .clone()
            .oneshot(req.body(body).expect("build request"))
            .await
            .expect("serve request")
    }

    async fn get(&self, path: &str) -> Response {
        self.send(self.request(Method::GET, path), Body::empty())
            .await
    }

    async fn delete(&self, path: &str) -> Response {
        self.send(self.request(Method::DELETE, path), Body::empty())
            .await
    }

    async fn post(&self, path: &str, payload: &impl Serialize) -> Response {
        let req = self
            .request(Method::POST, path)
            .header(header::CONTENT_TYPE, "application/json");
        let body = Body::from(serde_json::to_vec(payload).expect("serialize JSON"));
        self.send(req, body).await
    }

    async fn post_json<T: DeserializeOwned>(
        &self,
        path: &str,
        payload: &impl Serialize,
        expected: StatusCode,
    ) -> T {
        let resp = self.post(path, payload).await;
        decode_json(resp, expected).await
    }
}

async fn assert_status(resp: Response, expected: StatusCode) -> Bytes {
    let (parts, body) = resp.into_parts();
    let bytes = to_bytes(body, 2 * 1024 * 1024).await.expect("read body");
    assert_eq!(
        parts.status,
        expected,
        "unexpected status {}: {}",
        parts.status,
        String::from_utf8_lossy(&bytes)
    );
    bytes
}

async fn decode_json<T: DeserializeOwned>(resp: Response, expected: StatusCode) -> T {
    let bytes = assert_status(resp, expected).await;
    serde_json::from_slice(&bytes).expect("parse JSON response")
}

async fn seed_two_chapter_book(api: &Api<'_>, doc_id: &str, ch0_text: &str, ch1_text: &str) {
    let ch0 = normalize_plain_text(ch0_text);
    let ch1 = normalize_plain_text(ch1_text);
    let ch0_sha = chapter_content_sha256(&ch0);
    let ch1_sha = chapter_content_sha256(&ch1);
    let cmds = vec![
        DomainCommand::ImportLibraryDocument {
            document_id: doc_id.to_owned(),
            source_id: None,
            format: LibraryFormat::Epub,
            title: format!("Book {doc_id}"),
            author: Some("Lewis Carroll".to_owned()),
            summary: "Two-chapter spoiler fence fixture.".to_owned(),
            published_at: 1_760_000_000_000,
            blob_sha256: None,
            blob_mime: None,
            blob_bytes: None,
            total_chapters: 2,
            linear_chapters: 2,
            toc: vec![
                TocEntry {
                    title: "Chapter I Down the Rabbit-Hole".to_owned(),
                    chapter_index: 0,
                    block_index: None,
                    level: 1,
                    href: Some("ch0.xhtml".to_owned()),
                },
                TocEntry {
                    title: "Chapter II Secret Trial".to_owned(),
                    chapter_index: 1,
                    block_index: None,
                    level: 1,
                    href: Some("ch1.xhtml".to_owned()),
                },
            ],
            language: Some("en".to_owned()),
            isbn: None,
            publisher: None,
            revision_id: "rev_http_m5_1".to_owned(),
        },
        DomainCommand::AttachLibraryChapter {
            document_id: doc_id.to_owned(),
            revision_id: "rev_http_m5_1".to_owned(),
            chapter_index: 0,
            part_index: 0,
            total_parts: 1,
            title: "Chapter I Down the Rabbit-Hole".to_owned(),
            content_html_part: format!("<p>{ch0}</p>"),
            plain_text_part: ch0.clone(),
            is_nonlinear: false,
            source_href: Some("ch0.xhtml".to_owned()),
            chapter_key: Some("ch0".to_owned()),
            expected_chapter_sha256: Some(ch0_sha),
            expected_char_count: Some(ch0.chars().count() as u32),
        },
        DomainCommand::AttachLibraryChapter {
            document_id: doc_id.to_owned(),
            revision_id: "rev_http_m5_1".to_owned(),
            chapter_index: 1,
            part_index: 0,
            total_parts: 1,
            title: "Chapter II Secret Trial".to_owned(),
            content_html_part: format!("<p>{ch1}</p>"),
            plain_text_part: ch1.clone(),
            is_nonlinear: false,
            source_href: Some("ch1.xhtml".to_owned()),
            chapter_key: Some("ch1".to_owned()),
            expected_chapter_sha256: Some(ch1_sha),
            expected_char_count: Some(ch1.chars().count() as u32),
        },
        DomainCommand::SetDocumentState {
            document_id: doc_id.to_owned(),
            is_read: Some(false),
            is_starred: None,
            read_later: None,
            progress_observed_at: Some(1_760_000_050_000),
            cursor: Some(ReadingCursor {
                chapter_index: 0,
                block_index: 0,
                sentence_index: 1,
                scroll_ratio: 0.5,
                media_position_ms: None,
                revision_id: Some("rev_http_m5_1".to_owned()),
            }),
            rule_id: None,
        },
    ];
    let _: CommitBatchResponse = api
        .post_json(
            "/events/commit",
            &CommitBatchRequest { commands: cmds },
            StatusCode::OK,
        )
        .await;
}

#[tokio::test]
async fn http_signed_wasm_plugin_rbac_evaluation_and_runtime_trust_revocation() {
    let app = TestApp::new();
    let (admin, member) = app.setup_admin_and_member().await;
    let admin_api = app.api(Some(&admin.session_token));
    let member_api = app.api(Some(&member.session_token));

    seed_two_chapter_book(
        &member_api,
        "doc_alice_m5",
        "Alice followed the White Rabbit down the tunnel. She saw empty marmalade jars.",
        &format!("The Queen of Hearts shouted {UNREAD_CH1_CANARY} during the final verdict."),
    )
    .await;

    // Compile a real Wasm32 guest that calls `lumi_host::host_call` (`read_fenced_context`),
    // reads the host reply into linear memory via `lumi_host::read_response`, scans the bytes
    // in linear memory for "White Rabbit", and returns ABI-compliant `{"rendered_output":"..."}`.
    let wat_src = r#"
        (module
            (import "lumi_host" "host_call" (func $host_call (param i32 i32) (result i32)))
            (import "lumi_host" "read_response" (func $read_response (param i32 i32) (result i32)))
            (memory (export "memory") 2)
            (global $bump (mut i32) (i32.const 4096))
            (data (i32.const 256) "{\"op\":\"read_fenced_context\",\"document_id\":\"doc_alice_m5\",\"max_spans\":4}")
            (data (i32.const 512) "White Rabbit")
            (data (i32.const 600) "{\"rendered_output\":\"WASM guest verified White Rabbit in visible Ch.0\"}")
            (data (i32.const 768) "{\"rendered_output\":\"WASM guest missing expected visible span\"}")
            (func (export "lumi_alloc") (param $len i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $bump))
                (global.set $bump (i32.add (global.get $bump) (local.get $len)))
                (local.get $ptr)
            )
            (func $contains_needle (param $hay_ptr i32) (param $hay_len i32) (param $ndl_ptr i32) (param $ndl_len i32) (result i32)
                (local $i i32)
                (local $j i32)
                (local $limit i32)
                (if (i32.lt_s (local.get $hay_len) (local.get $ndl_len))
                    (then (return (i32.const 0)))
                )
                (local.set $limit (i32.sub (local.get $hay_len) (local.get $ndl_len)))
                (local.set $i (i32.const 0))
                (block $not_found
                    (loop $outer
                        (br_if $not_found (i32.gt_s (local.get $i) (local.get $limit)))
                        (local.set $j (i32.const 0))
                        (block $mismatch
                            (loop $inner
                                (if (i32.eq (local.get $j) (local.get $ndl_len))
                                    (then (return (i32.const 1)))
                                )
                                (br_if $mismatch
                                    (i32.ne
                                        (i32.load8_u (i32.add (local.get $hay_ptr) (i32.add (local.get $i) (local.get $j))))
                                        (i32.load8_u (i32.add (local.get $ndl_ptr) (local.get $j)))
                                    )
                                )
                                (local.set $j (i32.add (local.get $j) (i32.const 1)))
                                (br $inner)
                            )
                        )
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (br $outer)
                    )
                )
                (i32.const 0)
            )
            (func (export "lumi_eval") (param $in_ptr i32) (param $in_len i32) (result i64)
                (local $resp_len i32)
                (local $copied i32)
                (local.set $resp_len (call $host_call (i32.const 256) (i32.const 71)))
                (if (i32.lt_s (local.get $resp_len) (i32.const 0))
                    (then
                        (return
                            (i64.or
                                (i64.shl (i64.extend_i32_u (i32.const 768)) (i64.const 32))
                                (i64.const 62)
                            )
                        )
                    )
                )
                (local.set $copied (call $read_response (i32.const 16384) (i32.const 32768)))
                (if (call $contains_needle (i32.const 16384) (local.get $copied) (i32.const 512) (i32.const 12))
                    (then
                        (return
                            (i64.or
                                (i64.shl (i64.extend_i32_u (i32.const 600)) (i64.const 32))
                                (i64.const 70)
                            )
                        )
                    )
                )
                (i64.or
                    (i64.shl (i64.extend_i32_u (i32.const 768)) (i64.const 32))
                    (i64.const 62)
                )
            )
        )
    "#;
    let wasm_bytes = wat::parse_str(wat_src).expect("compile WAT fixture");
    let entry_sha = {
        use sha2::{Digest, Sha256};
        let d = Sha256::digest(&wasm_bytes);
        d.iter().map(|b| format!("{b:02x}")).collect::<String>()
    };

    let manifest = PluginManifestV1 {
        schema_version: PLUGIN_SCHEMA_VERSION,
        id: "alice-wasm-companion".to_owned(),
        name: "Alice WASM Companion".to_owned(),
        version: "1.0.0".to_owned(),
        runtime: PluginRuntime::Wasm32,
        domains: vec![PluginDomain::Reader],
        capabilities: vec![CapabilityRequest {
            capability: Capability::ReadFencedContext { max_spans: 4 },
            rationale: "Read visible Alice spans".to_owned(),
        }],
        contributions: vec![PluginContribution::ReaderPanel {
            id: "wasm_panel".to_owned(),
            title: "WASM Companion".to_owned(),
            max_spans: 4,
            template_body: "wasm".to_owned(),
        }],
        services: Vec::new(),
        entry_sha256: Some(entry_sha),
        min_core_version: 1,
    };
    let manifest_raw_json = serde_json::to_string(&manifest).expect("serialize manifest");

    // 1. Member cannot install an unsigned plugin even with allow_unsigned_dev = true!
    let unsigned_resp = member_api
        .post(
            "/plugins",
            &json!({
                "manifest": manifest,
                "allow_unsigned_dev": true,
            }),
        )
        .await;
    assert_status(unsigned_resp, StatusCode::FORBIDDEN).await;

    // 2. Member cannot add a server plugin trust root (403 Forbidden); Admin can!
    let kp = generate_plugin_keypair("lumi-publisher-2026").expect("generate keypair");
    let member_trust_resp = member_api
        .post(
            "/plugins/trust-roots",
            &AddPluginTrustRootRequest {
                key_id: kp.key_id.clone(),
                label: "Member Self-Signed Attempt".to_owned(),
                pubkey_hex: kp.pubkey_hex.clone(),
            },
        )
        .await;
    assert_status(member_trust_resp, StatusCode::FORBIDDEN).await;

    let added_root: PluginTrustRoot = admin_api
        .post_json(
            "/plugins/trust-roots",
            &AddPluginTrustRootRequest {
                key_id: kp.key_id.clone(),
                label: "Official Lumi Publisher".to_owned(),
                pubkey_hex: kp.pubkey_hex.clone(),
            },
            StatusCode::OK,
        )
        .await;
    assert_eq!(added_root.fingerprint_sha256, kp.fingerprint_sha256);
    assert!(added_root.revoked_at.is_none());

    // 3. Sign package and install as Member -> succeeds disabled with 0 grants.
    let signed_pkg = sign_plugin_package(
        &manifest_raw_json,
        Some(&wasm_bytes),
        &kp.key_id,
        &kp.secret_key_hex,
        1_760_000_100_000,
        &SsrfGuard::default(),
    )
    .expect("sign WASM package");

    let installed: PluginRecord = member_api
        .post_json(
            "/plugins/package",
            &InstallPluginPackageRequest {
                package: signed_pkg,
                allow_unsigned_dev: None,
                allow_downgrade: None,
                allow_publisher_change: None,
            },
            StatusCode::OK,
        )
        .await;
    assert!(!installed.enabled);
    assert!(installed.signature_verified);
    assert_eq!(
        installed.publisher_pubkey_fingerprint.as_deref(),
        Some(kp.fingerprint_sha256.as_str())
    );

    // Store a scoped plugin secret in Member's vault so we can verify revocation wipes it!
    let saved_secret: bool = member_api
        .post_json(
            "/plugins/alice-wasm-companion/secrets",
            &PutPluginSecretRequest {
                secret_key: "companion_tok".to_owned(),
                secret_value: "SUPER_SECRET_MEMBER_PLUGIN_VAL".to_owned(),
            },
            StatusCode::OK,
        )
        .await;
    assert!(saved_secret);

    // Grant `ReadFencedContext` and evaluate WASM plugin!
    let _: PluginRecord = member_api
        .post_json(
            "/plugins/alice-wasm-companion/grants",
            &GrantPluginCapabilitiesRequest {
                capabilities: vec![Capability::ReadFencedContext { max_spans: 4 }],
                enabled: true,
                expires_in_days: Some(30),
            },
            StatusCode::OK,
        )
        .await;

    let eval: EvaluatePluginResponse = member_api
        .post_json(
            "/plugins/alice-wasm-companion/evaluate",
            &EvaluatePluginRequest {
                document_id: Some("doc_alice_m5".to_owned()),
                contribution_id: Some("wasm_panel".to_owned()),
                ..Default::default()
            },
            StatusCode::OK,
        )
        .await;
    assert_eq!(eval.runtime, Some(PluginRuntime::Wasm32));
    assert!(
        eval.fuel_consumed.unwrap_or(0) > 0,
        "expected non-zero WASM fuel consumption"
    );
    assert!(
        eval.rendered_output.contains("White Rabbit"),
        "expected Ch.0 fenced content in WASM output: {}",
        eval.rendered_output
    );
    assert!(
        !eval.rendered_output.contains(UNREAD_CH1_CANARY),
        "unread Ch.1 canary leaked through WASM host!"
    );

    // 4. Admin revokes publisher trust root -> Member's plugin is immediately blocked & secret wiped!
    let revoked_resp = admin_api
        .delete(&format!("/plugins/trust-roots/{}", kp.key_id))
        .await;
    let revoked_root: PluginTrustRoot = decode_json(revoked_resp, StatusCode::OK).await;
    assert!(revoked_root.revoked_at.is_some());

    // Re-registering the same revoked fingerprint under a brand-new key_id MUST fail with 409 Conflict!
    let rereg_resp = admin_api
        .post(
            "/plugins/trust-roots",
            &AddPluginTrustRootRequest {
                key_id: "lumi-publisher-rotated-reuse".to_owned(),
                label: "Compromised Key Reuse".to_owned(),
                pubkey_hex: kp.pubkey_hex.clone(),
            },
        )
        .await;
    assert_status(rereg_resp, StatusCode::CONFLICT).await;

    // Evaluating already-installed plugin now fails closed with 403 Forbidden!
    let post_revoke_eval = member_api
        .post(
            "/plugins/alice-wasm-companion/evaluate",
            &EvaluatePluginRequest {
                document_id: Some("doc_alice_m5".to_owned()),
                contribution_id: Some("wasm_panel".to_owned()),
                ..Default::default()
            },
        )
        .await;
    assert_status(post_revoke_eval, StatusCode::FORBIDDEN).await;

    let member_tenant = app.state.tenant(&member.user.id).expect("member tenant");
    let vault_key = plugin_vault_key("alice-wasm-companion", "companion_tok").expect("vault key");
    assert_eq!(
        member_tenant.vault.get(&vault_key).expect("read vault"),
        None,
        "revoking trust root must erase plugin secrets from tenant vault"
    );
}

#[tokio::test]
async fn http_mcp_pat_isolation_spoiler_fence_proposals_and_backup_selfcheck() {
    let app = TestApp::new();
    let (admin, member) = app.setup_admin_and_member().await;
    let admin_api = app.api(Some(&admin.session_token));
    let member_api = app.api(Some(&member.session_token));

    // Seed private document in Admin Zephyr's tenant and fenced 2-chapter book in Member Alice's tenant.
    seed_two_chapter_book(
        &admin_api,
        "doc_zephyr_private",
        &format!("Admin private chapter contains {ZEPHYR_PRIVATE_CANARY}."),
        "Admin chapter two.",
    )
    .await;
    seed_two_chapter_book(
        &member_api,
        "doc_alice_book",
        "Alice peered into the lovely garden through the tiny doorway. Cool fountains sparkled among bright flower-beds.",
        &format!("The Cheshire Cat whispered {UNREAD_CH1_CANARY} on the branch."),
    )
    .await;

    // 1. GET /api/v1/mcp/skill returns embedded SKILL.md
    let skill_bytes = assert_status(app.api(None).get("/mcp/skill").await, StatusCode::OK).await;
    let skill_md = String::from_utf8(skill_bytes.to_vec()).expect("utf8 skill");
    assert!(skill_md.contains("lumi_get_fenced_context"));

    // 2. Cookie-authenticated request to POST /api/v1/mcp (without Bearer PAT) MUST fail with 401!
    let cookie_mcp_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/mcp")
        .header(header::HOST, "localhost")
        .header(header::ORIGIN, "http://localhost")
        .header(header::CONTENT_TYPE, "application/json")
        .header(
            header::COOKIE,
            format!("lumi_session={}", member.session_token),
        );
    let cookie_mcp_resp = app
        .api(None)
        .send(
            cookie_mcp_req,
            Body::from(
                serde_json::to_vec(&json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "ping"
                }))
                .unwrap(),
            ),
        )
        .await;
    assert_status(cookie_mcp_resp, StatusCode::UNAUTHORIZED).await;

    // 2b. M7: Cookie-authenticated mutations WITHOUT Origin, Referer, Sec-Fetch-Site, or
    //     Content-Type headers must be rejected with 403 Forbidden (CSRF fail-closed).
    let cookie_header = format!("lumi_session={}", member.session_token);
    let bare_revoke_all_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/mcp-tokens/revoke-all")
        .header(header::HOST, "localhost")
        .header(header::COOKIE, &cookie_header);
    assert_status(
        app.api(None).send(bare_revoke_all_req, Body::empty()).await,
        StatusCode::FORBIDDEN,
    )
    .await;

    let bare_mint_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/mcp-tokens")
        .header(header::HOST, "localhost")
        .header(header::COOKIE, &cookie_header);
    let bare_mint_resp = app
        .api(None)
        .send(
            bare_mint_req,
            Body::from(
                serde_json::to_vec(&CreateMcpTokenRequest {
                    label: "CSRF Bare Mint".to_owned(),
                    scope: McpAccessScope::ReadAndPropose,
                    expires_in_days: Some(30),
                })
                .expect("serialize mint request"),
            ),
        )
        .await;
    // Axum's `Json` extractor rejects missing Content-Type before entering the handler (415),
    // while `verify_csrf_origin` rejects bare Cookie mutations with 403 Forbidden.
    assert!(
        matches!(
            bare_mint_resp.status(),
            StatusCode::FORBIDDEN | StatusCode::UNSUPPORTED_MEDIA_TYPE
        ),
        "bare cookie POST /auth/mcp-tokens without Origin/Referer/Sec-Fetch-Site/Content-Type must be rejected, got {}",
        bare_mint_resp.status()
    );
    let cross_site_mint_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/mcp-tokens")
        .header(header::HOST, "localhost")
        .header(header::CONTENT_TYPE, "application/json")
        .header("sec-fetch-site", "cross-site")
        .header(header::COOKIE, &cookie_header);
    assert_status(
        app.api(None)
            .send(
                cross_site_mint_req,
                Body::from(
                    serde_json::to_vec(&CreateMcpTokenRequest {
                        label: "CSRF Cross-Site Mint".to_owned(),
                        scope: McpAccessScope::ReadAndPropose,
                        expires_in_days: Some(30),
                    })
                    .expect("serialize cross-site mint request"),
                ),
            )
            .await,
        StatusCode::FORBIDDEN,
    )
    .await;
    let listed_after_csrf: Vec<Value> =
        decode_json(member_api.get("/auth/mcp-tokens").await, StatusCode::OK).await;
    assert!(
        listed_after_csrf.is_empty(),
        "rejected CSRF attempts must mint zero MCP tokens"
    );

    // 3. Mint a ReadFencedOnly PAT for Member Alice.
    let ro_pat: CreateMcpTokenResponse = member_api
        .post_json(
            "/auth/mcp-tokens",
            &CreateMcpTokenRequest {
                label: "Claude Read-Only Companion".to_owned(),
                scope: McpAccessScope::ReadFencedOnly,
                expires_in_days: Some(30),
            },
            StatusCode::OK,
        )
        .await;
    assert!(ro_pat.plaintext_token.starts_with("lumi_mcp_"));
    let ro_mcp = app.api(Some(&ro_pat.plaintext_token));

    // Also verify bare Cookie DELETE /auth/mcp-tokens/{id} fails with 403 and preserves the PAT.
    let bare_delete_req = Request::builder()
        .method(Method::DELETE)
        .uri(format!("/api/v1/auth/mcp-tokens/{}", ro_pat.token.id))
        .header(header::HOST, "localhost")
        .header(header::COOKIE, &cookie_header);
    assert_status(
        app.api(None).send(bare_delete_req, Body::empty()).await,
        StatusCode::FORBIDDEN,
    )
    .await;

    // PAT cannot call session-only PAT-minting endpoint (no privilege self-escalation)!
    let self_escalate = ro_mcp
        .post(
            "/auth/mcp-tokens",
            &CreateMcpTokenRequest {
                label: "Escalated".to_owned(),
                scope: McpAccessScope::ReadAndPropose,
                expires_in_days: Some(30),
            },
        )
        .await;
    assert_status(self_escalate, StatusCode::UNAUTHORIZED).await;

    // JSON-RPC notification returns 202 Accepted with empty body.
    let notif_resp = ro_mcp
        .post(
            "/mcp",
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        )
        .await;
    assert_status(notif_resp, StatusCode::ACCEPTED).await;

    // Default-deny MCP egress: before `"mcp_external"` is explicitly granted, fenced reads return `isError: true`!
    let pre_grant_rpc: Value = ro_mcp
        .post_json(
            "/mcp",
            &json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
                "params": {
                    "name": "lumi_get_fenced_context",
                    "arguments": {
                        "document_id": "doc_alice_book"
                    }
                }
            }),
            StatusCode::OK,
        )
        .await;
    assert_eq!(pre_grant_rpc["result"]["isError"], json!(true));
    assert!(
        !serde_json::to_string(&pre_grant_rpc)
            .unwrap()
            .contains("lovely garden"),
        "default-deny MCP egress must block body extraction before explicit grant"
    );

    // Grant `"mcp_external"` egress for Member Alice's store via her human session.
    let _mcp_grant: AiEgressGrant = member_api
        .post_json(
            "/ai/egress-grants",
            &UpsertAiEgressGrantRequest {
                provider_id: "mcp_external".to_owned(),
                scope_kind: EgressScopeKind::All,
                scope_id: None,
                allow_metadata: true,
                allow_body: true,
                expires_in_hours: Some(24),
            },
            StatusCode::OK,
        )
        .await;

    // `max_cursor` at `sentence_index: 0` narrows visibility below stored `sentence_index: 1`
    // (exposing sentence 0 "lovely garden", hiding sentence 1 "Cool fountains" and Ch.1 canary).
    let narrowed_rpc: Value = ro_mcp
        .post_json(
            "/mcp",
            &json!({
                "jsonrpc": "2.0",
                "id": 100,
                "method": "tools/call",
                "params": {
                    "name": "lumi_get_fenced_context",
                    "arguments": {
                        "document_id": "doc_alice_book",
                        "max_cursor": {
                            "chapter_index": 0,
                            "block_index": 0,
                            "sentence_index": 0,
                            "scroll_ratio": 0.5
                        }
                    }
                }
            }),
            StatusCode::OK,
        )
        .await;
    let narrowed_dump = serde_json::to_string(&narrowed_rpc).unwrap();
    assert!(
        narrowed_dump.contains("lovely garden")
            && !narrowed_dump.contains("Cool fountains")
            && !narrowed_dump.contains(UNREAD_CH1_CANARY),
        "narrowed max_cursor must clamp strictly to sentence 0: {narrowed_dump}"
    );

    // `lumi_get_fenced_context` with forward-forged cursor clamps to Ch.0 and leaks 0 unread canary!
    let ctx_rpc: Value = ro_mcp
        .post_json(
            "/mcp",
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": "lumi_get_fenced_context",
                    "arguments": {
                        "document_id": "doc_alice_book",
                        "max_cursor": {
                            "chapter_index": 1,
                            "block_index": 0,
                            "sentence_index": 0,
                            "scroll_ratio": 1.0,
                            "revision_id": "rev_http_m5_1"
                        }
                    }
                }
            }),
            StatusCode::OK,
        )
        .await;
    let ctx_text = ctx_rpc["result"]["content"][0]["text"]
        .as_str()
        .expect("tool text");
    assert!(ctx_text.contains("lovely garden"));
    assert!(!ctx_text.contains(UNREAD_CH1_CANARY));

    // Cross-tenant probe: Alice's PAT probing Admin Zephyr's `doc_zephyr_private` sees nothing!
    let cross_tenant_rpc: Value = ro_mcp
        .post_json(
            "/mcp",
            &json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": {
                    "name": "lumi_get_fenced_context",
                    "arguments": {
                        "document_id": "doc_zephyr_private"
                    }
                }
            }),
            StatusCode::OK,
        )
        .await;
    let cross_dump = serde_json::to_string(&cross_tenant_rpc).unwrap();
    assert!(!cross_dump.contains(ZEPHYR_PRIVATE_CANARY));
    assert_eq!(cross_tenant_rpc["result"]["isError"], json!(true));

    // `ReadFencedOnly` PAT attempting `lumi_submit_proposal` is rejected (`isError: true`).
    let ro_propose: Value = ro_mcp
        .post_json(
            "/mcp",
            &json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": {
                    "name": "lumi_submit_proposal",
                    "arguments": {
                        "proposal_kind": "note",
                        "title": "Garden Note",
                        "summary_md": "Alice saw the garden.",
                        "document_id": "doc_alice_book",
                        "command": {
                            "op": "propose_synthesis_note",
                            "title": "Garden Note",
                            "note_kind": "synthesis",
                            "markdown": "Alice peered into the lovely garden."
                        }
                    }
                }
            }),
            StatusCode::OK,
        )
        .await;
    assert_eq!(ro_propose["result"]["isError"], json!(true));

    // Verify Honest Reading State (F5): `is_read` is STILL false and cursor is unchanged!
    let alice_doc: DocumentView = decode_json(
        member_api.get("/documents/detail?id=doc_alice_book").await,
        StatusCode::OK,
    )
    .await;
    assert!(
        !alice_doc.state.is_read,
        "MCP reads must never mark document read"
    );
    assert_eq!(
        alice_doc.state.cursor.as_ref().map(|c| c.chapter_index),
        Some(0)
    );

    // 4. Mint `ReadAndPropose` PAT, submit a clean proposal, confirm via human session, then revoke PAT!
    let rw_pat: CreateMcpTokenResponse = member_api
        .post_json(
            "/auth/mcp-tokens",
            &CreateMcpTokenRequest {
                label: "Cursor Read+Propose".to_owned(),
                scope: McpAccessScope::ReadAndPropose,
                expires_in_days: Some(7),
            },
            StatusCode::OK,
        )
        .await;
    let rw_mcp = app.api(Some(&rw_pat.plaintext_token));
    let rw_propose: Value = rw_mcp
        .post_json(
            "/mcp",
            &json!({
                "jsonrpc": "2.0",
                "id": 20,
                "method": "tools/call",
                "params": {
                    "name": "lumi_submit_proposal",
                    "arguments": {
                        "proposal_kind": AgentProposalKind::Note,
                        "title": "Garden Synthesis",
                        "summary_md": "Fenced note on Chapter I",
                        "document_id": "doc_alice_book",
                        "command": {
                            "op": "propose_synthesis_note",
                            "title": "Garden Synthesis",
                            "note_kind": "synthesis",
                            "markdown": "Alice peered into the lovely garden through the tiny doorway."
                        }
                    }
                }
            }),
            StatusCode::OK,
        )
        .await;
    assert_eq!(
        rw_propose["result"]["isError"],
        json!(false),
        "unexpected proposal error: {rw_propose}"
    );
    let prop_json: Value = serde_json::from_str(
        rw_propose["result"]["content"][0]["text"]
            .as_str()
            .expect("proposal json"),
    )
    .unwrap();
    let proposal_id = prop_json["id"].as_str().expect("proposal id");
    assert_eq!(prop_json["state"], json!("needs_confirmation"));
    assert_eq!(prop_json["proposer_kind"], json!("mcp"));

    let confirmed: CommitBatchResponse = member_api
        .post_json(
            &format!("/synthesis/proposals/{proposal_id}/confirm"),
            &json!({}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(confirmed.applied_events.len(), 1);
    let graph: KnowledgeGraphSnapshot =
        decode_json(member_api.get("/synthesis/graph").await, StatusCode::OK).await;
    assert_eq!(graph.notes.len(), 1);

    // Revoking the PAT immediately blocks subsequent `/api/v1/mcp` calls with 401!
    let revoked_ok: bool = decode_json(
        member_api
            .delete(&format!("/auth/mcp-tokens/{}", rw_pat.token.id))
            .await,
        StatusCode::OK,
    )
    .await;
    assert!(revoked_ok);
    let after_revoke = rw_mcp
        .post(
            "/mcp",
            &json!({ "jsonrpc": "2.0", "id": 21, "method": "ping" }),
        )
        .await;
    assert_status(after_revoke, StatusCode::UNAUTHORIZED).await;

    // 5. Online Hot Backup Self-Check: Member forbidden (403), Admin succeeds (200) with zero leftover temp dirs!
    assert_status(
        member_api
            .post("/maintenance/backup-selfcheck", &json!({}))
            .await,
        StatusCode::FORBIDDEN,
    )
    .await;
    let backup_rep: BackupVerifyReport = admin_api
        .post_json("/maintenance/backup-selfcheck", &json!({}), StatusCode::OK)
        .await;
    assert!(backup_rep.ok);
    assert!(backup_rep.documents_count >= 1);

    let backups_dir = app.dir.path().join("backups");
    let remaining: Vec<_> = fs::read_dir(&backups_dir)
        .expect("read backups dir")
        .filter_map(Result::ok)
        .collect();
    assert!(
        remaining.is_empty(),
        "CleanupDir RAII guard must leave zero leftover .selfcheck-* directories, found: {remaining:?}"
    );
}

#[tokio::test]
async fn gate2_med1_inflight_mcp_request_aborts_on_pat_revocation_without_side_effects() {
    let app = TestApp::new();
    let (_admin, member) = app.setup_admin_and_member().await;
    let member_api = app.api(Some(&member.session_token));

    seed_two_chapter_book(
        &member_api,
        "doc_alice_inflight",
        "Alice watches the quiet lantern beside the calm harbor pier.",
        &format!("Unread epilogue containing {UNREAD_CH1_CANARY}."),
    )
    .await;

    let _mcp_grant: AiEgressGrant = member_api
        .post_json(
            "/ai/egress-grants",
            &UpsertAiEgressGrantRequest {
                provider_id: "mcp_external".to_owned(),
                scope_kind: EgressScopeKind::All,
                scope_id: None,
                allow_metadata: true,
                allow_body: true,
                expires_in_hours: Some(24),
            },
            StatusCode::OK,
        )
        .await;

    let rw_pat: CreateMcpTokenResponse = member_api
        .post_json(
            "/auth/mcp-tokens",
            &CreateMcpTokenRequest {
                label: "Inflight Revoke PAT".to_owned(),
                scope: McpAccessScope::ReadAndPropose,
                expires_in_days: Some(7),
            },
            StatusCode::OK,
        )
        .await;

    let payload = Bytes::from(
        serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": {
                "name": "lumi_submit_proposal",
                "arguments": {
                    "proposal_kind": AgentProposalKind::Note,
                    "title": "Revoked Inflight Note",
                    "summary_md": "Must never be inserted after PAT revocation.",
                    "document_id": "doc_alice_inflight",
                    "command": {
                        "op": "propose_synthesis_note",
                        "title": "Revoked Inflight Note",
                        "note_kind": "synthesis",
                        "markdown": "Alice watches the quiet lantern."
                    }
                }
            }
        }))
        .expect("serialize proposal rpc"),
    );

    let (body_polled_tx, body_polled_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<Bytes>();
    let stream =
        futures_util::stream::unfold(Some((body_polled_tx, release_rx)), |state| async move {
            let (polled_tx, rx) = state?;
            // Signal once mcp_http_handler passed initial PAT auth + rate limit and started
            // reading the streaming request body.
            let _ = polled_tx.send(());
            let chunk = rx.await.ok()?;
            Some((Ok::<Bytes, std::io::Error>(chunk), None))
        });

    let router = app.router.clone();
    let pat_header = format!("Bearer {}", rw_pat.plaintext_token);
    let inflight = tokio::spawn(async move {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/mcp")
            .header(header::AUTHORIZATION, pat_header)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from_stream(stream))
            .expect("build streaming MCP request");
        router.oneshot(req).await.expect("serve streaming request")
    });

    body_polled_rx
        .await
        .expect("handler must pass initial PAT auth and poll request body");

    let revoked_ok: bool = decode_json(
        member_api
            .delete(&format!("/auth/mcp-tokens/{}", rw_pat.token.id))
            .await,
        StatusCode::OK,
    )
    .await;
    assert!(revoked_ok, "expected PAT revocation to return true");

    release_tx
        .send(payload)
        .expect("release streaming body chunk");
    let resp = inflight.await.expect("join inflight MCP request");
    assert_status(resp, StatusCode::UNAUTHORIZED).await;

    let tenant = app.state.tenant(&member.user.id).expect("member tenant");
    assert_eq!(
        tenant.mcp_semaphore.available_permits(),
        4,
        "MED-7 per-tenant MCP semaphore must release all 4 permits after request completion"
    );
    let proposals = lumi_core::agent::FencedStoreView::new(&tenant.store)
        .list_agent_proposals(None)
        .expect("list tenant proposals");
    assert!(
        proposals.is_empty(),
        "revoked in-flight PAT must insert zero proposals, found: {proposals:?}"
    );
}
