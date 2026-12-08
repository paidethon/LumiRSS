//! Plugin manifest schema validation, dot-free identifier hygiene, scoped vault
//! keys, and capability scope-subset checks.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr};

use sha2::{Digest, Sha256};

use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    Capability, CapabilityRequest, PluginContribution, PluginManifestV1, PluginRuntime,
};
use crate::net::{normalize_host_str, AllowlistPolicy, SsrfGuard};
use crate::rules::validate_filter_rule_input;

pub const PLUGIN_SCHEMA_VERSION: u32 = 1;
pub const PLUGIN_MANIFEST_MAX_BYTES: usize = 64 * 1024;
pub const PLUGIN_TEMPLATE_MAX_BYTES: usize = 4096;
const PLUGIN_ID_MAX_BYTES: usize = 63;
const PLUGIN_NAME_MAX_CHARS: usize = 64;
const PLUGIN_VERSION_MAX_CHARS: usize = 32;
const PLUGIN_RATIONALE_MAX_CHARS: usize = 200;
const PLUGIN_SECRET_KEY_MAX_BYTES: usize = 64;
const PLUGIN_LABEL_MAX_CHARS: usize = 128;
const PLUGIN_DESC_MAX_CHARS: usize = 512;
const PLUGIN_HOST_MAX_BYTES: usize = 253;

/// Validates a dot-free plugin identifier, excluding reserved API route segments.
pub fn validate_plugin_id(id: &str) -> LumiResult<()> {
    if matches!(id, "trust-roots" | "audit" | "registry" | "packages") {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Plugin id is reserved",
        ));
    }
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > PLUGIN_ID_MAX_BYTES {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Plugin id must be 1..=63 ASCII characters matching ^[a-z0-9]([a-z0-9_-]{0,62})$",
        ));
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Plugin id must start with a lowercase ASCII letter or digit",
        ));
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Plugin id may only contain lowercase ASCII letters, digits, '_' and '-' (no '.')",
        ));
    }
    Ok(())
}

/// Validates a plugin secret key matching `^[a-zA-Z0-9_-]{1,64}$`.
pub fn validate_secret_key(secret_key: &str) -> LumiResult<()> {
    let bytes = secret_key.as_bytes();
    if bytes.is_empty() || bytes.len() > PLUGIN_SECRET_KEY_MAX_BYTES {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Plugin secret_key must be 1..=64 ASCII characters matching ^[a-zA-Z0-9_-]{1,64}$",
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Plugin secret_key may only contain ASCII letters, digits, '_' and '-'",
        ));
    }
    Ok(())
}

/// Computes the isolated `SecretVault` key `plugin/<plugin_id>/secret/<secret_key>`.
pub fn plugin_vault_key(plugin_id: &str, secret_key: &str) -> LumiResult<String> {
    validate_plugin_id(plugin_id)?;
    validate_secret_key(secret_key)?;
    Ok(format!("plugin/{plugin_id}/secret/{secret_key}"))
}

/// Validates a bare HTTPS destination host under `AllowlistPolicy::PublicOnly`,
/// rejecting wildcards, paths, ports, credentials, operator-allowlisted hosts,
/// loopback/private/internal names, reserved IP literals, and IP-embedded hosts.
pub fn validate_allowlisted_host(raw_host: &str, ssrf_guard: &SsrfGuard) -> LumiResult<String> {
    let trimmed = raw_host.trim();
    if trimmed.is_empty() || trimmed.len() > PLUGIN_HOST_MAX_BYTES {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Allowlisted host must be 1..=253 bytes",
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '*' | '/' | '\\' | '?' | '#'))
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Allowlisted host must be a bare hostname without scheme, wildcard, path, or query",
        ));
    }

    let candidate_url = format!("https://{trimmed}");
    let checked =
        ssrf_guard.validate_url_syntax_with_policy(&candidate_url, AllowlistPolicy::PublicOnly)?;

    if checked.url.scheme() != "https"
        || checked.url.port().is_some()
        || checked.url.path() != "/"
        || checked.url.query().is_some()
        || checked.url.fragment().is_some()
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Allowlisted host must be a bare HTTPS hostname without explicit port or path",
        ));
    }

    if !checked.is_ip_literal {
        if !checked.host.contains('.') {
            return Err(LumiError::new(
                ErrorCode::SsrfBlocked,
                format!("Blocked single-label internal host '{}'", checked.host),
            ));
        }
        reject_embedded_reserved_ipv4_labels(&checked.host)?;
    }

    Ok(normalize_host_str(&checked.host))
}

fn reject_embedded_reserved_ipv4_labels(host: &str) -> LumiResult<()> {
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() >= 4 {
        for window in labels.windows(4) {
            if window.iter().all(|seg| {
                !seg.is_empty() && seg.len() <= 3 && seg.bytes().all(|b| b.is_ascii_digit())
            }) {
                let candidate = format!("{}.{}.{}.{}", window[0], window[1], window[2], window[3]);
                if let Ok(v4) = candidate.parse::<Ipv4Addr>() {
                    SsrfGuard::ensure_public_ip(IpAddr::V4(v4))?;
                }
            }
        }
    }
    Ok(())
}

/// Validates a `PluginManifestV1` and returns its lowercase SHA-256 hex digest.
pub fn validate_plugin_manifest(
    manifest: &PluginManifestV1,
    ssrf_guard: &SsrfGuard,
) -> LumiResult<String> {
    let serialized = serde_json::to_vec(manifest)?;
    if serialized.len() > PLUGIN_MANIFEST_MAX_BYTES {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!(
                "Plugin manifest exceeds maximum serialized size of {PLUGIN_MANIFEST_MAX_BYTES} bytes"
            ),
        ));
    }

    if manifest.schema_version != PLUGIN_SCHEMA_VERSION {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!(
                "Unsupported plugin schema_version {}: expected {PLUGIN_SCHEMA_VERSION}",
                manifest.schema_version
            ),
        ));
    }

    validate_plugin_id(&manifest.id)?;
    validate_bounded_text(&manifest.name, "Plugin name", 1, PLUGIN_NAME_MAX_CHARS)?;
    validate_bounded_text(
        &manifest.version,
        "Plugin version",
        1,
        PLUGIN_VERSION_MAX_CHARS,
    )?;

    semver::Version::parse(&manifest.version).map_err(|_| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            "Plugin version must be valid SemVer",
        )
    })?;
    validate_entry_digest(manifest.runtime, manifest.entry_sha256.as_deref())?;

    for cap_req in &manifest.capabilities {
        validate_bounded_text(
            &cap_req.rationale,
            "Capability rationale",
            1,
            PLUGIN_RATIONALE_MAX_CHARS,
        )?;
        validate_declared_capability(&cap_req.capability, ssrf_guard)?;
    }

    let mut contribution_ids = HashSet::new();
    for contribution in &manifest.contributions {
        let cid = validate_contribution(contribution)?;
        if !contribution_ids.insert(cid.to_string()) {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                format!("Duplicate plugin contribution id '{cid}'"),
            ));
        }
    }

    let mut service_ids = HashSet::new();
    for svc in &manifest.services {
        let sid = svc.id.trim();
        validate_bounded_text(sid, "Plugin service id", 1, 64)?;
        if !service_ids.insert(sid.to_string()) {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                format!("Duplicate plugin service id '{sid}'"),
            ));
        }
        validate_bounded_text(
            &svc.description,
            "Plugin service description",
            1,
            PLUGIN_DESC_MAX_CHARS,
        )?;
    }

    Ok(hex::encode(Sha256::digest(&serialized)))
}

pub(super) fn is_sha256_hex(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn validate_entry_digest(
    runtime: PluginRuntime,
    digest: Option<&str>,
) -> LumiResult<()> {
    match (runtime, digest) {
        (PluginRuntime::Declarative, None) => Ok(()),
        (PluginRuntime::Wasm32, Some(digest)) if is_sha256_hex(digest) => Ok(()),
        (PluginRuntime::Declarative, Some(_)) => Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Declarative plugins must not have an entry_sha256",
        )),
        (PluginRuntime::Wasm32, _) => Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Wasm32 entry_sha256 must be a 64-character lowercase hex SHA-256 digest",
        )),
    }
}

fn validate_declared_capability(cap: &Capability, ssrf_guard: &SsrfGuard) -> LumiResult<()> {
    match cap {
        Capability::ReadFencedContext { max_spans } => {
            if *max_spans == 0 {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "read_fenced_context max_spans must be at least 1",
                ));
            }
        }
        Capability::SaveAgentProposal
        | Capability::ReadAnnotations
        | Capability::ReadVocabCards
        | Capability::EmitExport => {}
        Capability::NetworkFetchAllowlisted { hosts } => {
            if hosts.is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "network_fetch_allowlisted requires at least one host",
                ));
            }
            for host in hosts {
                validate_allowlisted_host(host, ssrf_guard)?;
            }
        }
        Capability::SecretGet { secret_key } => {
            validate_secret_key(secret_key)?;
        }
        Capability::LlmInvoke {
            provider_ids,
            max_tokens_per_call,
            max_calls_per_day,
        } => {
            if provider_ids.is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "llm_invoke requires at least one provider_id",
                ));
            }
            for provider_id in provider_ids {
                validate_bounded_text(
                    provider_id,
                    "llm_invoke provider_id",
                    1,
                    PLUGIN_LABEL_MAX_CHARS,
                )?;
            }
            if *max_tokens_per_call == 0 || *max_calls_per_day == 0 {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "llm_invoke token and daily call limits must be at least 1",
                ));
            }
        }
        Capability::EmitDomainCommand { ops } => {
            if ops.is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "emit_domain_command requires at least one operation name",
                ));
            }
            for op in ops {
                validate_bounded_text(op, "emit_domain_command op", 1, 64)?;
            }
        }
    }
    Ok(())
}

fn validate_contribution(contribution: &PluginContribution) -> LumiResult<&str> {
    match contribution {
        PluginContribution::ReaderPanel {
            id,
            title,
            max_spans: _,
            template_body,
        } => {
            validate_bounded_text(id, "ReaderPanel id", 1, 64)?;
            validate_bounded_text(title, "ReaderPanel title", 1, PLUGIN_LABEL_MAX_CHARS)?;
            validate_template_bytes(template_body)?;
            Ok(id.trim())
        }
        PluginContribution::AgentPromptTool {
            id,
            name,
            description,
            max_spans: _,
            template_body,
        } => {
            validate_bounded_text(id, "AgentPromptTool id", 1, 64)?;
            validate_bounded_text(name, "AgentPromptTool name", 1, PLUGIN_LABEL_MAX_CHARS)?;
            if description.trim().chars().count() > PLUGIN_DESC_MAX_CHARS {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    format!(
                        "AgentPromptTool description exceeds {PLUGIN_DESC_MAX_CHARS} characters"
                    ),
                ));
            }
            validate_template_bytes(template_body)?;
            Ok(id.trim())
        }
        PluginContribution::NoteSection {
            id,
            heading,
            template_body,
        } => {
            validate_bounded_text(id, "NoteSection id", 1, 64)?;
            validate_bounded_text(heading, "NoteSection heading", 1, PLUGIN_LABEL_MAX_CHARS)?;
            validate_template_bytes(template_body)?;
            Ok(id.trim())
        }
        PluginContribution::RulePreset { id, name, rules } => {
            validate_bounded_text(id, "RulePreset id", 1, 64)?;
            validate_bounded_text(name, "RulePreset name", 1, PLUGIN_LABEL_MAX_CHARS)?;
            for rule in rules {
                validate_filter_rule_input(
                    &rule.name,
                    &rule.scope,
                    &rule.conditions,
                    &rule.actions,
                )?;
            }
            Ok(id.trim())
        }
        PluginContribution::EntityGlossary { id, entries } => {
            validate_bounded_text(id, "EntityGlossary id", 1, 64)?;
            for entry in entries {
                validate_bounded_text(
                    &entry.canonical_name,
                    "EntityGlossary canonical_name",
                    1,
                    PLUGIN_LABEL_MAX_CHARS,
                )?;
                for alias in &entry.aliases {
                    validate_bounded_text(
                        alias,
                        "EntityGlossary alias",
                        1,
                        PLUGIN_LABEL_MAX_CHARS,
                    )?;
                }
            }
            Ok(id.trim())
        }
    }
}

fn validate_template_bytes(template_body: &str) -> LumiResult<()> {
    if template_body.len() > PLUGIN_TEMPLATE_MAX_BYTES {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!(
                "Plugin template_body exceeds maximum size of {PLUGIN_TEMPLATE_MAX_BYTES} bytes"
            ),
        ));
    }
    Ok(())
}

fn validate_bounded_text(
    raw: &str,
    label: &str,
    min_chars: usize,
    max_chars: usize,
) -> LumiResult<()> {
    let count = raw.trim().chars().count();
    if count < min_chars || count > max_chars {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!("{label} must be {min_chars}..={max_chars} characters"),
        ));
    }
    Ok(())
}

/// Returns `true` if `requested` is covered by the declared `CapabilityRequest` list
/// with scope no wider than declared. `EmitDomainCommand` always returns `false` in M4.
pub(crate) fn is_capability_declared(
    requested: &Capability,
    declared: &[CapabilityRequest],
) -> bool {
    let caps: Vec<&Capability> = declared.iter().map(|req| &req.capability).collect();
    is_capability_covered(requested, &caps)
}

/// Returns `true` if `requested` is covered by the active granted capabilities list
/// with scope no wider than granted. `EmitDomainCommand` always returns `false` in M4.
pub(crate) fn is_capability_granted(requested: &Capability, granted: &[Capability]) -> bool {
    let caps: Vec<&Capability> = granted.iter().collect();
    is_capability_covered(requested, &caps)
}

/// Returns the tightest effective daily call limit for an authorized `LlmInvoke` request.
pub(crate) fn effective_llm_daily_limit(
    requested_provider_ids: &[String],
    requested_max_tokens: u32,
    requested_max_calls: u32,
    granted: &[Capability],
) -> Option<u32> {
    granted
        .iter()
        .filter_map(|cap| match cap {
            Capability::LlmInvoke {
                provider_ids,
                max_tokens_per_call,
                max_calls_per_day,
            } if !requested_provider_ids.is_empty()
                && requested_max_tokens >= 1
                && requested_max_tokens <= *max_tokens_per_call
                && requested_max_calls >= 1
                && requested_max_calls <= *max_calls_per_day
                && requested_provider_ids
                    .iter()
                    .all(|pid| provider_ids.iter().any(|allowed| allowed == pid)) =>
            {
                Some((*max_calls_per_day).min(requested_max_calls))
            }
            _ => None,
        })
        .max()
}

/// Returns the maximum granted `max_spans` from active `ReadFencedContext` grants.
pub(crate) fn max_granted_context_spans(granted: &[Capability]) -> Option<u16> {
    granted
        .iter()
        .filter_map(|cap| match cap {
            Capability::ReadFencedContext { max_spans } if *max_spans > 0 => Some(*max_spans),
            _ => None,
        })
        .max()
}

fn is_capability_covered(requested: &Capability, pool: &[&Capability]) -> bool {
    match requested {
        Capability::EmitDomainCommand { .. } => false,
        Capability::ReadFencedContext { max_spans } => {
            *max_spans >= 1
                && pool.iter().any(|cap| {
                    matches!(
                        cap,
                        Capability::ReadFencedContext {
                            max_spans: allowed
                        } if *max_spans <= *allowed
                    )
                })
        }
        Capability::SaveAgentProposal => pool
            .iter()
            .any(|cap| matches!(cap, Capability::SaveAgentProposal)),
        Capability::ReadAnnotations => pool
            .iter()
            .any(|cap| matches!(cap, Capability::ReadAnnotations)),
        Capability::ReadVocabCards => pool
            .iter()
            .any(|cap| matches!(cap, Capability::ReadVocabCards)),
        Capability::EmitExport => pool.iter().any(|cap| matches!(cap, Capability::EmitExport)),
        Capability::NetworkFetchAllowlisted { hosts } => {
            if hosts.is_empty() {
                return false;
            }
            let allowed_hosts: HashSet<String> = pool
                .iter()
                .filter_map(|cap| match cap {
                    Capability::NetworkFetchAllowlisted { hosts } => Some(hosts.iter()),
                    _ => None,
                })
                .flatten()
                .map(|h| normalize_host_str(h))
                .collect();
            hosts
                .iter()
                .all(|h| allowed_hosts.contains(&normalize_host_str(h)))
        }
        Capability::SecretGet { secret_key } => {
            validate_secret_key(secret_key).is_ok()
                && pool.iter().any(|cap| {
                    matches!(
                        cap,
                        Capability::SecretGet {
                            secret_key: allowed
                        } if allowed == secret_key
                    )
                })
        }
        Capability::LlmInvoke {
            provider_ids,
            max_tokens_per_call,
            max_calls_per_day,
        } => {
            !provider_ids.is_empty()
                && *max_tokens_per_call >= 1
                && *max_calls_per_day >= 1
                && pool.iter().any(|cap| match cap {
                    Capability::LlmInvoke {
                        provider_ids: allowed_providers,
                        max_tokens_per_call: allowed_tokens,
                        max_calls_per_day: allowed_calls,
                    } => {
                        *max_tokens_per_call <= *allowed_tokens
                            && *max_calls_per_day <= *allowed_calls
                            && provider_ids
                                .iter()
                                .all(|pid| allowed_providers.iter().any(|a| a == pid))
                    }
                    _ => false,
                })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{
        FilterCondition, FilterField, FilterMatchMode, FilterOperator, FilterRule,
        FilterRuleActions, FilterScope, PluginDomain, RuleValidationState,
    };

    fn base_manifest() -> PluginManifestV1 {
        PluginManifestV1 {
            schema_version: PLUGIN_SCHEMA_VERSION,
            id: "reading_helper-1".to_string(),
            name: "Reading Helper".to_string(),
            version: "0.1.0".to_string(),
            runtime: PluginRuntime::Declarative,
            domains: vec![PluginDomain::Reader],
            capabilities: vec![],
            contributions: vec![],
            services: vec![],
            entry_sha256: None,
            min_core_version: 1,
        }
    }

    #[test]
    fn validates_dot_free_ids_and_secret_keys() {
        assert!(validate_plugin_id("abc").is_ok());
        assert!(validate_plugin_id("a0_b-1").is_ok());
        assert!(validate_plugin_id(&"a".repeat(63)).is_ok());
        assert!(validate_plugin_id("").is_err());
        assert!(validate_plugin_id(&"a".repeat(64)).is_err());
        assert!(validate_plugin_id("com.example.plugin").is_err());
        assert!(validate_plugin_id("..").is_err());
        assert!(validate_plugin_id("-leading").is_err());
        assert!(validate_plugin_id("Upper").is_err());
        for reserved in ["trust-roots", "audit", "registry", "packages"] {
            assert!(validate_plugin_id(reserved).is_err());
        }

        assert!(validate_secret_key("api_Key-01").is_ok());
        assert!(validate_secret_key("").is_err());
        assert!(validate_secret_key("a*").is_err());
        assert!(validate_secret_key("a/b").is_err());
        assert!(validate_secret_key("a.b").is_err());
        assert_eq!(
            plugin_vault_key("helper", "token_1").unwrap(),
            "plugin/helper/secret/token_1"
        );
    }

    #[test]
    fn rejects_ssrf_and_operator_allowlisted_hosts() {
        let guard = SsrfGuard::new(["rsshub.internal", "internal-api.example.com"]);
        assert_eq!(
            validate_allowlisted_host("API.Example.COM", &guard).unwrap(),
            "api.example.com"
        );
        for bad in [
            "localhost",
            "127.0.0.1",
            "169.254.169.254",
            "10.0.0.5",
            "[::1]",
            "[::ffff:127.0.0.1]",
            "[64:ff9b::a9fe:a9fe]",
            "rsshub.internal",
            "internal-api.example.com",
            "metadata",
            "127.0.0.1.nip.io",
            "user:pass@api.example.com",
        ] {
            assert_eq!(
                validate_allowlisted_host(bad, &guard).unwrap_err().code(),
                ErrorCode::SsrfBlocked,
                "expected SsrfBlocked for {bad}"
            );
        }
        for malformed in [
            "",
            "*.example.com",
            "https://api.example.com",
            "api.example.com/path",
            "api.example.com:8443",
        ] {
            assert_eq!(
                validate_allowlisted_host(malformed, &guard)
                    .unwrap_err()
                    .code(),
                ErrorCode::ValidationFailed,
                "expected ValidationFailed for {malformed}"
            );
        }
    }

    #[test]
    fn enforces_semver_and_runtime_entry_coupling() {
        let guard = SsrfGuard::default();
        let mut manifest = base_manifest();
        manifest.version = "v1.2.3".into();
        assert!(validate_plugin_manifest(&manifest, &guard).is_err());
        manifest.version = "1.2.3-rc.1".into();
        manifest.entry_sha256 = Some("a".repeat(64));
        assert!(validate_plugin_manifest(&manifest, &guard).is_err());
        manifest.runtime = PluginRuntime::Wasm32;
        assert!(validate_plugin_manifest(&manifest, &guard).is_ok());
        manifest.entry_sha256 = Some("A".repeat(64));
        assert!(validate_plugin_manifest(&manifest, &guard).is_err());
        manifest.entry_sha256 = None;
        assert!(validate_plugin_manifest(&manifest, &guard).is_err());
    }

    #[test]
    fn validates_manifest_limits_rules_and_scope_subset() {
        let guard = SsrfGuard::default();
        let mut m = base_manifest();
        let hash = validate_plugin_manifest(&m, &guard).unwrap();
        assert_eq!(hash.len(), 64);

        m.contributions.push(PluginContribution::ReaderPanel {
            id: "panel".into(),
            title: "Panel".into(),
            max_spans: 4,
            template_body: "x".repeat(PLUGIN_TEMPLATE_MAX_BYTES + 1),
        });
        assert_eq!(
            validate_plugin_manifest(&m, &guard).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );

        let mut bad_rule_manifest = base_manifest();
        bad_rule_manifest
            .contributions
            .push(PluginContribution::RulePreset {
                id: "rules".into(),
                name: "Bad Regex".into(),
                rules: vec![FilterRule {
                    id: "r1".into(),
                    name: "Bomb".into(),
                    enabled: true,
                    priority: 1,
                    scope: FilterScope::All,
                    match_mode: FilterMatchMode::All,
                    conditions: vec![FilterCondition {
                        field: FilterField::Title,
                        operator: FilterOperator::MatchesRegex,
                        value: "a{100000}".into(),
                        case_sensitive: false,
                    }],
                    actions: FilterRuleActions {
                        star: Some(true),
                        ..FilterRuleActions::default()
                    },
                    validation_state: RuleValidationState::Valid,
                    invalid_reason: None,
                    created_at: 0,
                    updated_at: 0,
                }],
            });
        assert_eq!(
            validate_plugin_manifest(&bad_rule_manifest, &guard)
                .unwrap_err()
                .code(),
            ErrorCode::ValidationFailed
        );

        let declared = vec![
            CapabilityRequest {
                capability: Capability::ReadFencedContext { max_spans: 10 },
                rationale: "Show fenced excerpts".into(),
            },
            CapabilityRequest {
                capability: Capability::NetworkFetchAllowlisted {
                    hosts: vec!["api.example.com".into(), "cdn.example.com".into()],
                },
                rationale: "Lookup metadata".into(),
            },
        ];
        assert!(is_capability_declared(
            &Capability::ReadFencedContext { max_spans: 5 },
            &declared
        ));
        assert!(!is_capability_declared(
            &Capability::ReadFencedContext { max_spans: 11 },
            &declared
        ));
        assert!(is_capability_declared(
            &Capability::NetworkFetchAllowlisted {
                hosts: vec!["api.example.com".into()],
            },
            &declared
        ));
        assert!(!is_capability_declared(
            &Capability::NetworkFetchAllowlisted {
                hosts: vec!["evil.example.com".into()],
            },
            &declared
        ));
        assert!(!is_capability_declared(
            &Capability::EmitDomainCommand {
                ops: vec!["set_document_state".into()],
            },
            &declared
        ));
    }
}
