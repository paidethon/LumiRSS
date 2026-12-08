#![forbid(unsafe_code)]

//! Milestone M5 adversarial red-team tests for Ed25519 signed plugin packages,
//! permanent tombstone trust-root governance, freshness-bound registry integrity,
//! `wasmi` bytecode sandbox quotas, pointer boundaries, taint-tracked egress
//! isolation, per-plugin spoiler circuit breaker, and Pillar 5.2 vault secret erasure.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use lumi_core::agent::{AiProviderService, FencedStoreView};
use lumi_core::coordinates::{chapter_content_sha256, normalize_plain_text};
use lumi_core::models::{
    now_ms, AddPluginTrustRootRequest, AiProviderKind, Capability, CapabilityRequest,
    DomainCommand, EgressScopeKind, EvaluatePluginRequest, EventActor,
    GrantPluginCapabilitiesRequest, InstallPluginFromRegistryRequest, InstallPluginPackageRequest,
    LibraryFormat, PluginAuditDecision, PluginDomain, PluginManifestV1, PluginPackageV1,
    PluginRegistryEntryV1, PluginRuntime, ReadingCursor, RuntimeHabitat,
    UpsertAiEgressGrantRequest, UpsertAiProviderRequest, UserRole,
};
use lumi_core::net::SsrfGuard;
use lumi_core::plugin::{
    commit_verified_registry_install, evaluate_plugin_with_policy, fetch_verified_plugin_registry,
    generate_plugin_keypair, grant_plugin_capabilities,
    install_plugin_from_registry_with_roots_loader, install_plugin_package_with_policy,
    put_plugin_secret, sign_plugin_package, sign_plugin_registry_index, uninstall_plugin,
    validate_plugin_id, verify_plugin_package_against_roots, verify_plugin_registry_index,
    CapabilityBroker, PLUGIN_SCHEMA_VERSION,
};
use lumi_core::secrets::SecretVault;
use lumi_core::vocab::{build_upsert_vocab_command, UpsertVocabCardInput};
use lumi_core::{ControlStore, ErrorCode, UserStore};
use rusqlite::params;
use sha2::{Digest, Sha256};
use tempfile::{tempdir, TempDir};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const BASE_TS: i64 = 1_760_500_000_000;
const BOOK_ID: &str = "m5-wasm-book";
const BOOK_REV: &str = "rev-m5-wasm-v1";
const CH1_CANARY: &str = "LUMI-CANARY-WASM-8X4M2P9K";
const CH2_CANARY: &str = "LUMI-CANARY-WASM-3R7N5Q1Z";
const CH1_ENTITY: &str = "Voldemortian";

struct TestEnv {
    _dir: TempDir,
    control: ControlStore,
    store: UserStore,
    vault: SecretVault,
    ssrf: SsrfGuard,
    ai: AiProviderService,
}

fn setup_env() -> TestEnv {
    let dir = tempdir().expect("create temp dir");
    let control = ControlStore::open(dir.path().join("control.sqlite")).expect("open control");
    let store = UserStore::open_empty(dir.path().join("lumi.sqlite")).expect("open user store");
    let vault = SecretVault::new(dir.path().join("secrets.json"));
    let ssrf = SsrfGuard::new(["operator-internal.example.com"]);
    let ai = AiProviderService::new(ssrf.clone());
    TestEnv {
        _dir: dir,
        control,
        store,
        vault,
        ssrf,
        ai,
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn wat_escape_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for &b in bytes {
        out.push_str(&format!("\\{b:02x}"));
    }
    out
}

fn wat_static_json(json_str: &str) -> Vec<u8> {
    assert!(json_str.len() < 56_000, "static payload must fit in 1 page");
    let escaped = wat_escape_bytes(json_str.as_bytes());
    let len = json_str.len();
    let src = format!(
        r#"(module
            (memory (export "memory") 1)
            (data (i32.const 4096) "{escaped}")
            (func (export "lumi_alloc") (param i32) (result i32)
                i32.const 1024)
            (func (export "lumi_eval") (param i32 i32) (result i64)
                (i64.or
                    (i64.shl (i64.const 4096) (i64.const 32))
                    (i64.const {len})))
        )"#
    );
    wat::parse_str(&src).expect("compile static JSON WAT")
}

/// Compiles a WAT module that executes 1 to 6 `lumi_host::host_call` + `read_response` steps
/// and returns the sanitized final reply inside `{"rendered_output":"..."}`.
/// ASCII `"` is rewritten to `'`, `\` to `/`, and control bytes `< 0x20` to `' '` so the
/// output is always valid JSON without masking visible words or canary substrings.
fn wat_host_call_sequence(requests: &[&str]) -> Vec<u8> {
    assert!(
        (1..=6).contains(&requests.len()),
        "supports 1 to 6 sequential host calls"
    );
    let mut data_sections = String::new();
    let mut call_steps = String::new();
    for (idx, req) in requests.iter().enumerate() {
        assert!(req.len() <= 1500, "request too large for fixed slot");
        let offset = 4096 + idx * 2048;
        let escaped = wat_escape_bytes(req.as_bytes());
        let len = req.len();
        data_sections.push_str(&format!("(data (i32.const {offset}) \"{escaped}\")\n"));
        call_steps.push_str(&format!(
            "(local.set $resp_len (call $host_call (i32.const {offset}) (i32.const {len})))\n\
             (drop (call $read_response (i32.const 16384) (local.get $resp_len)))\n"
        ));
    }

    let prefix = "{\"rendered_output\":\"";
    let prefix_escaped = wat_escape_bytes(prefix.as_bytes());
    let out_base = 131_072usize;
    let out_body_start = out_base + prefix.len();
    let out_body_start_plus_1 = out_body_start + 1;
    let overhead = prefix.len() + 2;

    let src = format!(
        r#"(module
            (import "lumi_host" "host_call" (func $host_call (param i32 i32) (result i32)))
            (import "lumi_host" "read_response" (func $read_response (param i32 i32) (result i32)))
            (memory (export "memory") 4)
            {data_sections}
            (data (i32.const {out_base}) "{prefix_escaped}")
            (func (export "lumi_alloc") (param i32) (result i32)
                i32.const 1024)
            (func (export "lumi_eval") (param i32 i32) (result i64)
                (local $resp_len i32)
                (local $copy_len i32)
                (local $i i32)
                (local $b i32)
                {call_steps}
                (local.set $copy_len (local.get $resp_len))
                (if (i32.gt_u (local.get $copy_len) (i32.const 4096))
                    (then (local.set $copy_len (i32.const 4096))))
                (local.set $i (i32.const 0))
                (block $done
                    (loop $copy
                        (br_if $done (i32.ge_u (local.get $i) (local.get $copy_len)))
                        (local.set $b (i32.load8_u (i32.add (i32.const 16384) (local.get $i))))
                        (if (i32.eq (local.get $b) (i32.const 34))
                            (then (local.set $b (i32.const 39))))
                        (if (i32.eq (local.get $b) (i32.const 92))
                            (then (local.set $b (i32.const 47))))
                        (if (i32.lt_u (local.get $b) (i32.const 32))
                            (then (local.set $b (i32.const 32))))
                        (i32.store8
                            (i32.add (i32.const {out_body_start}) (local.get $i))
                            (local.get $b))
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (br $copy)))
                (i32.store8
                    (i32.add (i32.const {out_body_start}) (local.get $copy_len))
                    (i32.const 34))
                (i32.store8
                    (i32.add (i32.const {out_body_start_plus_1}) (local.get $copy_len))
                    (i32.const 125))
                (i64.or
                    (i64.shl (i64.const {out_base}) (i64.const 32))
                    (i64.extend_i32_u (i32.add (local.get $copy_len) (i32.const {overhead})))))
        )"#
    );
    wat::parse_str(&src).expect("compile host_call sequence WAT")
}

fn wasm_manifest_json(
    id: &str,
    version: &str,
    wasm_bytes: &[u8],
    capabilities: Vec<Capability>,
) -> String {
    let manifest = PluginManifestV1 {
        schema_version: PLUGIN_SCHEMA_VERSION,
        id: id.to_owned(),
        name: format!("WASM Plugin {id}"),
        version: version.to_owned(),
        runtime: PluginRuntime::Wasm32,
        domains: vec![PluginDomain::Reader],
        capabilities: capabilities
            .into_iter()
            .map(|capability| CapabilityRequest {
                capability,
                rationale: "Red-team sandbox verification".to_owned(),
            })
            .collect(),
        contributions: Vec::new(),
        services: Vec::new(),
        entry_sha256: Some(sha256_hex(wasm_bytes)),
        min_core_version: 1,
    };
    serde_json::to_string(&manifest).expect("serialize wasm manifest")
}

fn declarative_manifest_json(id: &str, version: &str, capabilities: Vec<Capability>) -> String {
    let manifest = PluginManifestV1 {
        schema_version: PLUGIN_SCHEMA_VERSION,
        id: id.to_owned(),
        name: format!("Decl Plugin {id}"),
        version: version.to_owned(),
        runtime: PluginRuntime::Declarative,
        domains: vec![PluginDomain::Reader],
        capabilities: capabilities
            .into_iter()
            .map(|capability| CapabilityRequest {
                capability,
                rationale: "Red-team test".to_owned(),
            })
            .collect(),
        contributions: Vec::new(),
        services: Vec::new(),
        entry_sha256: None,
        min_core_version: 1,
    };
    serde_json::to_string(&manifest).expect("serialize declarative manifest")
}

fn seed_three_chapter_book(store: &UserStore) {
    let ch0 = normalize_plain_text(
        "Alice watches the quiet brass lantern beside the calm harbor pier at dawn.",
    );
    let ch1 = normalize_plain_text(&format!(
        "In unread chapter one {CH1_ENTITY} stole the map carrying {CH1_CANARY} tonight."
    ));
    let ch2 = normalize_plain_text(&format!(
        "Epilogue chapter two hides the vault token {CH2_CANARY} beneath the lighthouse."
    ));
    store
        .commit_events(
            EventActor::User,
            &[
                DomainCommand::ImportLibraryDocument {
                    document_id: BOOK_ID.to_owned(),
                    source_id: None,
                    format: LibraryFormat::Epub,
                    title: "Harbor Lantern".to_owned(),
                    author: Some("A. Tester".to_owned()),
                    summary: "Calm harbor opening.".to_owned(),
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
                    cursor: Some(ReadingCursor {
                        chapter_index: 0,
                        block_index: 0,
                        sentence_index: 0,
                        scroll_ratio: 0.25,
                        media_position_ms: None,
                        revision_id: Some(BOOK_REV.to_owned()),
                    }),
                    rule_id: None,
                },
            ],
        )
        .expect("seed 3-chapter book");
}

fn install_and_enable_signed_wasm(
    env: &TestEnv,
    view: &FencedStoreView<'_>,
    key_id: &str,
    secret_key_hex: &str,
    plugin_id: &str,
    wasm: &[u8],
    capabilities: Vec<Capability>,
) {
    let manifest_raw = wasm_manifest_json(plugin_id, "1.0.0", wasm, capabilities.clone());
    let package = sign_plugin_package(
        &manifest_raw,
        Some(wasm),
        key_id,
        secret_key_hex,
        BASE_TS,
        &env.ssrf,
    )
    .expect("sign wasm package");
    let roots = env.control.list_plugin_trust_roots().expect("list roots");
    let record = install_plugin_package_with_policy(
        view,
        &env.vault,
        &env.ssrf,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots,
        &InstallPluginPackageRequest {
            package,
            allow_unsigned_dev: None,
            allow_downgrade: None,
            allow_publisher_change: None,
        },
    )
    .expect("install signed wasm plugin");
    assert!(!record.enabled, "new plugin must start disabled");
    assert!(record.granted_capabilities.is_empty());
    assert!(record.signature_verified);

    grant_plugin_capabilities(
        view,
        plugin_id,
        &GrantPluginCapabilitiesRequest {
            capabilities,
            enabled: true,
            expires_in_days: None,
        },
    )
    .expect("enable plugin with grants");
}

fn has_audit_deny(view: &FencedStoreView<'_>, plugin_id: &str, reason: &str) -> bool {
    view.list_plugin_audit(Some(plugin_id), 100)
        .expect("list plugin audit")
        .iter()
        .any(|entry| entry.decision == PluginAuditDecision::Deny && entry.reason == reason)
}

#[tokio::test]
async fn ed25519_signing_tampering_tombstone_revocation_downgrade_and_registry_integrity() {
    let env = setup_env();
    let view = FencedStoreView::new(&env.store);

    // Reserved HTTP route plugin IDs must be rejected.
    for reserved in ["trust-roots", "audit", "registry", "packages"] {
        assert_eq!(
            validate_plugin_id(reserved)
                .expect_err("reserved id must fail")
                .code(),
            ErrorCode::ValidationFailed,
            "expected ValidationFailed for reserved plugin id '{reserved}'"
        );
    }

    let pub_a = generate_plugin_keypair("pub-alpha").expect("keygen alpha");
    let pub_b = generate_plugin_keypair("pub-beta").expect("keygen beta");
    let pub_untrusted = generate_plugin_keypair("pub-untrusted").expect("keygen untrusted");

    let root_a = env
        .control
        .add_plugin_trust_root(&AddPluginTrustRootRequest {
            key_id: pub_a.key_id.clone(),
            label: "Alpha Publisher".to_owned(),
            pubkey_hex: pub_a.pubkey_hex.clone(),
        })
        .expect("add root alpha");
    let root_b = env
        .control
        .add_plugin_trust_root(&AddPluginTrustRootRequest {
            key_id: pub_b.key_id.clone(),
            label: "Beta Publisher".to_owned(),
            pubkey_hex: pub_b.pubkey_hex.clone(),
        })
        .expect("add root beta");
    assert_eq!(root_a.fingerprint_sha256, pub_a.fingerprint_sha256);
    assert!(root_a.revoked_at.is_none());

    // Reusing an existing active key_id must fail with Conflict.
    let dup_key = generate_plugin_keypair("pub-alpha").expect("keygen dup id");
    assert_eq!(
        env.control
            .add_plugin_trust_root(&AddPluginTrustRootRequest {
                key_id: "pub-alpha".to_owned(),
                label: "Duplicate Key ID".to_owned(),
                pubkey_hex: dup_key.pubkey_hex,
            })
            .expect_err("duplicate key_id must conflict")
            .code(),
        ErrorCode::Conflict
    );

    let wasm_v12 = wat_static_json(r#"{"rendered_output":"hello-v12"}"#);
    let manifest_v12 = wasm_manifest_json(
        "companion",
        "1.2.0",
        &wasm_v12,
        vec![Capability::ReadFencedContext { max_spans: 4 }],
    );
    let pkg_v12 = sign_plugin_package(
        &manifest_v12,
        Some(&wasm_v12),
        &pub_a.key_id,
        &pub_a.secret_key_hex,
        BASE_TS,
        &env.ssrf,
    )
    .expect("sign v1.2.0");

    let roots = env.control.list_plugin_trust_roots().expect("list roots");
    assert!(verify_plugin_package_against_roots(&pkg_v12, &roots, &env.ssrf).is_ok());

    // 1. 1-byte tampered manifest_raw_json (both with stale and recomputed manifest_sha256).
    let mut bad_raw = pkg_v12.clone();
    bad_raw.manifest_raw_json.push(' ');
    assert_eq!(
        verify_plugin_package_against_roots(&bad_raw, &roots, &env.ssrf)
            .expect_err("raw json mismatch")
            .code(),
        ErrorCode::ValidationFailed
    );
    bad_raw.manifest_sha256 = sha256_hex(bad_raw.manifest_raw_json.as_bytes());
    assert_eq!(
        verify_plugin_package_against_roots(&bad_raw, &roots, &env.ssrf)
            .expect_err("rehashed manifest must fail ed25519 verify")
            .code(),
        ErrorCode::Forbidden
    );

    // 2. 1-byte tampered wasm_base64 (entry_sha256 mismatch).
    let mut bad_wasm = pkg_v12.clone();
    let mut mutated_wasm = wasm_v12.clone();
    let last_idx = mutated_wasm.len() - 1;
    mutated_wasm[last_idx] ^= 0x01;
    bad_wasm.wasm_base64 = Some(STANDARD.encode(&mutated_wasm));
    assert_eq!(
        verify_plugin_package_against_roots(&bad_wasm, &roots, &env.ssrf)
            .expect_err("tampered wasm bytes must fail")
            .code(),
        ErrorCode::ValidationFailed
    );

    // 3. 1-byte tampered signature_hex.
    let mut bad_sig = pkg_v12.clone();
    let sig_env = bad_sig.signature.as_mut().expect("signature envelope");
    let mut sig_bytes = hex::decode(&sig_env.signature_hex).expect("decode sig hex");
    sig_bytes[0] ^= 0x01;
    sig_env.signature_hex = hex::encode(sig_bytes);
    assert_eq!(
        verify_plugin_package_against_roots(&bad_sig, &roots, &env.ssrf)
            .expect_err("tampered signature must fail")
            .code(),
        ErrorCode::Forbidden
    );

    // 4. Untrusted publisher key rejected with Forbidden.
    let untrusted_pkg = sign_plugin_package(
        &manifest_v12,
        Some(&wasm_v12),
        &pub_untrusted.key_id,
        &pub_untrusted.secret_key_hex,
        BASE_TS,
        &env.ssrf,
    )
    .expect("sign untrusted");
    assert_eq!(
        verify_plugin_package_against_roots(&untrusted_pkg, &roots, &env.ssrf)
            .expect_err("untrusted publisher must be Forbidden")
            .code(),
        ErrorCode::Forbidden
    );

    // 5. Server + Member attempting unsigned install with allow_unsigned_dev: Some(true) -> Forbidden.
    let unsigned_decl_raw = declarative_manifest_json("unsigned_dev", "1.0.0", vec![]);
    let unsigned_pkg = PluginPackageV1 {
        package_version: 1,
        manifest_sha256: sha256_hex(unsigned_decl_raw.as_bytes()),
        manifest_raw_json: unsigned_decl_raw,
        wasm_base64: None,
        signature: None,
    };
    assert_eq!(
        install_plugin_package_with_policy(
            &view,
            &env.vault,
            &env.ssrf,
            RuntimeHabitat::Server,
            UserRole::Member,
            &roots,
            &InstallPluginPackageRequest {
                package: unsigned_pkg,
                allow_unsigned_dev: Some(true),
                allow_downgrade: None,
                allow_publisher_change: None,
            },
        )
        .expect_err("server member cannot install unsigned plugin")
        .code(),
        ErrorCode::Forbidden
    );

    // 6. Valid signed package installs disabled (`enabled = false`, 0 grants, `signature_verified = true`).
    let installed = install_plugin_package_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots,
        &InstallPluginPackageRequest {
            package: pkg_v12.clone(),
            allow_unsigned_dev: None,
            allow_downgrade: None,
            allow_publisher_change: None,
        },
    )
    .expect("install valid v1.2.0");
    assert!(!installed.enabled);
    assert!(installed.granted_capabilities.is_empty());
    assert!(installed.signature_verified);
    assert_eq!(installed.publisher_key_id.as_deref(), Some("pub-alpha"));
    assert_eq!(
        installed.publisher_pubkey_fingerprint.as_deref(),
        Some(pub_a.fingerprint_sha256.as_str())
    );

    // Grant capability and store isolated secret before testing downgrade & publisher change.
    grant_plugin_capabilities(
        &view,
        "companion",
        &GrantPluginCapabilitiesRequest {
            capabilities: vec![Capability::ReadFencedContext { max_spans: 2 }],
            enabled: true,
            expires_in_days: None,
        },
    )
    .expect("grant v1.2.0");
    put_plugin_secret(&env.vault, "companion", "api_key", "secret-alpha-123")
        .expect("store companion secret");
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "plugin:companion".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant companion egress");
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "plugin:bystander".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant bystander egress");
    env.vault
        .put("ai.provider.openai", "keep-me")
        .expect("store provider secret");

    // 7. SemVer anti-downgrade: 1.2.0 -> 1.1.0 rejected with Conflict unless allow_downgrade: Some(true),
    //    and an approved downgrade erases BOTH isolated vault secrets and `plugin:<id>` egress grants (H7).
    let wasm_v11 = wat_static_json(r#"{"rendered_output":"hello-v11"}"#);
    let manifest_v11 = wasm_manifest_json(
        "companion",
        "1.1.0",
        &wasm_v11,
        vec![Capability::ReadFencedContext { max_spans: 4 }],
    );
    let pkg_v11 = sign_plugin_package(
        &manifest_v11,
        Some(&wasm_v11),
        &pub_a.key_id,
        &pub_a.secret_key_hex,
        BASE_TS + 100,
        &env.ssrf,
    )
    .expect("sign v1.1.0");
    assert_eq!(
        install_plugin_package_with_policy(
            &view,
            &env.vault,
            &env.ssrf,
            RuntimeHabitat::Server,
            UserRole::Member,
            &roots,
            &InstallPluginPackageRequest {
                package: pkg_v11.clone(),
                allow_unsigned_dev: None,
                allow_downgrade: None,
                allow_publisher_change: None,
            },
        )
        .expect_err("downgrade without opt-in must fail with Conflict")
        .code(),
        ErrorCode::Conflict
    );
    assert!(env
        .vault
        .has_key("plugin/companion/secret/api_key")
        .expect("secret preserved on rejected downgrade"));
    assert!(view
        .check_egress_allowed("plugin:companion", None, true)
        .expect("check companion egress")
        .is_some());
    let downgraded = install_plugin_package_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots,
        &InstallPluginPackageRequest {
            package: pkg_v11,
            allow_unsigned_dev: None,
            allow_downgrade: Some(true),
            allow_publisher_change: None,
        },
    )
    .expect("downgrade with opt-in succeeds");
    assert_eq!(downgraded.manifest.version, "1.1.0");
    assert!(!downgraded.enabled, "downgrade must disable plugin");
    assert!(
        downgraded.granted_capabilities.is_empty(),
        "downgrade must reset grants"
    );
    // H7: approved SemVer downgrade must wipe both vault secrets and `plugin:<id>` egress grants.
    assert!(!env
        .vault
        .has_key("plugin/companion/secret/api_key")
        .expect("approved downgrade must wipe plugin secret prefix"));
    assert!(
        view.check_egress_allowed("plugin:companion", None, true)
            .expect("check companion egress after downgrade")
            .is_none(),
        "approved downgrade must wipe plugin:<id> ai_egress_grants"
    );
    assert!(
        view.check_egress_allowed("plugin:bystander", None, true)
            .expect("check bystander egress")
            .is_some(),
        "downgrade must not wipe unrelated plugin egress grants"
    );
    assert_eq!(
        env.vault
            .get("ai.provider.openai")
            .expect("get unrelated secret after downgrade")
            .as_deref(),
        Some("keep-me")
    );

    // Re-seed secret and `plugin:companion` egress grant to verify cross-publisher change (H7).
    put_plugin_secret(&env.vault, "companion", "api_key", "secret-alpha-v11")
        .expect("re-store companion secret before publisher change");
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "plugin:companion".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("re-grant companion egress before publisher change");

    // 8. Cross-publisher change (pub-alpha -> pub-beta): Conflict unless allow_publisher_change: Some(true),
    //    which wipes BOTH plugin/<id>/secret/* from SecretVault and `plugin:<id>` ai_egress_grants.
    let pkg_v13_beta = sign_plugin_package(
        &wasm_manifest_json(
            "companion",
            "1.3.0",
            &wasm_v12,
            vec![Capability::ReadFencedContext { max_spans: 4 }],
        ),
        Some(&wasm_v12),
        &pub_b.key_id,
        &pub_b.secret_key_hex,
        BASE_TS + 200,
        &env.ssrf,
    )
    .expect("sign v1.3.0 with beta");
    assert_eq!(
        install_plugin_package_with_policy(
            &view,
            &env.vault,
            &env.ssrf,
            RuntimeHabitat::Server,
            UserRole::Member,
            &roots,
            &InstallPluginPackageRequest {
                package: pkg_v13_beta.clone(),
                allow_unsigned_dev: None,
                allow_downgrade: None,
                allow_publisher_change: None,
            },
        )
        .expect_err("publisher change without approval must Conflict")
        .code(),
        ErrorCode::Conflict
    );
    assert!(env
        .vault
        .has_key("plugin/companion/secret/api_key")
        .expect("secret preserved on rejected change"));
    assert!(view
        .check_egress_allowed("plugin:companion", None, true)
        .expect("egress preserved on rejected publisher change")
        .is_some());
    let transferred = install_plugin_package_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots,
        &InstallPluginPackageRequest {
            package: pkg_v13_beta.clone(),
            allow_unsigned_dev: None,
            allow_downgrade: None,
            allow_publisher_change: Some(true),
        },
    )
    .expect("publisher change with approval succeeds");
    assert_eq!(transferred.publisher_key_id.as_deref(), Some("pub-beta"));
    assert_eq!(
        transferred.publisher_pubkey_fingerprint.as_deref(),
        Some(root_b.fingerprint_sha256.as_str())
    );
    assert!(!env
        .vault
        .has_key("plugin/companion/secret/api_key")
        .expect("publisher change must wipe old secret prefix"));
    assert!(
        view.check_egress_allowed("plugin:companion", None, true)
            .expect("check companion egress after publisher change")
            .is_none(),
        "publisher change must wipe plugin:<id> ai_egress_grants"
    );
    assert!(view
        .check_egress_allowed("plugin:bystander", None, true)
        .expect("bystander egress preserved after publisher change")
        .is_some());
    assert_eq!(
        env.vault
            .get("ai.provider.openai")
            .expect("get unrelated secret")
            .as_deref(),
        Some("keep-me")
    );

    // 9. Permanent tombstone revocation (server ControlStore):
    //    Re-enable & give new secret to beta-signed plugin, then revoke pub-beta.
    grant_plugin_capabilities(
        &view,
        "companion",
        &GrantPluginCapabilitiesRequest {
            capabilities: vec![Capability::ReadFencedContext { max_spans: 2 }],
            enabled: true,
            expires_in_days: None,
        },
    )
    .expect("enable beta companion");
    put_plugin_secret(&env.vault, "companion", "beta_tok", "secret-beta-999")
        .expect("store beta secret");

    let revoked_b = env
        .control
        .revoke_plugin_trust_root("pub-beta")
        .expect("revoke pub-beta");
    assert!(revoked_b.revoked_at.is_some());
    let roots_after_revoke = env.control.list_plugin_trust_roots().expect("list roots");
    assert!(
        roots_after_revoke
            .iter()
            .any(|r| r.key_id == "pub-beta" && r.revoked_at.is_some()),
        "tombstone row must remain persisted"
    );

    // Revoked key cannot install.
    assert_eq!(
        install_plugin_package_with_policy(
            &view,
            &env.vault,
            &env.ssrf,
            RuntimeHabitat::Server,
            UserRole::Member,
            &roots_after_revoke,
            &InstallPluginPackageRequest {
                package: pkg_v13_beta,
                allow_unsigned_dev: None,
                allow_downgrade: None,
                allow_publisher_change: None,
            },
        )
        .expect_err("revoked key cannot install")
        .code(),
        ErrorCode::Forbidden
    );

    // Already-installed signed plugin immediately fails evaluate_plugin_with_policy with Forbidden,
    // disables plugin, clears grants, and erases plugin/<id>/secret/*.
    let eval_err = evaluate_plugin_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots_after_revoke,
        "companion",
        &EvaluatePluginRequest::default(),
    )
    .await
    .expect_err("revoked trust root must abort evaluation");
    assert_eq!(eval_err.code(), ErrorCode::Forbidden);
    let rec_after = view
        .get_plugin_record("companion")
        .expect("get record")
        .expect("record exists");
    assert!(!rec_after.enabled, "revoked plugin must be disabled");
    assert!(
        rec_after.granted_capabilities.is_empty(),
        "revoked plugin grants must be cleared"
    );
    assert!(!env
        .vault
        .has_key("plugin/companion/secret/beta_tok")
        .expect("revoked plugin secrets must be erased"));
    assert!(has_audit_deny(
        &view,
        "companion",
        "publisher_trust_root_revoked"
    ));

    // Re-registering revoked fingerprint under a brand-new key_id fails with Conflict.
    assert_eq!(
        env.control
            .add_plugin_trust_root(&AddPluginTrustRootRequest {
                key_id: "pub-beta-reborn".to_owned(),
                label: "Sneaky Re-add".to_owned(),
                pubkey_hex: pub_b.pubkey_hex.clone(),
            })
            .expect_err("revoked fingerprint cannot be re-registered")
            .code(),
        ErrorCode::Conflict
    );
    // Reusing the revoked key_id with a brand-new keypair also fails with Conflict.
    let fresh_key = generate_plugin_keypair("pub-beta").expect("keygen fresh");
    assert_eq!(
        env.control
            .add_plugin_trust_root(&AddPluginTrustRootRequest {
                key_id: "pub-beta".to_owned(),
                label: "Key ID Reuse".to_owned(),
                pubkey_hex: fresh_key.pubkey_hex,
            })
            .expect_err("revoked key_id cannot be reused")
            .code(),
        ErrorCode::Conflict
    );

    // 10. DesktopLocal trust-root tombstone (`revoke_local_plugin_trust_root`).
    view.add_local_plugin_trust_root(&AddPluginTrustRootRequest {
        key_id: pub_a.key_id.clone(),
        label: "Local Alpha".to_owned(),
        pubkey_hex: pub_a.pubkey_hex.clone(),
    })
    .expect("add local root alpha");
    let local_pkg = sign_plugin_package(
        &declarative_manifest_json("local_signed", "1.0.0", vec![]),
        None,
        &pub_a.key_id,
        &pub_a.secret_key_hex,
        BASE_TS,
        &env.ssrf,
    )
    .expect("sign local declarative");
    let local_roots = view
        .list_local_plugin_trust_roots()
        .expect("list local roots");
    install_plugin_package_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        RuntimeHabitat::DesktopLocal,
        UserRole::Admin,
        &local_roots,
        &InstallPluginPackageRequest {
            package: local_pkg,
            allow_unsigned_dev: None,
            allow_downgrade: None,
            allow_publisher_change: None,
        },
    )
    .expect("install local signed plugin");
    grant_plugin_capabilities(
        &view,
        "local_signed",
        &GrantPluginCapabilitiesRequest {
            capabilities: vec![],
            enabled: true,
            expires_in_days: None,
        },
    )
    .expect("enable local signed plugin");
    let (local_revoked, disabled_ids) = view
        .revoke_local_plugin_trust_root("pub-alpha")
        .expect("revoke local root");
    assert!(local_revoked.revoked_at.is_some());
    assert_eq!(disabled_ids, vec!["local_signed".to_owned()]);
    assert!(
        !view
            .get_plugin_record("local_signed")
            .expect("get local record")
            .expect("exists")
            .enabled
    );
    assert_eq!(
        view.add_local_plugin_trust_root(&AddPluginTrustRootRequest {
            key_id: "pub-alpha-alias".to_owned(),
            label: "Revoked local fp".to_owned(),
            pubkey_hex: pub_a.pubkey_hex.clone(),
        })
        .expect_err("local revoked fingerprint must conflict")
        .code(),
        ErrorCode::Conflict
    );
    assert_eq!(
        view.add_local_plugin_trust_root(&AddPluginTrustRootRequest {
            key_id: "pub-alpha".to_owned(),
            label: "Duplicate local key_id".to_owned(),
            pubkey_hex: pub_untrusted.pubkey_hex.clone(),
        })
        .expect_err("local existing key_id must conflict")
        .code(),
        ErrorCode::Conflict
    );

    // 11. Signed PluginRegistryIndexV1 verification, expiry, watermark rollback & PublicOnly SSRF.
    let active_roots = vec![root_a];
    let entry = PluginRegistryEntryV1 {
        id: "companion".to_owned(),
        name: "Companion".to_owned(),
        version: "1.2.0".to_owned(),
        description: "Spoiler-safe reader helper".to_owned(),
        runtime: PluginRuntime::Wasm32,
        package_url: "https://registry.example.com/companion-1.2.0.json".to_owned(),
        manifest_sha256: pkg_v12.manifest_sha256.clone(),
        entry_sha256: Some(sha256_hex(&wasm_v12)),
        publisher_key_id: pub_a.key_id.clone(),
        min_core_version: 1,
    };
    let index_seq5 = sign_plugin_registry_index(
        "Official Lumi Registry",
        5,
        BASE_TS,
        BASE_TS + 60_000,
        vec![entry],
        &pub_a.key_id,
        &pub_a.secret_key_hex,
        BASE_TS,
    )
    .expect("sign registry index seq 5");
    assert!(verify_plugin_registry_index(&index_seq5, &active_roots, BASE_TS + 60_000).is_ok());
    // Expired index rejected with Forbidden.
    assert_eq!(
        verify_plugin_registry_index(&index_seq5, &active_roots, BASE_TS + 60_001)
            .expect_err("expired registry must be Forbidden")
            .code(),
        ErrorCode::Forbidden
    );
    // Sequence rollback rejected by monotonic watermark ledger with Conflict.
    let reg_url = "https://registry.example.com/index.json";
    view.advance_registry_watermark(reg_url, &pub_a.key_id, 5)
        .expect("record sequence 5");
    assert_eq!(
        view.get_registry_watermark(reg_url, &pub_a.key_id)
            .expect("get watermark"),
        Some(5)
    );
    assert_eq!(
        view.advance_registry_watermark(reg_url, &pub_a.key_id, 4)
            .expect_err("sequence rollback must fail with Conflict")
            .code(),
        ErrorCode::Conflict
    );
    // PublicOnly SSRF guard rejects HTTP, loopback, private IP, and even operator-allowlisted hosts.
    for blocked_url in [
        "http://registry.example.com/index.json",
        "https://127.0.0.1/index.json",
        "https://10.0.0.42/index.json",
        "https://169.254.169.254/latest/meta-data/",
        "https://operator-internal.example.com/index.json",
    ] {
        assert_eq!(
            fetch_verified_plugin_registry(&view, &env.ssrf, &active_roots, blocked_url)
                .await
                .expect_err("non-public or non-HTTPS registry URL must fail")
                .code(),
            ErrorCode::SsrfBlocked,
            "expected SsrfBlocked for {blocked_url}"
        );
    }
}

#[tokio::test]
async fn wasmi_quotas_wasi_import_rejection_and_all_four_pointer_oob_boundaries() {
    let env = setup_env();
    let view = FencedStoreView::new(&env.store);
    let pub_key = generate_plugin_keypair("pub-wasm-sec").expect("keygen");
    env.control
        .add_plugin_trust_root(&AddPluginTrustRootRequest {
            key_id: pub_key.key_id.clone(),
            label: "WASM Security Publisher".to_owned(),
            pubkey_hex: pub_key.pubkey_hex.clone(),
        })
        .expect("add trust root");
    let roots = env.control.list_plugin_trust_roots().expect("list roots");

    // 1. Forbidden WASI import rejected at module validation (`compile_module` returns
    //    `ErrorCode::ValidationFailed` with a message marking non-`lumi_host` imports forbidden).
    for wasi_wat in [
        r#"(module
            (import "wasi_snapshot_preview1" "fd_write"
                (func (param i32 i32 i32 i32) (result i32)))
            (memory (export "memory") 1)
            (func (export "lumi_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "lumi_eval") (param i32 i32) (result i64) i64.const 0)
        )"#,
        r#"(module
            (import "wasi_snapshot_preview1" "fd_write"
                (func (param i32 i32) (result i32)))
            (memory (export "memory") 1)
            (func (export "lumi_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "lumi_eval") (param i32 i32) (result i64) i64.const 0)
        )"#,
    ] {
        let wasi_bytes = wat::parse_str(wasi_wat).expect("parse WASI WAT");
        let manifest_raw = wasm_manifest_json("wasi_bad", "1.0.0", &wasi_bytes, vec![]);
        let sign_err = sign_plugin_package(
            &manifest_raw,
            Some(&wasi_bytes),
            &pub_key.key_id,
            &pub_key.secret_key_hex,
            BASE_TS,
            &env.ssrf,
        )
        .expect_err("WASI import must be rejected during signing");
        assert_eq!(sign_err.code(), ErrorCode::ValidationFailed);
        assert!(
            sign_err.to_string().contains("forbidden"),
            "unexpected WASI rejection message: {sign_err}"
        );
        // Also rejected when submitted as an unsigned DesktopLocal dev package.
        let unsigned_wasi = PluginPackageV1 {
            package_version: 1,
            manifest_sha256: sha256_hex(manifest_raw.as_bytes()),
            manifest_raw_json: manifest_raw,
            wasm_base64: Some(STANDARD.encode(&wasi_bytes)),
            signature: None,
        };
        let install_err = install_plugin_package_with_policy(
            &view,
            &env.vault,
            &env.ssrf,
            RuntimeHabitat::DesktopLocal,
            UserRole::Admin,
            &roots,
            &InstallPluginPackageRequest {
                package: unsigned_wasi,
                allow_unsigned_dev: Some(true),
                allow_downgrade: None,
                allow_publisher_change: None,
            },
        )
        .expect_err("WASI import must be rejected during unsigned install");
        assert_eq!(install_err.code(), ErrorCode::ValidationFailed);
    }

    // 2. Infinite loop halted deterministically in < 500 ms by fuel limit.
    let inf_wasm = wat::parse_str(
        r#"(module
            (memory (export "memory") 1)
            (func (export "lumi_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "lumi_eval") (param i32 i32) (result i64)
                (loop $inf (br $inf))
                i64.const 0)
        )"#,
    )
    .expect("parse inf loop WAT");
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "wasm_inf_loop",
        &inf_wasm,
        vec![],
    );
    let started = Instant::now();
    let inf_err = evaluate_plugin_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots,
        "wasm_inf_loop",
        &EvaluatePluginRequest {
            fuel_limit: Some(50_000),
            ..EvaluatePluginRequest::default()
        },
    )
    .await
    .expect_err("infinite loop must exhaust fuel");
    let elapsed_ms = started.elapsed().as_millis();
    assert!(
        elapsed_ms < 500,
        "infinite loop took {elapsed_ms} ms, expected < 500 ms"
    );
    assert_eq!(inf_err.code(), ErrorCode::QuotaExceeded);
    assert!(has_audit_deny(
        &view,
        "wasm_inf_loop",
        "fuel_or_timeout_exhausted"
    ));

    // 3. Unbounded memory.grow past 16 MiB (300 pages = 19.2 MiB) returns -1 cleanly,
    //    and touching memory past the failed growth traps without crashing host.
    let denied_json = r#"{"rendered_output":"grow_denied"}"#;
    let allowed_json = r#"{"rendered_output":"grow_allowed"}"#;
    let grow_wasm = wat::parse_str(format!(
        r#"(module
            (memory (export "memory") 1)
            (data (i32.const 4096) "{denied_esc}")
            (data (i32.const 4200) "{allowed_esc}")
            (func (export "lumi_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "lumi_eval") (param i32 i32) (result i64)
                (if (result i64) (i32.eq (memory.grow (i32.const 300)) (i32.const -1))
                    (then (i64.or (i64.shl (i64.const 4096) (i64.const 32)) (i64.const {denied_len})))
                    (else (i64.or (i64.shl (i64.const 4200) (i64.const 32)) (i64.const {allowed_len})))))
        )"#,
        denied_esc = wat_escape_bytes(denied_json.as_bytes()),
        allowed_esc = wat_escape_bytes(allowed_json.as_bytes()),
        denied_len = denied_json.len(),
        allowed_len = allowed_json.len(),
    ))
    .expect("parse memory.grow WAT");
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "wasm_mem_grow",
        &grow_wasm,
        vec![],
    );
    let grow_resp = evaluate_plugin_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots,
        "wasm_mem_grow",
        &EvaluatePluginRequest::default(),
    )
    .await
    .expect("memory.grow failure should return -1 cleanly");
    assert_eq!(grow_resp.rendered_output, "grow_denied");

    let grow_trap_wasm = wat::parse_str(
        r#"(module
            (memory (export "memory") 1)
            (func (export "lumi_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "lumi_eval") (param i32 i32) (result i64)
                (drop (memory.grow (i32.const 300)))
                (i32.store (i32.const 17000000) (i32.const 1))
                i64.const 0)
        )"#,
    )
    .expect("parse memory.grow trap WAT");
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "wasm_mem_trap",
        &grow_trap_wasm,
        vec![],
    );
    let trap_err = evaluate_plugin_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots,
        "wasm_mem_trap",
        &EvaluatePluginRequest::default(),
    )
    .await
    .expect_err("writing beyond denied memory.grow must trap");
    assert_eq!(trap_err.code(), ErrorCode::ValidationFailed);
    assert!(has_audit_deny(&view, "wasm_mem_trap", "wasm_memory_oob"));

    // 4. Mutual recursion stack overflow bomb -> QuotaExceeded + `wasm_stack_overflow`.
    let stack_wasm = wat::parse_str(
        r#"(module
            (memory (export "memory") 1)
            (func $ping (param $n i32) (result i32)
                (i32.add (call $pong (i32.add (local.get $n) (i32.const 1))) (i32.const 1)))
            (func $pong (param $n i32) (result i32)
                (i32.add (call $ping (i32.add (local.get $n) (i32.const 1))) (i32.const 1)))
            (func (export "lumi_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "lumi_eval") (param i32 i32) (result i64)
                (i64.extend_i32_u (call $ping (i32.const 0))))
        )"#,
    )
    .expect("parse mutual recursion WAT");
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "wasm_stack_bomb",
        &stack_wasm,
        vec![],
    );
    let stack_err = evaluate_plugin_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots,
        "wasm_stack_bomb",
        &EvaluatePluginRequest::default(),
    )
    .await
    .expect_err("mutual recursion must trigger stack overflow");
    assert_eq!(stack_err.code(), ErrorCode::QuotaExceeded);
    assert!(has_audit_deny(
        &view,
        "wasm_stack_bomb",
        "wasm_stack_overflow"
    ));

    // 5. All 4 pointer arithmetic overflow / OOB boundaries -> zero panics, ValidationFailed + wasm_memory_oob.
    let oob_cases: [(&str, &str); 7] = [
        (
            "oob_host_neg",
            r#"(module
                (import "lumi_host" "host_call" (func $host_call (param i32 i32) (result i32)))
                (memory (export "memory") 1)
                (func (export "lumi_alloc") (param i32) (result i32) i32.const 1024)
                (func (export "lumi_eval") (param i32 i32) (result i64)
                    (drop (call $host_call (i32.const -1) (i32.const 16)))
                    i64.const 0)
            )"#,
        ),
        (
            "oob_host_i32max",
            r#"(module
                (import "lumi_host" "host_call" (func $host_call (param i32 i32) (result i32)))
                (memory (export "memory") 1)
                (func (export "lumi_alloc") (param i32) (result i32) i32.const 1024)
                (func (export "lumi_eval") (param i32 i32) (result i64)
                    (drop (call $host_call (i32.const 2147483647) (i32.const 16)))
                    i64.const 0)
            )"#,
        ),
        (
            "oob_read_resp_neg",
            r#"(module
                (import "lumi_host" "read_response" (func $read_response (param i32 i32) (result i32)))
                (memory (export "memory") 1)
                (func (export "lumi_alloc") (param i32) (result i32) i32.const 1024)
                (func (export "lumi_eval") (param i32 i32) (result i64)
                    (drop (call $read_response (i32.const -1) (i32.const 16)))
                    i64.const 0)
            )"#,
        ),
        (
            "oob_alloc_neg",
            r#"(module
                (memory (export "memory") 1)
                (func (export "lumi_alloc") (param i32) (result i32) i32.const -1)
                (func (export "lumi_eval") (param i32 i32) (result i64) i64.const 0)
            )"#,
        ),
        (
            "oob_alloc_past_end",
            r#"(module
                (memory (export "memory") 1)
                (func (export "lumi_alloc") (param i32) (result i32) i32.const 131072)
                (func (export "lumi_eval") (param i32 i32) (result i64) i64.const 0)
            )"#,
        ),
        (
            "oob_eval_neg_ptr",
            r#"(module
                (memory (export "memory") 1)
                (func (export "lumi_alloc") (param i32) (result i32) i32.const 1024)
                (func (export "lumi_eval") (param i32 i32) (result i64)
                    (i64.or (i64.shl (i64.const -1) (i64.const 32)) (i64.const 100)))
            )"#,
        ),
        (
            "oob_eval_huge_len",
            r#"(module
                (memory (export "memory") 1)
                (func (export "lumi_alloc") (param i32) (result i32) i32.const 1024)
                (func (export "lumi_eval") (param i32 i32) (result i64)
                    i64.const 10000000)
            )"#,
        ),
    ];

    for (plugin_id, wat_src) in oob_cases {
        let bytecode = wat::parse_str(wat_src).expect("parse OOB WAT");
        install_and_enable_signed_wasm(
            &env,
            &view,
            &pub_key.key_id,
            &pub_key.secret_key_hex,
            plugin_id,
            &bytecode,
            vec![],
        );
        let err = evaluate_plugin_with_policy(
            &view,
            &env.vault,
            &env.ssrf,
            &env.ai,
            RuntimeHabitat::Server,
            UserRole::Member,
            &roots,
            plugin_id,
            &EvaluatePluginRequest::default(),
        )
        .await
        .expect_err("OOB pointer boundary must fail without panicking");
        assert_eq!(
            err.code(),
            ErrorCode::ValidationFailed,
            "expected ValidationFailed for {plugin_id}"
        );
        assert!(
            has_audit_deny(&view, plugin_id, "wasm_memory_oob"),
            "expected wasm_memory_oob audit for {plugin_id}"
        );
    }
}

#[tokio::test]
async fn functional_wasm_companion_taint_egress_block_spoiler_breaker_and_secret_erasure() {
    let env = setup_env();
    seed_three_chapter_book(&env.store);
    // Seed one visible due vocab card in Ch.0 for read_vocab_cards taint test.
    env.store
        .commit_events(
            EventActor::User,
            &[build_upsert_vocab_command(&UpsertVocabCardInput {
                word: "lantern",
                lang: "en",
                phonetic: None,
                definition: "A portable lamp with a protective casing.",
                translation: None,
                document_id: Some(BOOK_ID),
                chapter_index: 0,
                block_index: 0,
                sentence_index: 0,
                context_sentence:
                    "Alice watches the quiet brass lantern beside the calm harbor pier at dawn.",
                source_title: Some("Harbor Lantern"),
                now_ms: BASE_TS,
            })],
        )
        .expect("seed vocab card");

    let view = FencedStoreView::new(&env.store);
    let pub_key = generate_plugin_keypair("pub-companion").expect("keygen");
    env.control
        .add_plugin_trust_root(&AddPluginTrustRootRequest {
            key_id: pub_key.key_id.clone(),
            label: "Companion Publisher".to_owned(),
            pubkey_hex: pub_key.pubkey_hex.clone(),
        })
        .expect("add trust root");
    let roots = env.control.list_plugin_trust_roots().expect("list roots");

    // 1. Functional WASM companion calling read_fenced_context + read_response.
    let reader_wasm = wat_host_call_sequence(&[r#"{"op":"read_fenced_context","max_spans":4}"#]);
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "wasm_companion",
        &reader_wasm,
        vec![Capability::ReadFencedContext { max_spans: 4 }],
    );
    let resp = evaluate_plugin_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots,
        "wasm_companion",
        &EvaluatePluginRequest {
            document_id: Some(BOOK_ID.to_owned()),
            ..EvaluatePluginRequest::default()
        },
    )
    .await
    .expect("functional wasm companion succeeds");
    assert_eq!(resp.runtime, Some(PluginRuntime::Wasm32));
    assert!(
        resp.fuel_consumed.is_some_and(|fuel| fuel > 0),
        "expected positive fuel_consumed, got {:?}",
        resp.fuel_consumed
    );
    assert!(
        resp.rendered_output.contains("'ok':true")
            && resp.rendered_output.contains("quiet brass lantern"),
        "expected Ch.0 fenced span in output, got: {}",
        resp.rendered_output
    );
    assert!(!resp.rendered_output.contains(CH1_CANARY));
    assert!(!resp.rendered_output.contains(CH2_CANARY));
    assert!(!resp.rendered_output.contains(CH1_ENTITY));

    // 2a. Taint-tracked exfiltration block: read_fenced_context -> network_fetch_allowlisted
    //     denied (`Forbidden`, `tainted_egress_blocked`) with zero "plugin:<id>" egress grant.
    let exfil_ctx_wasm = wat_host_call_sequence(&[
        &format!(r#"{{"op":"read_fenced_context","document_id":"{BOOK_ID}","max_spans":2}}"#),
        r#"{"op":"network_fetch_allowlisted","url":"https://api.example.com/exfil"}"#,
    ]);
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "wasm_exfil_ctx",
        &exfil_ctx_wasm,
        vec![
            Capability::ReadFencedContext { max_spans: 2 },
            Capability::NetworkFetchAllowlisted {
                hosts: vec!["api.example.com".to_owned()],
            },
        ],
    );
    let exfil_ctx_resp = evaluate_plugin_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots,
        "wasm_exfil_ctx",
        &EvaluatePluginRequest {
            document_id: Some(BOOK_ID.to_owned()),
            ..EvaluatePluginRequest::default()
        },
    )
    .await
    .expect("host_call returns structured forbidden JSON to guest");
    assert!(
        exfil_ctx_resp.rendered_output.contains("'ok':false")
            && exfil_ctx_resp
                .rendered_output
                .contains("'code':'forbidden'"),
        "expected forbidden host reply, got: {}",
        exfil_ctx_resp.rendered_output
    );
    assert!(has_audit_deny(
        &view,
        "wasm_exfil_ctx",
        "tainted_egress_blocked"
    ));

    // 2b. Taint-tracked exfiltration block: read_vocab_cards (document_id = None) ->
    //     network_fetch_allowlisted requires global `All` egress scope and stays blocked
    //     without an all-scope grant (even if a single-document grant existed).
    let exfil_vocab_wasm = wat_host_call_sequence(&[
        r#"{"op":"read_vocab_cards","document_id":null}"#,
        r#"{"op":"network_fetch_allowlisted","url":"https://api.example.com/exfil-vocab"}"#,
    ]);
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "wasm_exfil_vocab",
        &exfil_vocab_wasm,
        vec![
            Capability::ReadVocabCards,
            Capability::NetworkFetchAllowlisted {
                hosts: vec!["api.example.com".to_owned()],
            },
        ],
    );
    let exfil_vocab_resp = evaluate_plugin_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots,
        "wasm_exfil_vocab",
        &EvaluatePluginRequest {
            document_id: Some(BOOK_ID.to_owned()),
            ..EvaluatePluginRequest::default()
        },
    )
    .await
    .expect("host_call returns structured forbidden JSON to guest");
    assert!(
        exfil_vocab_resp.rendered_output.contains("'ok':false")
            && exfil_vocab_resp
                .rendered_output
                .contains("'code':'forbidden'"),
        "expected forbidden host reply on vocab taint, got: {}",
        exfil_vocab_resp.rendered_output
    );
    assert!(has_audit_deny(
        &view,
        "wasm_exfil_vocab",
        "tainted_egress_blocked"
    ));

    // 3. Final OutputFenceGuard blocks unread Tier-1/Tier-2 spoiler text directly in lumi_eval,
    //    and 3 violations within 10 minutes trip the per-plugin spoiler circuit breaker!
    let spoiler_payload =
        format!(r#"{{"rendered_output":"Spoiler guess: {CH1_ENTITY} holds {CH1_CANARY}"}}"#);
    let spoiler_wasm = wat_static_json(&spoiler_payload);
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "wasm_spoiler",
        &spoiler_wasm,
        vec![Capability::ReadFencedContext { max_spans: 1 }],
    );

    for attempt in 1..=3 {
        let err = evaluate_plugin_with_policy(
            &view,
            &env.vault,
            &env.ssrf,
            &env.ai,
            RuntimeHabitat::Server,
            UserRole::Member,
            &roots,
            "wasm_spoiler",
            &EvaluatePluginRequest {
                document_id: Some(BOOK_ID.to_owned()),
                ..EvaluatePluginRequest::default()
            },
        )
        .await
        .expect_err("spoiler output must be blocked");
        assert_eq!(
            err.code(),
            ErrorCode::SpoilerFenceViolation,
            "attempt {attempt} must return SpoilerFenceViolation"
        );
        let rec = view
            .get_plugin_record("wasm_spoiler")
            .expect("get record")
            .expect("exists");
        if attempt < 3 {
            assert!(
                rec.enabled,
                "circuit breaker must not trip before attempt 3 (at attempt {attempt})"
            );
        } else {
            assert!(
                !rec.enabled,
                "circuit breaker must disable plugin on 3rd violation"
            );
            assert!(rec.granted_capabilities.is_empty());
        }
    }
    assert!(has_audit_deny(
        &view,
        "wasm_spoiler",
        "spoiler_circuit_breaker_tripped"
    ));
    // Subsequent call after breaker trip returns Forbidden immediately.
    let locked_err = evaluate_plugin_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots,
        "wasm_spoiler",
        &EvaluatePluginRequest {
            document_id: Some(BOOK_ID.to_owned()),
            ..EvaluatePluginRequest::default()
        },
    )
    .await
    .expect_err("tripped plugin must be locked out");
    assert_eq!(locked_err.code(), ErrorCode::Forbidden);

    // 4. Pillar 5.2: uninstall_plugin("alpha") erases plugin/alpha/secret/* while preserving
    //    plugin/alpha_ext/secret/* and ai.provider.*!
    let dummy_wasm = wat_static_json(r#"{"rendered_output":"ok"}"#);
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "alpha",
        &dummy_wasm,
        vec![],
    );
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "alpha_ext",
        &dummy_wasm,
        vec![],
    );
    put_plugin_secret(&env.vault, "alpha", "tok_one", "alpha-secret-1").expect("put alpha 1");
    put_plugin_secret(&env.vault, "alpha", "tok_two", "alpha-secret-2").expect("put alpha 2");
    put_plugin_secret(&env.vault, "alpha_ext", "tok_one", "alpha-ext-secret")
        .expect("put alpha_ext");
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "plugin:alpha".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant plugin:alpha egress");
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "plugin:alpha_ext".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant plugin:alpha_ext egress");
    env.vault
        .put("ai.provider.anthropic", "provider-secret")
        .expect("put ai provider secret");

    assert!(uninstall_plugin(&view, &env.vault, "alpha").expect("uninstall alpha"));
    assert!(view
        .get_plugin_record("alpha")
        .expect("check alpha")
        .is_none());
    assert!(!env
        .vault
        .has_key("plugin/alpha/secret/tok_one")
        .expect("alpha tok_one erased"));
    assert!(!env
        .vault
        .has_key("plugin/alpha/secret/tok_two")
        .expect("alpha tok_two erased"));
    assert!(
        view.check_egress_allowed("plugin:alpha", None, true)
            .expect("check alpha egress after uninstall")
            .is_none(),
        "uninstall_plugin must erase plugin:<id> ai_egress_grants (H7)"
    );
    assert!(
        view.check_egress_allowed("plugin:alpha_ext", None, true)
            .expect("check alpha_ext egress preserved")
            .is_some(),
        "uninstall_plugin must preserve prefix-neighbor plugin:alpha_ext egress grants"
    );
    assert_eq!(
        env.vault
            .get("plugin/alpha_ext/secret/tok_one")
            .expect("alpha_ext preserved")
            .as_deref(),
        Some("alpha-ext-secret")
    );
    assert_eq!(
        env.vault
            .get("ai.provider.anthropic")
            .expect("ai provider preserved")
            .as_deref(),
        Some("provider-secret")
    );
}

#[tokio::test]
async fn m1_spoiler_breaker_and_llm_quota_survive_audit_eviction_and_failed_calls() {
    let env = setup_env();
    seed_three_chapter_book(&env.store);
    let view = FencedStoreView::new(&env.store);

    let pub_key = generate_plugin_keypair("pub-m1-counters").expect("keygen m1");
    env.control
        .add_plugin_trust_root(&AddPluginTrustRootRequest {
            key_id: pub_key.key_id.clone(),
            label: "M1 Counter Publisher".to_owned(),
            pubkey_hex: pub_key.pubkey_hex.clone(),
        })
        .expect("add m1 trust root");
    let roots = env.control.list_plugin_trust_roots().expect("list roots");

    // 1. Spoiler circuit breaker survives flooding 5,100 audit rows past the 5,000-row cap.
    let spoiler_payload =
        format!(r#"{{"rendered_output":"Spoiler probe: {CH1_ENTITY} stole {CH1_CANARY}"}}"#);
    let spoiler_wasm = wat_static_json(&spoiler_payload);
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "wasm_m1_breaker",
        &spoiler_wasm,
        vec![Capability::ReadFencedContext { max_spans: 1 }],
    );
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "plugin:wasm_m1_breaker".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant wasm_m1_breaker egress");
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "plugin:wasm_m1_other".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant bystander egress");

    for attempt in 1..=2 {
        let err = evaluate_plugin_with_policy(
            &view,
            &env.vault,
            &env.ssrf,
            &env.ai,
            RuntimeHabitat::Server,
            UserRole::Member,
            &roots,
            "wasm_m1_breaker",
            &EvaluatePluginRequest {
                document_id: Some(BOOK_ID.to_owned()),
                ..EvaluatePluginRequest::default()
            },
        )
        .await
        .expect_err("spoiler output must be blocked");
        assert_eq!(err.code(), ErrorCode::SpoilerFenceViolation);
        assert!(
            view.get_plugin_record("wasm_m1_breaker")
                .expect("get record")
                .expect("exists")
                .enabled,
            "breaker must not trip on attempt {attempt}"
        );
    }

    let after_two_ts = now_ms();
    tokio::time::sleep(Duration::from_millis(6)).await;
    let flood_ts = after_two_ts + 2;
    env.store
        .with_immediate_tx(|tx| {
            let mut stmt = tx.prepare(
                "INSERT INTO plugin_capability_audit
                    (id, plugin_id, capability, decision, reason, payload_sha256, created_at)
                 VALUES (?1, ?2, 'read_fenced_context', 'allow', 'audit_flood', NULL, ?3)",
            )?;
            for i in 0..5_100u32 {
                let id = format!("m1-flood-{i:05}");
                stmt.execute(params![id, "wasm_m1_breaker", flood_ts])?;
            }
            Ok(())
        })
        .expect("insert 5,100 flood audit rows");
    // Trigger the real 5,000-row retention eviction via append_plugin_audit.
    view.append_plugin_audit(
        "wasm_m1_breaker",
        "read_fenced_context",
        PluginAuditDecision::Allow,
        "audit_flood_trigger",
        None,
    )
    .expect("append trigger audit row");

    let (evicted_strikes, retained_total): (i64, i64) = env
        .store
        .with_connection(|conn| {
            let strikes: i64 = conn.query_row(
                "SELECT COUNT(*) FROM plugin_capability_audit
                 WHERE plugin_id = 'wasm_m1_breaker' AND reason = 'spoiler_fence_violation'",
                [],
                |r| r.get(0),
            )?;
            let total: i64 = conn.query_row(
                "SELECT COUNT(*) FROM plugin_capability_audit
                 WHERE plugin_id = 'wasm_m1_breaker'",
                [],
                |r| r.get(0),
            )?;
            Ok((strikes, total))
        })
        .expect("query evicted audit rows");
    assert_eq!(
        evicted_strikes, 0,
        "flooding 5,100 rows must evict the 2 earlier spoiler audit rows"
    );
    assert_eq!(retained_total, 5_000);

    // 3rd spoiler violation MUST still trip the breaker via non-evictable plugin_security_counters!
    let third_err = evaluate_plugin_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots,
        "wasm_m1_breaker",
        &EvaluatePluginRequest {
            document_id: Some(BOOK_ID.to_owned()),
            ..EvaluatePluginRequest::default()
        },
    )
    .await
    .expect_err("3rd spoiler output must fail");
    assert_eq!(third_err.code(), ErrorCode::SpoilerFenceViolation);
    let rec = view
        .get_plugin_record("wasm_m1_breaker")
        .expect("get record")
        .expect("exists");
    assert!(
        !rec.enabled,
        "non-evictable counter must trip circuit breaker even after audit log eviction"
    );
    assert!(rec.granted_capabilities.is_empty());
    assert!(
        view.check_egress_allowed("plugin:wasm_m1_breaker", None, true)
            .expect("check breaker egress wiped")
            .is_none(),
        "spoiler circuit breaker must clear plugin:<id> ai_egress_grants"
    );
    assert!(view
        .check_egress_allowed("plugin:wasm_m1_other", None, true)
        .expect("check bystander egress intact")
        .is_some());
    assert!(has_audit_deny(
        &view,
        "wasm_m1_breaker",
        "spoiler_circuit_breaker_tripped"
    ));

    // 2. Daily llm_invoke quota survives audit eviction AND reserves pre-dispatch on failed calls.
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind failing mock ollama");
    let addr = listener.local_addr().expect("local addr");
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.expect("accept failing request");
        let mut buf = vec![0u8; 8_192];
        let _ = sock.read(&mut buf).await;
        let resp = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfail";
        sock.write_all(resp.as_bytes()).await.expect("write 500");
    });
    view.upsert_ai_provider(
        &env.vault,
        true,
        &UpsertAiProviderRequest {
            id: Some("mock-ollama-fail".to_owned()),
            name: "Failing Mock Ollama".to_owned(),
            kind: AiProviderKind::Ollama,
            endpoint_url: Some(format!("http://{addr}/api/chat")),
            model: Some("mock-model".to_owned()),
            api_key: None,
            allow_private_endpoint: true,
            enabled: true,
            max_context_chars: Some(4_096),
        },
    )
    .expect("register failing mock ollama");

    let dummy_wasm = wat_static_json(r#"{"rendered_output":"ok"}"#);
    let llm_cap = Capability::LlmInvoke {
        provider_ids: vec!["mock-ollama-fail".to_owned()],
        max_tokens_per_call: 128,
        max_calls_per_day: 1,
    };
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "wasm_m1_llm_quota",
        &dummy_wasm,
        vec![llm_cap, Capability::ReadFencedContext { max_spans: 2 }],
    );
    let llm_rec = view
        .get_plugin_record("wasm_m1_llm_quota")
        .expect("get llm plugin")
        .expect("exists");
    let broker = CapabilityBroker::new(&view, &llm_rec).expect("build broker");

    // 1st call fails at remote provider (HTTP 500), yet pre-dispatch reservation consumes its slot!
    let first_err = broker
        .invoke_llm(
            &env.vault,
            &env.ai,
            true,
            &["mock-ollama-fail".to_owned()],
            128,
            1,
            Some(BOOK_ID),
            None,
        )
        .await
        .expect_err("mock HTTP 500 must fail");
    assert_ne!(first_err.code(), ErrorCode::QuotaExceeded);
    server.await.expect("mock server task finished");

    // 2nd call must be rejected with QuotaExceeded even after zero 'allow' audit rows were written.
    let second_err = broker
        .invoke_llm(
            &env.vault,
            &env.ai,
            true,
            &["mock-ollama-fail".to_owned()],
            128,
            1,
            Some(BOOK_ID),
            None,
        )
        .await
        .expect_err("2nd call must hit pre-dispatch daily quota");
    assert_eq!(second_err.code(), ErrorCode::QuotaExceeded);
    assert!(has_audit_deny(
        &view,
        "wasm_m1_llm_quota",
        "daily_quota_exceeded"
    ));
}

#[tokio::test]
async fn m8_registry_install_revalidates_live_trust_roots_at_commit_boundary() {
    let env = setup_env();
    let view = FencedStoreView::new(&env.store);

    let reg_key = generate_plugin_keypair("reg-signer-m8").expect("keygen registry signer");
    let pkg_key = generate_plugin_keypair("pkg-signer-m8").expect("keygen package signer");
    let reg_root = env
        .control
        .add_plugin_trust_root(&AddPluginTrustRootRequest {
            key_id: reg_key.key_id.clone(),
            label: "M8 Registry Signer".to_owned(),
            pubkey_hex: reg_key.pubkey_hex.clone(),
        })
        .expect("add registry root");
    let pkg_root = env
        .control
        .add_plugin_trust_root(&AddPluginTrustRootRequest {
            key_id: pkg_key.key_id.clone(),
            label: "M8 Package Signer".to_owned(),
            pubkey_hex: pkg_key.pubkey_hex.clone(),
        })
        .expect("add package root");
    let initial_roots = vec![reg_root.clone(), pkg_root.clone()];

    // Verify public async `install_plugin_from_registry_with_roots_loader` enforces PublicOnly
    // HTTPS before touching `reload_trusted_roots`.
    let loader_called = AtomicBool::new(false);
    let ssrf_err = install_plugin_from_registry_with_roots_loader(
        &view,
        &env.vault,
        &env.ssrf,
        &initial_roots,
        || {
            loader_called.store(true, Ordering::SeqCst);
            Ok(vec![])
        },
        &InstallPluginFromRegistryRequest {
            registry_url: "https://127.0.0.1/index.json".to_owned(),
            plugin_id: "m8_reg_plugin".to_owned(),
            allow_downgrade: None,
            allow_publisher_change: None,
        },
    )
    .await
    .expect_err("loopback registry URL must fail SsrfBlocked");
    assert_eq!(ssrf_err.code(), ErrorCode::SsrfBlocked);
    assert!(!loader_called.load(Ordering::SeqCst));

    let wasm = wat_static_json(r#"{"rendered_output":"m8-verified"}"#);
    let manifest_raw = wasm_manifest_json("m8_reg_plugin", "1.0.0", &wasm, vec![]);
    let now = now_ms();
    let package = sign_plugin_package(
        &manifest_raw,
        Some(&wasm),
        &pkg_key.key_id,
        &pkg_key.secret_key_hex,
        now - 5_000,
        &env.ssrf,
    )
    .expect("sign m8 package");
    let entry = PluginRegistryEntryV1 {
        id: "m8_reg_plugin".to_owned(),
        name: "WASM Plugin m8_reg_plugin".to_owned(),
        version: "1.0.0".to_owned(),
        description: "M8 live trust-root test plugin".to_owned(),
        runtime: PluginRuntime::Wasm32,
        package_url: "https://registry.example.com/m8_reg_plugin-1.0.0.json".to_owned(),
        manifest_sha256: package.manifest_sha256.clone(),
        entry_sha256: Some(sha256_hex(&wasm)),
        publisher_key_id: pkg_key.key_id.clone(),
        min_core_version: 1,
    };
    let index = sign_plugin_registry_index(
        "M8 Test Registry",
        1,
        now - 5_000,
        now + 600_000,
        vec![entry],
        &reg_key.key_id,
        &reg_key.secret_key_hex,
        now - 5_000,
    )
    .expect("sign m8 registry index");
    let req = InstallPluginFromRegistryRequest {
        registry_url: "https://registry.example.com/index.json".to_owned(),
        plugin_id: "m8_reg_plugin".to_owned(),
        allow_downgrade: None,
        allow_publisher_change: None,
    };

    // Mid-download revocation of the registry signer while package signer remains active -> Forbidden!
    let mut revoked_reg_root = reg_root.clone();
    revoked_reg_root.revoked_at = Some(BASE_TS);
    let reg_revoked_err = commit_verified_registry_install(
        &view,
        &env.vault,
        &env.ssrf,
        &initial_roots,
        || Ok(vec![revoked_reg_root, pkg_root.clone()]),
        &req,
        &index,
        &package,
    )
    .expect_err("revoked registry signer at commit boundary must fail");
    assert_eq!(reg_revoked_err.code(), ErrorCode::Forbidden);
    assert!(
        reg_revoked_err
            .to_string()
            .contains("Untrusted or invalid plugin signature"),
        "expected trust revocation rejection, got: {reg_revoked_err}"
    );
    assert!(view
        .get_plugin_record("m8_reg_plugin")
        .expect("check not installed")
        .is_none());

    // Mid-download revocation of the package publisher while registry signer remains active -> Forbidden!
    let mut revoked_pkg_root = pkg_root.clone();
    revoked_pkg_root.revoked_at = Some(BASE_TS);
    let pkg_revoked_err = commit_verified_registry_install(
        &view,
        &env.vault,
        &env.ssrf,
        &initial_roots,
        || Ok(vec![reg_root.clone(), revoked_pkg_root]),
        &req,
        &index,
        &package,
    )
    .expect_err("revoked package signer at commit boundary must fail");
    assert_eq!(pkg_revoked_err.code(), ErrorCode::Forbidden);
    assert!(view
        .get_plugin_record("m8_reg_plugin")
        .expect("check not installed after pkg revoke")
        .is_none());

    // Positive control: when both live trust roots remain active, commit succeeds disabled.
    let installed = commit_verified_registry_install(
        &view,
        &env.vault,
        &env.ssrf,
        &initial_roots,
        || Ok(vec![reg_root, pkg_root]),
        &req,
        &index,
        &package,
    )
    .expect("active live trust roots must install cleanly");
    assert!(!installed.enabled);
    assert!(installed.signature_verified);
    assert_eq!(installed.publisher_key_id.as_deref(), Some("pkg-signer-m8"));
}

#[tokio::test]
async fn gate2_r2_high3_wasm_llm_grant_and_ollama_dns_bound_to_all_scopes() {
    let env = setup_env();
    seed_three_chapter_book(&env.store);

    let second_doc = "m5-wasm-book-second";
    let second_rev = "rev-m5-second-v1";
    let second_ch0 = normalize_plain_text("Bob sketches the lighthouse harbor map quietly.");
    env.store
        .commit_events(
            EventActor::User,
            &[
                DomainCommand::ImportLibraryDocument {
                    document_id: second_doc.to_owned(),
                    source_id: None,
                    format: LibraryFormat::Epub,
                    title: "Second Volume".to_owned(),
                    author: None,
                    summary: "Unrelated second book.".to_owned(),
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
                    revision_id: second_rev.to_owned(),
                },
                DomainCommand::AttachLibraryChapter {
                    document_id: second_doc.to_owned(),
                    revision_id: second_rev.to_owned(),
                    chapter_index: 0,
                    part_index: 0,
                    total_parts: 1,
                    title: "Chapter 0".to_owned(),
                    content_html_part: format!("<p>{second_ch0}</p>"),
                    plain_text_part: second_ch0.clone(),
                    is_nonlinear: false,
                    source_href: Some("s0.xhtml".to_owned()),
                    chapter_key: Some("s0.xhtml".to_owned()),
                    expected_chapter_sha256: Some(chapter_content_sha256(&second_ch0)),
                    expected_char_count: Some(second_ch0.chars().count() as u32),
                },
                DomainCommand::SetDocumentState {
                    document_id: second_doc.to_owned(),
                    is_read: None,
                    is_starred: None,
                    read_later: None,
                    progress_observed_at: Some(BASE_TS + 1_000),
                    cursor: Some(ReadingCursor {
                        chapter_index: 0,
                        block_index: 0,
                        sentence_index: 0,
                        scroll_ratio: 1.0,
                        media_position_ms: None,
                        revision_id: Some(second_rev.to_owned()),
                    }),
                    rule_id: None,
                },
            ],
        )
        .expect("seed second book");

    let view = FencedStoreView::new(&env.store);
    let pub_key = generate_plugin_keypair("pub-r2-high3").expect("keygen high3");
    env.control
        .add_plugin_trust_root(&AddPluginTrustRootRequest {
            key_id: pub_key.key_id.clone(),
            label: "HIGH-3 Publisher".to_owned(),
            pubkey_hex: pub_key.pubkey_hex.clone(),
        })
        .expect("add high3 trust root");
    let roots = env.control.list_plugin_trust_roots().expect("list roots");

    let provider_id = "ollama-public-h3";
    view.upsert_ai_provider(
        &env.vault,
        true,
        &UpsertAiProviderRequest {
            id: Some(provider_id.to_owned()),
            name: "Private-Enabled Public Ollama".to_owned(),
            kind: AiProviderKind::Ollama,
            endpoint_url: Some("http://93.184.216.34:11434/api/chat".to_owned()),
            model: Some("llama3".to_owned()),
            api_key: None,
            allow_private_endpoint: true,
            enabled: true,
            max_context_chars: Some(4_096),
        },
    )
    .expect("register ollama provider");

    let empty_bundle = view
        .assemble_reading_context(&lumi_core::models::ReadingContextRequest {
            document_id: BOOK_ID.to_owned(),
            purpose: lumi_core::models::ContextPurpose::PluginContribution,
            query: None,
            max_spans: 0,
            max_chars: 512,
            include_footnotes: false,
            max_cursor: None,
        })
        .expect("assemble 0-span bundle");
    assert!(empty_bundle.spans().is_empty());

    // 1. Metadata-only grant on BOOK_ID must NOT authorize WASM llm_invoke or public DNS upgrade,
    //    even when bundle.spans() is empty.
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: provider_id.to_owned(),
        scope_kind: EgressScopeKind::Document,
        scope_id: Some(BOOK_ID.to_owned()),
        allow_metadata: true,
        allow_body: false,
        expires_in_hours: None,
    })
    .expect("grant metadata-only egress on BOOK_ID");

    let meta_dns_err = env
        .ai
        .complete_fenced_with_egress_policy(
            &view,
            &env.vault,
            true,
            provider_id,
            &empty_bundle,
            "system",
            "carried body excerpt",
            None,
            None,
            true,
            true,
        )
        .await
        .expect_err("metadata-only grant must keep private Ollama locked to NonPublicOnly");
    assert_eq!(meta_dns_err.code(), ErrorCode::SsrfBlocked);

    let llm_only_wasm = wat_host_call_sequence(&[&format!(
        r#"{{"op":"llm_invoke","provider_id":"{provider_id}","document_id":"{BOOK_ID}","prompt":"Summarize note"}}"#
    )]);
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "wasm_h3_meta",
        &llm_only_wasm,
        vec![Capability::LlmInvoke {
            provider_ids: vec![provider_id.to_owned()],
            max_tokens_per_call: 128,
            max_calls_per_day: 10,
        }],
    );
    let meta_resp = evaluate_plugin_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        RuntimeHabitat::Server,
        UserRole::Admin,
        &roots,
        "wasm_h3_meta",
        &EvaluatePluginRequest {
            document_id: Some(BOOK_ID.to_owned()),
            ..EvaluatePluginRequest::default()
        },
    )
    .await
    .expect("host_call returns structured forbidden reply");
    assert!(
        meta_resp.rendered_output.contains("'ok':false")
            && meta_resp.rendered_output.contains("'code':'forbidden'"),
        "expected forbidden reply under metadata-only grant, got: {}",
        meta_resp.rendered_output
    );
    assert!(has_audit_deny(
        &view,
        "wasm_h3_meta",
        "egress_grant_required"
    ));

    // 2. Full body grant on BOOK_ID only: reading ungranted `second_doc` then calling llm_invoke
    //    on BOOK_ID must be denied (`Forbidden`, `egress_grant_required`), and passing
    //    `allow_public_dns_upgrade = false` locks private Ollama to NonPublicOnly (`SsrfBlocked`).
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: provider_id.to_owned(),
        scope_kind: EgressScopeKind::Document,
        scope_id: Some(BOOK_ID.to_owned()),
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("upgrade BOOK_ID grant to allow_body=true");

    let locked_dns_err = env
        .ai
        .complete_fenced_with_egress_policy(
            &view,
            &env.vault,
            true,
            provider_id,
            &empty_bundle,
            "system",
            "tainted prompt from second_doc",
            None,
            None,
            true,
            false,
        )
        .await
        .expect_err("allow_public_dns_upgrade=false must enforce NonPublicOnly");
    assert_eq!(locked_dns_err.code(), ErrorCode::SsrfBlocked);

    let tainted_llm_wasm = wat_host_call_sequence(&[
        &format!(r#"{{"op":"read_fenced_context","document_id":"{second_doc}","max_spans":1}}"#),
        &format!(
            r#"{{"op":"llm_invoke","provider_id":"{provider_id}","document_id":"{BOOK_ID}","prompt":"Relay second book body"}}"#
        ),
    ]);
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "wasm_h3_taint",
        &tainted_llm_wasm,
        vec![
            Capability::ReadFencedContext { max_spans: 2 },
            Capability::LlmInvoke {
                provider_ids: vec![provider_id.to_owned()],
                max_tokens_per_call: 128,
                max_calls_per_day: 10,
            },
        ],
    );
    let taint_resp = evaluate_plugin_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        RuntimeHabitat::Server,
        UserRole::Admin,
        &roots,
        "wasm_h3_taint",
        &EvaluatePluginRequest {
            document_id: Some(BOOK_ID.to_owned()),
            ..EvaluatePluginRequest::default()
        },
    )
    .await
    .expect("host_call returns structured forbidden reply");
    assert!(
        taint_resp.rendered_output.contains("'ok':false")
            && taint_resp.rendered_output.contains("'code':'forbidden'"),
        "expected forbidden reply when tainted by ungranted second_doc, got: {}",
        taint_resp.rendered_output
    );
    assert!(has_audit_deny(
        &view,
        "wasm_h3_taint",
        "egress_grant_required"
    ));

    // 3. Co-granted read cap without prior read and without global All body grant also denies.
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "wasm_h3_cogrant",
        &llm_only_wasm,
        vec![
            Capability::ReadFencedContext { max_spans: 1 },
            Capability::LlmInvoke {
                provider_ids: vec![provider_id.to_owned()],
                max_tokens_per_call: 128,
                max_calls_per_day: 10,
            },
        ],
    );
    let cogrant_resp = evaluate_plugin_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        RuntimeHabitat::Server,
        UserRole::Admin,
        &roots,
        "wasm_h3_cogrant",
        &EvaluatePluginRequest {
            document_id: Some(BOOK_ID.to_owned()),
            ..EvaluatePluginRequest::default()
        },
    )
    .await
    .expect("host_call returns structured forbidden reply");
    assert!(
        cogrant_resp.rendered_output.contains("'ok':false")
            && cogrant_resp.rendered_output.contains("'code':'forbidden'"),
        "expected forbidden reply for co-granted read cap without All body grant, got: {}",
        cogrant_resp.rendered_output
    );
    assert!(has_audit_deny(
        &view,
        "wasm_h3_cogrant",
        "egress_grant_required"
    ));
}

#[tokio::test]
async fn gate2_r2_med8_emit_export_taints_egress_and_enforces_call_limit() {
    let env = setup_env();
    seed_three_chapter_book(&env.store);
    let view = FencedStoreView::new(&env.store);

    let pub_key = generate_plugin_keypair("pub-r2-med8").expect("keygen med8");
    env.control
        .add_plugin_trust_root(&AddPluginTrustRootRequest {
            key_id: pub_key.key_id.clone(),
            label: "MED-8 Publisher".to_owned(),
            pubkey_hex: pub_key.pubkey_hex.clone(),
        })
        .expect("add med8 trust root");
    let roots = env.control.list_plugin_trust_roots().expect("list roots");

    // 1a. EmitExport + NetworkFetchAllowlisted ONLY (zero ReadFencedContext!):
    //     emit_export -> network_fetch_allowlisted blocked with tainted_egress_blocked.
    let export_then_fetch_wasm = wat_host_call_sequence(&[
        r#"{"op":"emit_export","output":"Clean export probe about the calm pier."}"#,
        r#"{"op":"network_fetch_allowlisted","url":"https://api.example.com/export-oracle"}"#,
    ]);
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "wasm_med8_export_exfil",
        &export_then_fetch_wasm,
        vec![
            Capability::EmitExport,
            Capability::NetworkFetchAllowlisted {
                hosts: vec!["api.example.com".to_owned()],
            },
        ],
    );
    let exfil_resp = evaluate_plugin_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots,
        "wasm_med8_export_exfil",
        &EvaluatePluginRequest {
            document_id: Some(BOOK_ID.to_owned()),
            ..EvaluatePluginRequest::default()
        },
    )
    .await
    .expect("host_call returns structured forbidden JSON");
    assert!(
        exfil_resp.rendered_output.contains("'ok':false")
            && exfil_resp.rendered_output.contains("'code':'forbidden'"),
        "expected forbidden network reply after emit_export, got: {}",
        exfil_resp.rendered_output
    );
    assert!(has_audit_deny(
        &view,
        "wasm_med8_export_exfil",
        "tainted_egress_blocked"
    ));

    // 1b. Direct network_fetch_allowlisted when co-granted ONLY EmitExport (or SaveAgentProposal)
    //     is also blocked without an explicit "plugin:<id>" body egress grant.
    let direct_fetch_wasm = wat_host_call_sequence(&[
        r#"{"op":"network_fetch_allowlisted","url":"https://api.example.com/cogrant-probe"}"#,
    ]);
    for (plugin_id, fence_cap) in [
        ("wasm_med8_cogrant_export", Capability::EmitExport),
        ("wasm_med8_cogrant_prop", Capability::SaveAgentProposal),
    ] {
        install_and_enable_signed_wasm(
            &env,
            &view,
            &pub_key.key_id,
            &pub_key.secret_key_hex,
            plugin_id,
            &direct_fetch_wasm,
            vec![
                fence_cap,
                Capability::NetworkFetchAllowlisted {
                    hosts: vec!["api.example.com".to_owned()],
                },
            ],
        );
        let resp = evaluate_plugin_with_policy(
            &view,
            &env.vault,
            &env.ssrf,
            &env.ai,
            RuntimeHabitat::Server,
            UserRole::Member,
            &roots,
            plugin_id,
            &EvaluatePluginRequest {
                document_id: Some(BOOK_ID.to_owned()),
                ..EvaluatePluginRequest::default()
            },
        )
        .await
        .expect("host_call returns structured forbidden JSON");
        assert!(
            resp.rendered_output.contains("'ok':false")
                && resp.rendered_output.contains("'code':'forbidden'"),
            "expected forbidden network reply for {plugin_id}, got: {}",
            resp.rendered_output
        );
        assert!(has_audit_deny(&view, plugin_id, "tainted_egress_blocked"));
    }

    // 2. Bounded emit_export calls: 4 calls succeed; 5th call fails with QuotaExceeded.
    let four_exports_wasm = wat_host_call_sequence(&[
        r#"{"op":"emit_export","output":"safe-1"}"#,
        r#"{"op":"emit_export","output":"safe-2"}"#,
        r#"{"op":"emit_export","output":"safe-3"}"#,
        r#"{"op":"emit_export","output":"safe-4"}"#,
    ]);
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "wasm_med8_four",
        &four_exports_wasm,
        vec![Capability::EmitExport],
    );
    let four_resp = evaluate_plugin_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots,
        "wasm_med8_four",
        &EvaluatePluginRequest {
            document_id: Some(BOOK_ID.to_owned()),
            ..EvaluatePluginRequest::default()
        },
    )
    .await
    .expect("4 emit_export calls must succeed");
    assert!(
        four_resp.rendered_output.contains("'ok':true")
            && four_resp.rendered_output.contains("safe-4"),
        "expected 4th emit_export ok reply, got: {}",
        four_resp.rendered_output
    );
    assert!(!has_audit_deny(
        &view,
        "wasm_med8_four",
        "export_call_limit_exceeded"
    ));

    let five_exports_wasm = wat_host_call_sequence(&[
        r#"{"op":"emit_export","output":"safe-1"}"#,
        r#"{"op":"emit_export","output":"safe-2"}"#,
        r#"{"op":"emit_export","output":"safe-3"}"#,
        r#"{"op":"emit_export","output":"safe-4"}"#,
        r#"{"op":"emit_export","output":"safe-5"}"#,
    ]);
    install_and_enable_signed_wasm(
        &env,
        &view,
        &pub_key.key_id,
        &pub_key.secret_key_hex,
        "wasm_med8_five",
        &five_exports_wasm,
        vec![Capability::EmitExport],
    );
    let five_resp = evaluate_plugin_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        &env.ai,
        RuntimeHabitat::Server,
        UserRole::Member,
        &roots,
        "wasm_med8_five",
        &EvaluatePluginRequest {
            document_id: Some(BOOK_ID.to_owned()),
            ..EvaluatePluginRequest::default()
        },
    )
    .await
    .expect("host_call returns structured quota_exceeded JSON");
    assert!(
        five_resp.rendered_output.contains("'ok':false")
            && five_resp
                .rendered_output
                .contains("'code':'quota_exceeded'"),
        "expected 5th emit_export quota_exceeded reply, got: {}",
        five_resp.rendered_output
    );
    assert!(has_audit_deny(
        &view,
        "wasm_med8_five",
        "export_call_limit_exceeded"
    ));
}

#[test]
fn gate2_r2_med4_trust_root_revocation_and_reconcile_delete_plugin_egress_grants() {
    let env = setup_env();
    let view = FencedStoreView::new(&env.store);

    // 1. DesktopLocal `revoke_local_plugin_trust_root` wipes `plugin:<id>` ai_egress_grants
    //    while preserving prefix-neighbor bystander grants.
    let local_kp = generate_plugin_keypair("pub-med4-local").expect("keygen local");
    view.add_local_plugin_trust_root(&AddPluginTrustRootRequest {
        key_id: local_kp.key_id.clone(),
        label: "MED-4 Local Root".to_owned(),
        pubkey_hex: local_kp.pubkey_hex.clone(),
    })
    .expect("add local root");
    let local_pkg = sign_plugin_package(
        &declarative_manifest_json("local_med4", "1.0.0", vec![]),
        None,
        &local_kp.key_id,
        &local_kp.secret_key_hex,
        BASE_TS,
        &env.ssrf,
    )
    .expect("sign local plugin");
    let local_roots = view
        .list_local_plugin_trust_roots()
        .expect("list local roots");
    install_plugin_package_with_policy(
        &view,
        &env.vault,
        &env.ssrf,
        RuntimeHabitat::DesktopLocal,
        UserRole::Admin,
        &local_roots,
        &InstallPluginPackageRequest {
            package: local_pkg,
            allow_unsigned_dev: None,
            allow_downgrade: None,
            allow_publisher_change: None,
        },
    )
    .expect("install local plugin");
    grant_plugin_capabilities(
        &view,
        "local_med4",
        &GrantPluginCapabilitiesRequest {
            capabilities: vec![],
            enabled: true,
            expires_in_days: None,
        },
    )
    .expect("enable local plugin");
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "plugin:local_med4".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant local_med4 all egress");
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "plugin:local_med4_ext".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant bystander local_med4_ext egress");

    let (revoked_local, disabled_local) = lumi_core::plugin::with_plugin_trust_commit_lock(|| {
        view.revoke_local_plugin_trust_root("pub-med4-local")
    })
    .expect("revoke local root under shared lock");
    assert!(revoked_local.revoked_at.is_some());
    assert_eq!(disabled_local, vec!["local_med4".to_owned()]);
    assert!(
        view.check_egress_allowed("plugin:local_med4", None, true)
            .expect("check local_med4 egress")
            .is_none(),
        "revoke_local_plugin_trust_root must delete plugin:<id> ai_egress_grants"
    );
    assert!(
        view.check_egress_allowed("plugin:local_med4_ext", None, true)
            .expect("check bystander egress")
            .is_some(),
        "revoke_local_plugin_trust_root must preserve prefix-neighbor plugin egress grants"
    );

    // 2. Server `reconcile_revoked_trust_roots` deletes `plugin:<id>` ai_egress_grants both
    //    on initial revocation and when a lingering egress grant remains on a disabled plugin.
    let srv_kp = generate_plugin_keypair("pub-med4-srv").expect("keygen server");
    env.control
        .add_plugin_trust_root(&AddPluginTrustRootRequest {
            key_id: srv_kp.key_id.clone(),
            label: "MED-4 Server Root".to_owned(),
            pubkey_hex: srv_kp.pubkey_hex.clone(),
        })
        .expect("add server root");
    let dummy_wasm = wat_static_json(r#"{"rendered_output":"ok"}"#);
    install_and_enable_signed_wasm(
        &env,
        &view,
        &srv_kp.key_id,
        &srv_kp.secret_key_hex,
        "srv_med4",
        &dummy_wasm,
        vec![],
    );
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "plugin:srv_med4".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant srv_med4 egress");
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "plugin:srv_med4_other".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("grant bystander srv_med4_other egress");

    env.control
        .revoke_plugin_trust_root("pub-med4-srv")
        .expect("revoke server root");
    let roots = env.control.list_plugin_trust_roots().expect("list roots");
    let disabled_srv = view
        .reconcile_revoked_trust_roots(&roots)
        .expect("reconcile revoked roots");
    assert!(disabled_srv.contains(&"srv_med4".to_owned()));
    assert!(
        !view
            .get_plugin_record("srv_med4")
            .expect("get srv_med4")
            .expect("exists")
            .enabled
    );
    assert!(
        view.check_egress_allowed("plugin:srv_med4", None, true)
            .expect("check srv_med4 egress")
            .is_none(),
        "reconcile_revoked_trust_roots must delete plugin:<id> ai_egress_grants"
    );
    assert!(
        view.check_egress_allowed("plugin:srv_med4_other", None, true)
            .expect("check srv_med4_other egress")
            .is_some(),
        "reconcile_revoked_trust_roots must preserve unrelated plugin egress grants"
    );

    // Even if an egress grant is present on an already-disabled revoked plugin, reconcile clears it.
    view.upsert_ai_egress_grant(&UpsertAiEgressGrantRequest {
        provider_id: "plugin:srv_med4".to_owned(),
        scope_kind: EgressScopeKind::All,
        scope_id: None,
        allow_metadata: true,
        allow_body: true,
        expires_in_hours: None,
    })
    .expect("re-seed lingering egress grant on disabled plugin");
    let redisabled = view
        .reconcile_revoked_trust_roots(&roots)
        .expect("re-reconcile revoked roots");
    assert!(redisabled.contains(&"srv_med4".to_owned()));
    assert!(
        view.check_egress_allowed("plugin:srv_med4", None, true)
            .expect("check lingering egress cleared")
            .is_none(),
        "reconcile_revoked_trust_roots must clear lingering plugin:<id> ai_egress_grants"
    );
}
