//! Zero-privilege capability broker and runtime evaluator for plugins.
//!
//! All storage access is mediated strictly by `&FencedStoreView<'_>`. Every
//! capability evaluation records an immutable audit row via
//! `view.append_plugin_audit(...)` before returning `Ok` or `Err`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use reqwest::{redirect::Policy, Client};

use crate::agent::citation::extract_inline_citations;
use crate::agent::{
    AiProviderService, FencedContextBundle, FencedHighlightItem, FencedStoreView, FencedVocabItem,
};
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    now_ms, AgentProposal, AgentProposalKind, AgentProposalState, AgentProposerKind,
    AiProviderKind, Capability, CitationAnchor, CitationState, CitedStatement, ContextPurpose,
    EvaluatePluginRequest, EvaluatePluginResponse, PluginAuditDecision, PluginContribution,
    PluginRecord, PluginRuntime, PluginTrustRoot, ProposedDomainCommand, ReadingContextRequest,
    RuntimeHabitat, ScanScope, SynthesisNoteKind, UserRole,
};
use crate::net::{normalize_host_str, AllowlistPolicy, SsrfGuard, SsrfSafeDnsResolver};
use crate::plugin::declarative::{
    inspect_template_requirements, render_template, sanitize_plain_text, TemplateContext,
};
use crate::plugin::manifest::{
    effective_llm_daily_limit, is_capability_declared, is_capability_granted,
    max_granted_context_spans, plugin_vault_key, validate_allowlisted_host, validate_plugin_id,
    validate_secret_key,
};
use crate::secrets::SecretVault;
use crate::synthesis::extract::validate_and_compile_proposed_command;

use super::{signing::sha256_hex, wasm_host, PLUGIN_MUTATIONS};

const SPOILER_WINDOW_MS: i64 = 600_000;
const SPOILER_STRIKE_LIMIT: u32 = 3;
const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
const PLUGIN_FETCH_MAX_BYTES: usize = 256 * 1024;
const PLUGIN_FETCH_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const PLUGIN_FETCH_TOTAL_TIMEOUT: Duration = Duration::from_secs(10);
const PLUGIN_VOCAB_LIMIT: usize = 100;
const PLUGIN_LLM_SYSTEM_INSTRUCTION: &str = "You are a spoiler-safe LumiRSS plugin assistant. Answer strictly from the provided fenced <source> excerpts. Never speculate about or reveal unread chapters or future plot events.";

#[derive(Default)]
pub(super) struct TaintedContext {
    pub(super) tainted: bool,
    pub(super) tainted_requires_all_scope: bool,
    pub(super) tainted_doc_ids: BTreeSet<String>,
}

impl TaintedContext {
    fn egress_scopes(&self) -> impl Iterator<Item = Option<&str>> {
        let needs_all = self.tainted_requires_all_scope || self.tainted_doc_ids.is_empty();
        needs_all
            .then_some(None)
            .into_iter()
            .chain(self.tainted_doc_ids.iter().map(|id| Some(id.as_str())))
    }
}

struct LlmInvocation<'a> {
    provider_ids: &'a [String],
    max_tokens_per_call: u32,
    max_calls_per_day: u32,
    document_id: Option<&'a str>,
    prompt: LlmPrompt<'a>,
}

enum LlmPrompt<'a> {
    Contribution(Option<&'a PluginContribution>),
    Custom(&'a str, &'a TaintedContext),
}

/// Capability-gated broker binding a single enabled plugin record to a
/// `FencedStoreView` and its currently active non-expired grants.
pub struct CapabilityBroker<'a, 'store> {
    view: &'a FencedStoreView<'store>,
    record: &'a PluginRecord,
    active_grants: Vec<Capability>,
    spoiler_denial_recorded: AtomicBool,
}

impl<'a, 'store> CapabilityBroker<'a, 'store> {
    pub fn new(view: &'a FencedStoreView<'store>, record: &'a PluginRecord) -> LumiResult<Self> {
        let active_grants = view.load_plugin_active_grants(&record.plugin_id, now_ms())?;
        if active_grants != record.granted_capabilities {
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "Plugin grants changed before evaluation",
            ));
        }
        Ok(Self {
            view,
            record,
            active_grants,
            spoiler_denial_recorded: AtomicBool::new(false),
        })
    }

    pub fn active_grants(&self) -> &[Capability] {
        &self.active_grants
    }

    pub(super) fn record(&self) -> &PluginRecord {
        self.record
    }

    pub(super) fn ensure_current(&self) -> LumiResult<()> {
        let current = self.view.get_plugin_record(&self.record.plugin_id)?;
        if current.is_some_and(|current| {
            current.enabled
                && current.manifest_sha256 == self.record.manifest_sha256
                && current.publisher_key_id == self.record.publisher_key_id
                && current.publisher_pubkey_fingerprint == self.record.publisher_pubkey_fingerprint
                && current.granted_capabilities == self.active_grants
        }) {
            return Ok(());
        }
        self.audit_deny("evaluate", "plugin_policy_changed", None)?;
        Err(LumiError::new(
            ErrorCode::Forbidden,
            "Plugin installation or grants changed during evaluation",
        ))
    }

    pub(super) fn load_wasm_bytecode(&self) -> LumiResult<Vec<u8>> {
        self.view
            .get_plugin_wasm_bytecode(&self.record.plugin_id)?
            .ok_or_else(|| {
                LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Installed plugin bytecode is missing",
                )
            })
    }

    pub(super) fn audit_spoiler(&self, capability: &str, digest: Option<&str>) -> LumiResult<()> {
        let _mutation = PLUGIN_MUTATIONS.lock();
        if self.spoiler_denial_recorded.load(Ordering::Relaxed) {
            return Ok(());
        }
        // An overlapping invocation may have already tripped the breaker and disabled the plugin.
        // Do not disclose another fence result after the denial budget has run out.
        if self
            .view
            .get_plugin_record(&self.record.plugin_id)?
            .is_none_or(|current| !current.enabled)
        {
            return Err(spoiler_breaker_error());
        }
        self.audit_deny(capability, "spoiler_fence_violation", digest)?;
        self.spoiler_denial_recorded.store(true, Ordering::Relaxed);
        if self.view.record_plugin_spoiler_strike(
            &self.record.plugin_id,
            SPOILER_WINDOW_MS,
            SPOILER_STRIKE_LIMIT,
        )? {
            self.audit_deny(capability, "spoiler_circuit_breaker_tripped", None)?;
        }
        Ok(())
    }

    pub(super) fn audit_deny(
        &self,
        capability: &str,
        reason: &str,
        payload_sha256: Option<&str>,
    ) -> LumiResult<()> {
        let _ = self.view.append_plugin_audit(
            &self.record.plugin_id,
            capability,
            PluginAuditDecision::Deny,
            reason,
            payload_sha256,
        )?;
        Ok(())
    }

    pub(super) fn audit_allow(
        &self,
        capability: &str,
        reason: &str,
        payload_sha256: Option<&str>,
    ) -> LumiResult<()> {
        let _ = self.view.append_plugin_audit(
            &self.record.plugin_id,
            capability,
            PluginAuditDecision::Allow,
            reason,
            payload_sha256,
        )?;
        Ok(())
    }

    /// Checks that `required` is both declared in the manifest and present in
    /// `active_grants` within scope. On failure, records an immutable `'deny'`
    /// audit row BEFORE returning `ErrorCode::Forbidden`.
    pub fn check_declared_and_granted(&self, required: &Capability) -> LumiResult<()> {
        let kind = required.kind_name();
        if matches!(required, Capability::EmitDomainCommand { .. }) {
            self.audit_deny(kind, "emit_domain_command_disabled_in_m4", None)?;
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "emit_domain_command capability is disabled in M4",
            ));
        }
        if !is_capability_declared(required, &self.record.manifest.capabilities) {
            self.audit_deny(kind, "capability_not_declared", None)?;
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                format!(
                    "Plugin '{}' did not declare capability '{kind}'",
                    self.record.plugin_id
                ),
            ));
        }
        if !is_capability_granted(required, &self.active_grants) {
            self.audit_deny(kind, "capability_not_granted", None)?;
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                format!(
                    "Plugin '{}' lacks an active grant for '{kind}'",
                    self.record.plugin_id
                ),
            ));
        }
        Ok(())
    }

    pub fn read_fenced_context(
        &self,
        document_id: &str,
        max_spans: u16,
        query: Option<&str>,
    ) -> LumiResult<FencedContextBundle> {
        let required = Capability::ReadFencedContext { max_spans };
        self.check_declared_and_granted(&required)?;
        let bundle = self.assemble_bundle(document_id, max_spans, query)?;
        let digest = sha256_hex(bundle.prompt_text().as_bytes());
        self.audit_allow("read_fenced_context", "granted", Some(&digest))?;
        Ok(bundle)
    }

    fn assemble_bundle(
        &self,
        document_id: &str,
        max_spans: u16,
        query: Option<&str>,
    ) -> LumiResult<FencedContextBundle> {
        let req = ReadingContextRequest {
            document_id: document_id.to_string(),
            purpose: ContextPurpose::PluginContribution,
            query: query.map(str::to_string),
            max_spans,
            max_chars: u32::from(max_spans).saturating_mul(512).clamp(512, 32_768),
            include_footnotes: false,
            max_cursor: None,
        };
        self.view.assemble_reading_context(&req)
    }

    /// An anchor-only bundle for host-side scans. This bypasses no guest read grant:
    /// neither its spans nor its prompt are exposed to the guest.
    pub(super) fn output_bundle_for(&self, document_id: &str) -> LumiResult<FencedContextBundle> {
        self.assemble_bundle(document_id, 0, None)
    }

    pub(super) fn scan_output<'b>(
        &self,
        output: &str,
        bundles: impl IntoIterator<Item = &'b FencedContextBundle>,
    ) -> LumiResult<ScanScope> {
        let mut scope = ScanScope::Full;
        for bundle in bundles {
            let guard = self.view.build_output_fence_guard(bundle.anchor(), None)?;
            let scan = guard.scan(output);
            if !scan.clean {
                return Err(LumiError::new(
                    ErrorCode::SpoilerFenceViolation,
                    "Plugin output blocked by the spoiler fence",
                ));
            }
            if scan.scope == ScanScope::Partial {
                scope = ScanScope::Partial;
            }
        }
        Ok(scope)
    }

    pub(super) fn verify_rendered_citations(
        &self,
        output: &str,
        citations: &[CitationAnchor],
        bundles: &[FencedContextBundle],
    ) -> LumiResult<()> {
        let asserted: BTreeSet<_> = citations
            .iter()
            .map(|anchor| {
                (
                    anchor.document_id.as_str(),
                    anchor.chapter_index,
                    anchor.block_index,
                    anchor.sentence_index,
                )
            })
            .collect();
        if extract_inline_citations(output)
            .into_iter()
            .any(|(id, chapter, block, sentence)| {
                !asserted.contains(&(id.as_str(), chapter, block, sentence))
            })
        {
            return Err(citation_violation());
        }
        self.verify_output_citations(citations, bundles)
    }

    fn verify_output_citations(
        &self,
        citations: &[CitationAnchor],
        bundles: &[FencedContextBundle],
    ) -> LumiResult<()> {
        let mut by_doc: BTreeMap<&str, Vec<CitationAnchor>> = BTreeMap::new();
        for citation in citations {
            by_doc
                .entry(&citation.document_id)
                .or_default()
                .push(citation.clone());
        }
        for (doc_id, anchors) in by_doc {
            let mut matched = false;
            for bundle in bundles
                .iter()
                .filter(|bundle| bundle.anchor().document_id() == doc_id)
            {
                matched = true;
                let mut statements = vec![CitedStatement {
                    text: String::new(),
                    anchors: anchors.clone(),
                    state: CitationState::Unresolvable,
                }];
                self.view
                    .verify_citations(bundle.anchor(), false, &mut statements)?;
                if !statements.first().is_some_and(|statement| {
                    matches!(
                        statement.state,
                        CitationState::Verified | CitationState::Drifted
                    )
                }) {
                    return Err(citation_violation());
                }
            }
            if !matched {
                return Err(citation_violation());
            }
        }
        Ok(())
    }

    pub fn read_highlights(&self, document_id: &str) -> LumiResult<Vec<FencedHighlightItem>> {
        self.check_declared_and_granted(&Capability::ReadAnnotations)?;
        let items = self.view.fenced_highlights(document_id, None)?;
        let digest = sha256_hex(format!("{document_id}:{}", items.len()).as_bytes());
        self.audit_allow("read_annotations", "granted", Some(&digest))?;
        Ok(items)
    }

    pub fn read_due_vocab(&self) -> LumiResult<Vec<FencedVocabItem>> {
        self.check_declared_and_granted(&Capability::ReadVocabCards)?;
        let items = self.view.fenced_due_vocab(None, PLUGIN_VOCAB_LIMIT)?;
        let digest = sha256_hex(format!("vocab:{}", items.len()).as_bytes());
        self.audit_allow("read_vocab_cards", "granted", Some(&digest))?;
        Ok(items)
    }

    pub(super) fn save_typed_proposal(
        &self,
        command: &ProposedDomainCommand,
        document_id: Option<&str>,
        touched: &[FencedContextBundle],
    ) -> LumiResult<AgentProposal> {
        self.check_declared_and_granted(&Capability::SaveAgentProposal)?;
        let (kind, command_doc, citations) = proposal_scope(command);
        let mut bundles = touched.to_vec();
        let referenced_docs: BTreeSet<_> = command_doc
            .into_iter()
            .chain(document_id)
            .chain(
                citations
                    .iter()
                    .map(|citation| citation.document_id.as_str()),
            )
            .collect();
        for doc in referenced_docs {
            if !bundles
                .iter()
                .any(|bundle| bundle.anchor().document_id() == doc)
            {
                bundles.push(self.output_bundle_for(doc)?);
            }
        }
        let primary_doc = command_doc
            .or(document_id)
            .or_else(|| citations.first().map(|c| c.document_id.as_str()));
        let primary_bundle = match primary_doc {
            Some(doc) => bundles
                .iter()
                .find(|bundle| bundle.anchor().document_id() == doc),
            None => bundles.first(),
        };
        let fingerprint =
            primary_bundle.map_or("plugin:no-document", |bundle| bundle.anchor().fingerprint());
        let proposer_id = format!("plugin:{}", self.record.plugin_id);
        let validated = validate_and_compile_proposed_command(
            self.view,
            kind,
            command,
            fingerprint,
            &proposer_id,
        )?;
        let value = serde_json::to_value(&validated)?;
        let mut text = String::new();
        collect_proposal_strings(&value, &mut text);
        let scan_scope = self.scan_output(&text, &bundles)?;
        self.verify_output_citations(proposal_scope(&validated).2, &bundles)?;
        let payload_json = serde_json::to_string(&validated)?;
        let _mutation = PLUGIN_MUTATIONS.lock();
        self.ensure_current()?;
        let proposal = self.view.insert_attributed_agent_proposal(
            kind,
            &payload_json,
            fingerprint,
            scan_scope,
            AgentProposalState::NeedsConfirmation,
            AgentProposerKind::Plugin,
            &proposer_id,
        )?;
        let digest = sha256_hex(payload_json.as_bytes());
        self.audit_allow("save_agent_proposal", "granted", Some(&digest))?;
        Ok(proposal)
    }

    pub(super) fn emit_export(
        &self,
        raw: &str,
        bundles: &[FencedContextBundle],
    ) -> LumiResult<String> {
        self.check_declared_and_granted(&Capability::EmitExport)?;
        self.scan_output(raw, bundles)?;
        let output = sanitize_plain_text(raw);
        if output != raw {
            self.scan_output(&output, bundles)?;
        }
        self.audit_allow(
            "emit_export",
            "granted",
            Some(&sha256_hex(output.as_bytes())),
        )?;
        Ok(output)
    }

    pub fn get_secret(&self, vault: &SecretVault, secret_key: &str) -> LumiResult<Option<String>> {
        if validate_secret_key(secret_key).is_err() {
            self.audit_deny("secret_get", "invalid_secret_key", None)?;
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "Invalid plugin secret_key syntax",
            ));
        }
        let required = Capability::SecretGet {
            secret_key: secret_key.to_string(),
        };
        self.check_declared_and_granted(&required)?;
        let _mutation = PLUGIN_MUTATIONS.lock();
        self.ensure_current()?;
        let scoped_key = plugin_vault_key(&self.record.plugin_id, secret_key)?;
        let value = vault.get(&scoped_key)?;
        let key_digest = sha256_hex(scoped_key.as_bytes());
        self.audit_allow("secret_get", "granted", Some(&key_digest))?;
        Ok(value)
    }

    pub async fn network_fetch(
        &self,
        ssrf_guard: &SsrfGuard,
        raw_url: &str,
    ) -> LumiResult<Vec<u8>> {
        self.network_fetch_allowlisted(ssrf_guard, raw_url, &TaintedContext::default())
            .await
    }

    pub(super) async fn network_fetch_allowlisted(
        &self,
        ssrf_guard: &SsrfGuard,
        raw_url: &str,
        taint: &TaintedContext,
    ) -> LumiResult<Vec<u8>> {
        self.ensure_current()?;
        let checked = match ssrf_guard
            .validate_url_syntax_with_policy(raw_url, AllowlistPolicy::PublicOnly)
        {
            Ok(v) => v,
            Err(err) => {
                self.audit_deny("network_fetch_allowlisted", "ssrf_blocked", None)?;
                return Err(err);
            }
        };
        if checked.url.scheme() != "https" {
            self.audit_deny("network_fetch_allowlisted", "non_https_scheme", None)?;
            return Err(LumiError::new(
                ErrorCode::SsrfBlocked,
                "Plugin network_fetch_allowlisted requires https:// scheme",
            ));
        }
        if checked.url.port().is_some() {
            self.audit_deny("network_fetch_allowlisted", "explicit_port_blocked", None)?;
            return Err(LumiError::new(
                ErrorCode::SsrfBlocked,
                "Plugin network_fetch_allowlisted forbids explicit non-default ports",
            ));
        }

        let host = checked.url.host_str().unwrap_or(&checked.host);
        let normalized_host = match validate_allowlisted_host(host, ssrf_guard) {
            Ok(host) => host,
            Err(err) => {
                self.audit_deny("network_fetch_allowlisted", "host_policy_blocked", None)?;
                return Err(err);
            }
        };

        let required = Capability::NetworkFetchAllowlisted {
            hosts: vec![normalized_host],
        };
        self.check_declared_and_granted(&required)?;
        self.check_network_egress(taint, checked.url.as_str())?;

        let client = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .connect_timeout(PLUGIN_FETCH_CONNECT_TIMEOUT)
            .timeout(PLUGIN_FETCH_TOTAL_TIMEOUT)
            .dns_resolver(Arc::new(SsrfSafeDnsResolver::public_only()))
            .build()
            .map_err(|err| {
                LumiError::new(
                    ErrorCode::Internal,
                    format!("Failed to construct plugin HTTP client: {err}"),
                )
            })?;

        let mut resp = match client.get(checked.url.as_str()).send().await {
            Ok(r) => r,
            Err(err) => {
                if super::registry::blocked_dns_error(&err) {
                    self.audit_deny("network_fetch_allowlisted", "ssrf_dns_blocked", None)?;
                    return Err(LumiError::new(
                        ErrorCode::SsrfBlocked,
                        "Plugin fetch target resolved to a blocked IP address",
                    ));
                }
                self.audit_deny("network_fetch_allowlisted", "fetch_failed", None)?;
                return Err(LumiError::retryable(
                    ErrorCode::FetchFailed,
                    "Plugin network fetch failed",
                ));
            }
        };

        if resp.status().is_redirection() {
            self.audit_deny("network_fetch_allowlisted", "redirect_blocked", None)?;
            return Err(LumiError::new(
                ErrorCode::SsrfBlocked,
                "Redirects are forbidden for plugin network_fetch_allowlisted",
            ));
        }

        if !resp.status().is_success() {
            self.audit_deny("network_fetch_allowlisted", "http_status_error", None)?;
            return Err(LumiError::retryable(
                ErrorCode::FetchFailed,
                "Plugin network request failed",
            ));
        }

        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|_| {
            let _ = self.audit_deny("network_fetch_allowlisted", "body_read_failed", None);
            LumiError::retryable(
                ErrorCode::FetchFailed,
                "Failed reading plugin network response",
            )
        })? {
            if body.len().saturating_add(chunk.len()) > PLUGIN_FETCH_MAX_BYTES {
                self.audit_deny("network_fetch_allowlisted", "response_too_large", None)?;
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    format!(
                        "Plugin network response exceeds maximum size of {PLUGIN_FETCH_MAX_BYTES} bytes"
                    ),
                ));
            }
            body.extend_from_slice(&chunk);
        }

        let digest = sha256_hex(&body);
        self.audit_allow("network_fetch_allowlisted", "granted", Some(&digest))?;
        Ok(body)
    }

    fn check_network_egress(&self, taint: &TaintedContext, url: &str) -> LumiResult<()> {
        let has_co_granted_read_cap = self.record.granted_capabilities.iter().any(|cap| {
            matches!(
                cap,
                Capability::ReadFencedContext { .. }
                    | Capability::ReadAnnotations
                    | Capability::ReadVocabCards
                    | Capability::LlmInvoke { .. }
                    | Capability::EmitExport
                    | Capability::SaveAgentProposal
            )
        });
        if !taint.tainted && !has_co_granted_read_cap {
            return Ok(());
        }
        let provider_id = format!("plugin:{}", self.record.plugin_id);
        let grants = taint
            .egress_scopes()
            .map(|doc_id| {
                Ok((
                    doc_id,
                    self.view.check_egress_allowed(&provider_id, doc_id, true)?,
                ))
            })
            .collect::<LumiResult<Vec<_>>>()?;
        let allowed = grants.iter().all(|(_, grant)| grant.is_some());
        let digest = sha256_hex(url.as_bytes());
        for (doc_id, grant_id) in grants {
            self.view.record_ai_egress_log(
                &provider_id,
                doc_id,
                None,
                "plugin-network",
                grant_id.as_deref(),
                0,
                url.chars().count(),
                &digest,
                0,
                "skipped",
                if allowed {
                    "granted"
                } else {
                    "tainted_egress_blocked"
                },
            )?;
        }
        if !allowed {
            self.audit_deny(
                "network_fetch_allowlisted",
                "tainted_egress_blocked",
                Some(&digest),
            )?;
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "Plugin network fetch requires separate fenced body egress grants",
            ));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn invoke_llm(
        &self,
        vault: &SecretVault,
        ai: &AiProviderService,
        caller_allows_private: bool,
        provider_ids: &[String],
        max_tokens_per_call: u32,
        max_calls_per_day: u32,
        document_id: Option<&str>,
        contribution: Option<&PluginContribution>,
    ) -> LumiResult<(String, FencedContextBundle)> {
        let result = self
            .invoke_llm_inner(
                vault,
                ai,
                caller_allows_private,
                LlmInvocation {
                    provider_ids,
                    max_tokens_per_call,
                    max_calls_per_day,
                    document_id,
                    prompt: LlmPrompt::Contribution(contribution),
                },
            )
            .await;
        if matches!(&result, Err(err) if err.code() == ErrorCode::SpoilerFenceViolation) {
            self.audit_spoiler("llm_invoke", None)?;
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn invoke_llm_custom_prompt(
        &self,
        vault: &SecretVault,
        ai: &AiProviderService,
        caller_allows_private: bool,
        provider_id: &str,
        document_id: Option<&str>,
        prompt: &str,
        taint: &TaintedContext,
    ) -> LumiResult<(String, FencedContextBundle)> {
        let limits = self
            .active_grants
            .iter()
            .filter_map(|cap| match cap {
                Capability::LlmInvoke {
                    provider_ids,
                    max_tokens_per_call,
                    max_calls_per_day,
                } if provider_ids.iter().any(|id| id == provider_id) => {
                    Some((*max_calls_per_day, *max_tokens_per_call))
                }
                _ => None,
            })
            .max();
        let Some((max_calls_per_day, max_tokens_per_call)) = limits else {
            self.audit_deny("llm_invoke", "capability_not_granted", None)?;
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "Plugin has no active LLM grant for this provider",
            ));
        };
        self.invoke_llm_inner(
            vault,
            ai,
            caller_allows_private,
            LlmInvocation {
                provider_ids: &[provider_id.to_owned()],
                max_tokens_per_call,
                max_calls_per_day,
                document_id,
                prompt: LlmPrompt::Custom(prompt, taint),
            },
        )
        .await
    }

    async fn invoke_llm_inner(
        &self,
        vault: &SecretVault,
        ai: &AiProviderService,
        caller_allows_private: bool,
        invocation: LlmInvocation<'_>,
    ) -> LumiResult<(String, FencedContextBundle)> {
        self.ensure_current()?;
        let LlmInvocation {
            provider_ids,
            max_tokens_per_call,
            max_calls_per_day,
            document_id,
            prompt,
        } = invocation;
        let required = Capability::LlmInvoke {
            provider_ids: provider_ids.to_vec(),
            max_tokens_per_call,
            max_calls_per_day,
        };
        self.check_declared_and_granted(&required)?;

        let daily_limit = effective_llm_daily_limit(
            provider_ids,
            max_tokens_per_call,
            max_calls_per_day,
            &self.active_grants,
        )
        .ok_or_else(|| {
            let _ = self.audit_deny("llm_invoke", "capability_not_granted", None);
            LumiError::new(
                ErrorCode::Forbidden,
                "Plugin lacks an active llm_invoke grant matching the requested scope",
            )
        })?;

        let doc_id = match document_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => id,
            None => {
                self.audit_deny("llm_invoke", "missing_document_id", None)?;
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "document_id is required for plugin llm_invoke",
                ));
            }
        };

        let provider_id = provider_ids.first().map(String::as_str).ok_or_else(|| {
            LumiError::new(
                ErrorCode::Forbidden,
                "Plugin LLM invocation requires a granted provider",
            )
        })?;
        if provider_id.trim() != provider_id {
            self.audit_deny("llm_invoke", "invalid_provider_id", None)?;
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Invalid plugin LLM provider id",
            ));
        }
        let Some(provider) = self.view.get_ai_provider(vault, provider_id)? else {
            self.audit_deny("llm_invoke", "provider_not_found", None)?;
            return Err(LumiError::new(
                ErrorCode::NotFound,
                format!("AI provider '{provider_id}' not found"),
            ));
        };
        if !provider.enabled {
            self.audit_deny("llm_invoke", "provider_disabled", None)?;
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                format!("AI provider '{provider_id}' is disabled"),
            ));
        }

        let is_public_literal = provider
            .endpoint_url
            .as_deref()
            .and_then(|u| url::Url::parse(u).ok())
            .and_then(|u| {
                u.host_str()
                    .and_then(|h| h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok())
            })
            .is_some_and(|ip| !crate::net::is_strictly_local_or_private_ip(ip));
        let requires_grant = provider.kind.requires_egress_grant()
            || (provider.kind == AiProviderKind::Ollama
                && (!provider.allow_private_endpoint
                    || !caller_allows_private
                    || is_public_literal));
        let doc_grant = if provider.kind == AiProviderKind::LocalDeterministic {
            None
        } else {
            self.view
                .check_egress_allowed(provider_id, Some(doc_id), true)?
        };
        let mut all_scopes_have_body_grant = doc_grant.is_some();
        // A custom prompt can contain previously returned reads or fence decisions from other
        // scopes; evaluate every tainted scope unconditionally (even when doc_grant is None) so
        // private-enabled Ollama stays locked to NonPublicOnly unless all scopes have body grants.
        if provider.kind != AiProviderKind::LocalDeterministic {
            if let LlmPrompt::Custom(_, taint) = &prompt {
                let has_co_granted_read_cap = self.record.granted_capabilities.iter().any(|cap| {
                    matches!(
                        cap,
                        Capability::ReadFencedContext { .. }
                            | Capability::ReadAnnotations
                            | Capability::ReadVocabCards
                            | Capability::EmitExport
                            | Capability::SaveAgentProposal
                    )
                });
                if taint.tainted || has_co_granted_read_cap {
                    for scope in taint.egress_scopes() {
                        if self
                            .view
                            .check_egress_allowed(provider_id, scope, true)?
                            .is_none()
                        {
                            all_scopes_have_body_grant = false;
                        }
                    }
                }
            }
        }
        if requires_grant && !all_scopes_have_body_grant {
            self.audit_deny("llm_invoke", "egress_grant_required", None)?;
            let message = if doc_grant.is_none() {
                format!("AI body egress grant is required for provider '{provider_id}'")
            } else {
                "AI body egress is not granted for all plugin read scopes".to_owned()
            };
            return Err(LumiError::new(ErrorCode::Forbidden, message));
        }

        let granted_spans = max_granted_context_spans(&self.active_grants).unwrap_or(1);
        let (bundle, prompt_raw) = match prompt {
            LlmPrompt::Contribution(contribution) => {
                let spans = contribution_max_spans(contribution).unwrap_or(granted_spans);
                let bundle = self.read_fenced_context(doc_id, spans, None)?;
                let text = match contribution {
                    Some(
                        PluginContribution::ReaderPanel { template_body, .. }
                        | PluginContribution::AgentPromptTool { template_body, .. }
                        | PluginContribution::NoteSection { template_body, .. },
                    ) => render_template_with_broker(self, template_body, Some(doc_id), Some(&bundle))?,
                    _ => format!(
                        "Summarize the {} fenced spans from '{}' strictly within the visible cursor.",
                        bundle.spans().len(),
                        sanitize_plain_text(bundle.document_title())
                    ),
                };
                (bundle, text)
            }
            LlmPrompt::Custom(text, _) => {
                // The LLM grant authorizes context assembly for this call. The
                // bundle itself is not released to the guest without a read grant.
                (
                    self.assemble_bundle(doc_id, granted_spans, None)?,
                    text.to_owned(),
                )
            }
        };
        let char_cap = usize::try_from(max_tokens_per_call.saturating_mul(4))
            .unwrap_or(16_384)
            .clamp(64, 32_768);
        let user_prompt = truncate_chars(&prompt_raw, char_cap);

        if !self
            .view
            .reserve_plugin_daily_llm_quota(&self.record.plugin_id, daily_limit, DAY_MS)?
        {
            self.audit_deny("llm_invoke", "daily_quota_exceeded", None)?;
            return Err(LumiError::new(
                ErrorCode::QuotaExceeded,
                format!(
                    "Plugin '{}' exceeded daily llm_invoke quota ({daily_limit})",
                    self.record.plugin_id
                ),
            ));
        }

        let model_output = match ai
            .complete_fenced_with_egress_policy(
                self.view,
                vault,
                caller_allows_private,
                provider_id,
                &bundle,
                PLUGIN_LLM_SYSTEM_INSTRUCTION,
                user_prompt,
                None,
                None,
                true,
                all_scopes_have_body_grant,
            )
            .await
        {
            Ok(text) => text,
            Err(err) if err.code() == ErrorCode::SpoilerFenceViolation => return Err(err),
            Err(err) => {
                let reason = match err.code() {
                    ErrorCode::SsrfBlocked => "ssrf_blocked",
                    ErrorCode::Forbidden
                        if provider.kind == AiProviderKind::Ollama
                            && !all_scopes_have_body_grant =>
                    {
                        "egress_grant_required"
                    }
                    ErrorCode::Forbidden => "provider_forbidden",
                    _ => "provider_error",
                };
                self.audit_deny("llm_invoke", reason, None)?;
                return Err(err);
            }
        };

        let guard = self.view.build_output_fence_guard(bundle.anchor(), None)?;
        let output = sanitize_plain_text(&model_output);
        let output_digest = sha256_hex(model_output.as_bytes());
        if !guard.scan(&model_output).clean
            || (output != model_output && !guard.scan(&output).clean)
        {
            return Err(LumiError::new(
                ErrorCode::SpoilerFenceViolation,
                "Plugin LLM response blocked by spoiler fence guard",
            ));
        }

        self.audit_allow("llm_invoke", "granted", Some(&output_digest))?;
        Ok((output, bundle))
    }
}

/// Evaluates an installed plugin under strict zero-privilege capability gating.
pub async fn evaluate_plugin(
    view: &FencedStoreView<'_>,
    vault: &SecretVault,
    ssrf_guard: &SsrfGuard,
    ai: &AiProviderService,
    caller_allows_private: bool,
    plugin_id: &str,
    req: &EvaluatePluginRequest,
) -> LumiResult<EvaluatePluginResponse> {
    let roots = view.list_local_plugin_trust_roots()?;
    evaluate_plugin_inner(
        view,
        vault,
        ssrf_guard,
        ai,
        caller_allows_private,
        true,
        &roots,
        plugin_id,
        req,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn evaluate_plugin_with_policy(
    view: &FencedStoreView<'_>,
    vault: &SecretVault,
    ssrf_guard: &SsrfGuard,
    ai: &AiProviderService,
    habitat: RuntimeHabitat,
    role: UserRole,
    trusted_roots: &[PluginTrustRoot],
    plugin_id: &str,
    req: &EvaluatePluginRequest,
) -> LumiResult<EvaluatePluginResponse> {
    let local_or_admin = habitat == RuntimeHabitat::DesktopLocal || role == UserRole::Admin;
    evaluate_plugin_inner(
        view,
        vault,
        ssrf_guard,
        ai,
        local_or_admin,
        local_or_admin,
        trusted_roots,
        plugin_id,
        req,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn evaluate_plugin_inner(
    view: &FencedStoreView<'_>,
    vault: &SecretVault,
    ssrf_guard: &SsrfGuard,
    ai: &AiProviderService,
    caller_allows_private: bool,
    allow_unsigned_dev: bool,
    trusted_roots: &[PluginTrustRoot],
    plugin_id: &str,
    req: &EvaluatePluginRequest,
) -> LumiResult<EvaluatePluginResponse> {
    validate_plugin_id(plugin_id)?;
    let audit_cap = req
        .invoke_capability
        .as_ref()
        .map_or("evaluate", Capability::kind_name);
    let record = read_authorized_plugin(
        view,
        vault,
        trusted_roots,
        plugin_id,
        audit_cap,
        allow_unsigned_dev,
    )?;
    let broker = CapabilityBroker::new(view, &record)?;
    let result = match record.manifest.runtime {
        PluginRuntime::Wasm32 => {
            wasm_host::evaluate_wasm_plugin(
                &broker,
                vault,
                ssrf_guard,
                ai,
                caller_allows_private,
                req,
            )
            .await
        }
        PluginRuntime::Declarative => {
            evaluate_declarative_plugin(&broker, vault, ssrf_guard, ai, caller_allows_private, req)
                .await
        }
    };
    if matches!(&result, Err(err) if err.code() == ErrorCode::SpoilerFenceViolation) {
        broker.audit_spoiler(audit_cap, None)?;
    }
    result
}

fn read_authorized_plugin(
    view: &FencedStoreView<'_>,
    vault: &SecretVault,
    trusted_roots: &[PluginTrustRoot],
    plugin_id: &str,
    audit_cap: &str,
    allow_unsigned_dev: bool,
) -> LumiResult<PluginRecord> {
    let _mutation = PLUGIN_MUTATIONS.lock();
    let record = view.get_plugin_record(plugin_id)?.ok_or_else(|| {
        LumiError::new(
            ErrorCode::NotFound,
            format!("Plugin '{plugin_id}' not found"),
        )
    })?;
    if record.signature_verified {
        let active_match = trusted_roots.iter().any(|root| {
            root.revoked_at.is_none()
                && record.publisher_key_id.as_deref() == Some(root.key_id.as_str())
                && record.publisher_pubkey_fingerprint.as_deref()
                    == Some(root.fingerprint_sha256.as_str())
        });
        if !active_match {
            let audit = view.append_plugin_audit(
                plugin_id,
                audit_cap,
                PluginAuditDecision::Deny,
                "publisher_trust_root_revoked",
                None,
            );
            let disabled = view.disable_plugin_and_clear_grants(plugin_id);
            let wiped = vault.remove_prefix(&format!("plugin/{plugin_id}/secret/"));
            disabled?;
            wiped?;
            audit?;
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "Plugin publisher trust root is no longer active",
            ));
        }
    } else if !allow_unsigned_dev {
        view.append_plugin_audit(
            plugin_id,
            audit_cap,
            PluginAuditDecision::Deny,
            "unsigned_dev_not_allowed",
            None,
        )?;
        return Err(LumiError::new(
            ErrorCode::Forbidden,
            "Unsigned plugins require desktop local or admin access",
        ));
    }
    if !record.enabled {
        view.append_plugin_audit(
            plugin_id,
            audit_cap,
            PluginAuditDecision::Deny,
            "plugin_disabled",
            None,
        )?;
        return Err(LumiError::new(
            ErrorCode::Forbidden,
            format!("Plugin '{plugin_id}' is disabled"),
        ));
    }
    Ok(record)
}

fn spoiler_breaker_error() -> LumiError {
    LumiError::new(
        ErrorCode::Forbidden,
        "Plugin disabled by the spoiler fence circuit breaker",
    )
}

async fn evaluate_declarative_plugin(
    broker: &CapabilityBroker<'_, '_>,
    vault: &SecretVault,
    ssrf_guard: &SsrfGuard,
    ai: &AiProviderService,
    caller_allows_private: bool,
    req: &EvaluatePluginRequest,
) -> LumiResult<EvaluatePluginResponse> {
    let record = broker.record();
    let plugin_id = &record.plugin_id;
    let selected_contribution = match req.contribution_id.as_deref() {
        Some(cid) => {
            let found = record
                .manifest
                .contributions
                .iter()
                .find(|c| contribution_id(c) == cid)
                .ok_or_else(|| {
                    LumiError::new(
                        ErrorCode::NotFound,
                        format!("Contribution '{cid}' not found in plugin '{plugin_id}'"),
                    )
                })?;
            Some(found)
        }
        None => None,
    };

    if let Some(ref invoked) = req.invoke_capability {
        return evaluate_invoked_capability(
            broker,
            vault,
            ssrf_guard,
            ai,
            caller_allows_private,
            req,
            selected_contribution,
            invoked,
        )
        .await;
    }

    let contribution = selected_contribution.or_else(|| record.manifest.contributions.first());
    let Some(contrib) = contribution else {
        return Ok(EvaluatePluginResponse {
            plugin_id: record.plugin_id.clone(),
            contribution_id: None,
            rendered_output: String::new(),
            manifest: None,
            fuel_consumed: None,
            runtime: Some(record.manifest.runtime),
        });
    };

    let cid = contribution_id(contrib).to_string();
    let (rendered_output, manifest) =
        evaluate_contribution(broker, contrib, req.document_id.as_deref())?;
    Ok(EvaluatePluginResponse {
        plugin_id: record.plugin_id.clone(),
        contribution_id: Some(cid),
        rendered_output,
        manifest,
        fuel_consumed: None,
        runtime: Some(record.manifest.runtime),
    })
}

#[allow(clippy::too_many_arguments)]
async fn evaluate_invoked_capability(
    broker: &CapabilityBroker<'_, '_>,
    vault: &SecretVault,
    ssrf_guard: &SsrfGuard,
    ai: &AiProviderService,
    caller_allows_private: bool,
    req: &EvaluatePluginRequest,
    selected_contribution: Option<&PluginContribution>,
    invoked: &Capability,
) -> LumiResult<EvaluatePluginResponse> {
    let record = broker.record();
    let cid = selected_contribution.map(|c| contribution_id(c).to_string());
    match invoked {
        Capability::EmitDomainCommand { .. } => {
            broker.check_declared_and_granted(invoked)?;
            unreachable!("EmitDomainCommand is always denied in M4")
        }
        Capability::ReadFencedContext { max_spans } => {
            let required = Capability::ReadFencedContext {
                max_spans: *max_spans,
            };
            broker.check_declared_and_granted(&required)?;
            let doc_id = require_doc_id(broker, "read_fenced_context", req.document_id.as_deref())?;
            let bundle = broker.read_fenced_context(doc_id, *max_spans, None)?;
            let rendered_output = match selected_contribution {
                Some(
                    PluginContribution::ReaderPanel { template_body, .. }
                    | PluginContribution::AgentPromptTool { template_body, .. }
                    | PluginContribution::NoteSection { template_body, .. },
                ) => {
                    render_template_with_broker(broker, template_body, Some(doc_id), Some(&bundle))?
                }
                _ => bundle
                    .spans()
                    .iter()
                    .map(|s| sanitize_plain_text(&s.text))
                    .collect::<Vec<_>>()
                    .join("\n"),
            };
            Ok(EvaluatePluginResponse {
                plugin_id: record.plugin_id.clone(),
                contribution_id: cid,
                rendered_output,
                manifest: Some(bundle.manifest().clone()),
                fuel_consumed: None,
                runtime: Some(record.manifest.runtime),
            })
        }
        Capability::ReadAnnotations => {
            broker.check_declared_and_granted(&Capability::ReadAnnotations)?;
            let doc_id = require_doc_id(broker, "read_annotations", req.document_id.as_deref())?;
            let items = broker.read_highlights(doc_id)?;
            let rendered_output = items
                .iter()
                .map(|item| {
                    let excerpt = sanitize_plain_text(&item.excerpt);
                    let comment = sanitize_plain_text(&item.user_comment);
                    if comment.is_empty() {
                        format!(
                            "[{}:{}:{}] {}",
                            item.chapter_index, item.block_index, item.sentence_index, excerpt
                        )
                    } else {
                        format!(
                            "[{}:{}:{}] {} ({})",
                            item.chapter_index,
                            item.block_index,
                            item.sentence_index,
                            excerpt,
                            comment
                        )
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(EvaluatePluginResponse {
                plugin_id: record.plugin_id.clone(),
                contribution_id: cid,
                rendered_output,
                manifest: None,
                fuel_consumed: None,
                runtime: Some(record.manifest.runtime),
            })
        }
        Capability::ReadVocabCards => {
            let items = broker.read_due_vocab()?;
            let rendered_output = items
                .iter()
                .map(|item| {
                    format!(
                        "{}: {}",
                        sanitize_plain_text(&item.word),
                        sanitize_plain_text(&item.definition)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(EvaluatePluginResponse {
                plugin_id: record.plugin_id.clone(),
                contribution_id: cid,
                rendered_output,
                manifest: None,
                fuel_consumed: None,
                runtime: Some(record.manifest.runtime),
            })
        }
        Capability::SaveAgentProposal => {
            broker.check_declared_and_granted(&Capability::SaveAgentProposal)?;
            let (body, manifest) = match selected_contribution {
                Some(contrib) => {
                    evaluate_contribution(broker, contrib, req.document_id.as_deref())?
                }
                None => (
                    format!("Proposal drafted by plugin '{}'", record.plugin_id),
                    None,
                ),
            };
            let command = ProposedDomainCommand::ProposeSynthesisNote {
                title: cid.clone().unwrap_or_else(|| record.plugin_id.clone()),
                note_kind: SynthesisNoteKind::Synthesis,
                markdown: body,
                entity_ids: Vec::new(),
                anchors: Vec::new(),
            };
            let proposal = broker.save_typed_proposal(&command, req.document_id.as_deref(), &[])?;
            Ok(EvaluatePluginResponse {
                plugin_id: record.plugin_id.clone(),
                contribution_id: cid,
                rendered_output: format!("proposal:{}", proposal.id),
                manifest,
                fuel_consumed: None,
                runtime: Some(record.manifest.runtime),
            })
        }
        Capability::EmitExport => {
            broker.check_declared_and_granted(&Capability::EmitExport)?;
            let (rendered_output, manifest) = match selected_contribution {
                Some(contrib) => {
                    evaluate_contribution(broker, contrib, req.document_id.as_deref())?
                }
                None => (
                    format!(
                        "export:{}:{}",
                        record.plugin_id,
                        sanitize_plain_text(&record.manifest.version)
                    ),
                    None,
                ),
            };
            let digest = sha256_hex(rendered_output.as_bytes());
            broker.audit_allow("emit_export", "granted", Some(&digest))?;
            Ok(EvaluatePluginResponse {
                plugin_id: record.plugin_id.clone(),
                contribution_id: cid,
                rendered_output,
                manifest,
                fuel_consumed: None,
                runtime: Some(record.manifest.runtime),
            })
        }
        Capability::SecretGet { secret_key } => {
            let value = broker.get_secret(vault, secret_key)?;
            // Never echo raw secret plaintext in evaluation responses.
            let status = if value.is_some() {
                "present"
            } else {
                "missing"
            };
            Ok(EvaluatePluginResponse {
                plugin_id: record.plugin_id.clone(),
                contribution_id: cid,
                rendered_output: format!("secret:{secret_key}:{status}"),
                manifest: None,
                fuel_consumed: None,
                runtime: Some(record.manifest.runtime),
            })
        }
        Capability::NetworkFetchAllowlisted { hosts } => {
            if hosts.is_empty() {
                broker.audit_deny("network_fetch_allowlisted", "empty_hosts", None)?;
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "network_fetch_allowlisted requires at least one host",
                ));
            }
            let mut normalized = Vec::with_capacity(hosts.len());
            for host in hosts {
                match validate_allowlisted_host(host, ssrf_guard) {
                    Ok(h) => normalized.push(h),
                    Err(err) => {
                        broker.audit_deny("network_fetch_allowlisted", "ssrf_blocked", None)?;
                        return Err(err);
                    }
                }
            }
            broker.check_declared_and_granted(&Capability::NetworkFetchAllowlisted {
                hosts: normalized.clone(),
            })?;
            let target_host = normalize_host_str(&normalized[0]);
            let target_url = if target_host.contains(':') {
                format!("https://[{target_host}]/")
            } else {
                format!("https://{target_host}/")
            };
            let bytes = broker.network_fetch(ssrf_guard, &target_url).await?;
            let text = sanitize_plain_text(&String::from_utf8_lossy(&bytes));
            Ok(EvaluatePluginResponse {
                plugin_id: record.plugin_id.clone(),
                contribution_id: cid,
                rendered_output: text,
                manifest: None,
                fuel_consumed: None,
                runtime: Some(record.manifest.runtime),
            })
        }
        Capability::LlmInvoke {
            provider_ids,
            max_tokens_per_call,
            max_calls_per_day,
        } => {
            let (output, bundle) = broker
                .invoke_llm(
                    vault,
                    ai,
                    caller_allows_private,
                    provider_ids,
                    *max_tokens_per_call,
                    *max_calls_per_day,
                    req.document_id.as_deref(),
                    selected_contribution,
                )
                .await?;
            Ok(EvaluatePluginResponse {
                plugin_id: record.plugin_id.clone(),
                contribution_id: cid,
                rendered_output: output,
                manifest: Some(bundle.manifest().clone()),
                fuel_consumed: None,
                runtime: Some(record.manifest.runtime),
            })
        }
    }
}

fn evaluate_contribution(
    broker: &CapabilityBroker<'_, '_>,
    contrib: &PluginContribution,
    document_id: Option<&str>,
) -> LumiResult<(String, Option<crate::models::FenceManifest>)> {
    match contrib {
        PluginContribution::ReaderPanel {
            max_spans,
            template_body,
            ..
        }
        | PluginContribution::AgentPromptTool {
            max_spans,
            template_body,
            ..
        } => {
            let reqs = inspect_template_requirements(template_body)?;
            let bundle = if reqs.uses_context {
                let spans = (*max_spans).max(1);
                broker.check_declared_and_granted(&Capability::ReadFencedContext {
                    max_spans: spans,
                })?;
                let doc_id = require_doc_id(broker, "read_fenced_context", document_id)?;
                Some(broker.read_fenced_context(doc_id, spans, None)?)
            } else {
                None
            };
            let rendered =
                render_template_with_broker(broker, template_body, document_id, bundle.as_ref())?;
            Ok((rendered, bundle.map(|b| b.manifest().clone())))
        }
        PluginContribution::NoteSection { template_body, .. } => {
            let reqs = inspect_template_requirements(template_body)?;
            let bundle = if reqs.uses_context {
                let spans = max_granted_context_spans(broker.active_grants()).unwrap_or(1);
                broker.check_declared_and_granted(&Capability::ReadFencedContext {
                    max_spans: spans,
                })?;
                let doc_id = require_doc_id(broker, "read_fenced_context", document_id)?;
                Some(broker.read_fenced_context(doc_id, spans, None)?)
            } else {
                None
            };
            let rendered =
                render_template_with_broker(broker, template_body, document_id, bundle.as_ref())?;
            Ok((rendered, bundle.map(|b| b.manifest().clone())))
        }
        PluginContribution::RulePreset { name, rules, .. } => Ok((
            format!(
                "rule_preset:{} ({} rules)",
                sanitize_plain_text(name),
                rules.len()
            ),
            None,
        )),
        PluginContribution::EntityGlossary { id, entries } => Ok((
            format!(
                "entity_glossary:{} ({} entries)",
                sanitize_plain_text(id),
                entries.len()
            ),
            None,
        )),
    }
}

fn render_template_with_broker(
    broker: &CapabilityBroker<'_, '_>,
    template_body: &str,
    document_id: Option<&str>,
    bundle: Option<&FencedContextBundle>,
) -> LumiResult<String> {
    let reqs = inspect_template_requirements(template_body)?;
    let highlights = if reqs.uses_highlights {
        broker.check_declared_and_granted(&Capability::ReadAnnotations)?;
        let doc_id = require_doc_id(broker, "read_annotations", document_id)?;
        Some(broker.read_highlights(doc_id)?)
    } else {
        None
    };
    let vocab = if reqs.uses_vocab {
        Some(broker.read_due_vocab()?)
    } else {
        None
    };
    render_template(
        template_body,
        &TemplateContext {
            bundle,
            highlights: highlights.as_deref(),
            vocab: vocab.as_deref(),
        },
    )
}

fn require_doc_id<'a>(
    broker: &CapabilityBroker<'_, '_>,
    capability_kind: &str,
    document_id: Option<&'a str>,
) -> LumiResult<&'a str> {
    match document_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => Ok(id),
        None => {
            broker.audit_deny(capability_kind, "missing_document_id", None)?;
            Err(LumiError::new(
                ErrorCode::ValidationFailed,
                format!("document_id is required for capability '{capability_kind}'"),
            ))
        }
    }
}

fn proposal_scope(
    command: &ProposedDomainCommand,
) -> (AgentProposalKind, Option<&str>, &[CitationAnchor]) {
    match command {
        ProposedDomainCommand::ProposeKnowledgeEntity { .. } => {
            (AgentProposalKind::Entity, None, &[])
        }
        ProposedDomainCommand::ProposeKnowledgeEdge { evidence, .. } => {
            (AgentProposalKind::Edge, None, evidence)
        }
        ProposedDomainCommand::ProposeSynthesisNote { anchors, .. } => {
            (AgentProposalKind::Note, None, anchors)
        }
        ProposedDomainCommand::ProposeAnnotation { document_id, .. } => {
            (AgentProposalKind::Annotation, Some(document_id), &[])
        }
        ProposedDomainCommand::ProposeVocabCard { document_id, .. } => {
            (AgentProposalKind::VocabCard, document_id.as_deref(), &[])
        }
    }
}

fn collect_proposal_strings(value: &serde_json::Value, out: &mut String) {
    match value {
        serde_json::Value::String(text) => {
            out.push_str(text);
            out.push('\n');
        }
        serde_json::Value::Array(values) => {
            for value in values {
                collect_proposal_strings(value, out);
            }
        }
        serde_json::Value::Object(values) => {
            for value in values.values() {
                collect_proposal_strings(value, out);
            }
        }
        _ => {}
    }
}

fn citation_violation() -> LumiError {
    LumiError::new(
        ErrorCode::SpoilerFenceViolation,
        "Plugin citation is not verified inside the active fence",
    )
}

fn contribution_id(contrib: &PluginContribution) -> &str {
    match contrib {
        PluginContribution::ReaderPanel { id, .. }
        | PluginContribution::AgentPromptTool { id, .. }
        | PluginContribution::NoteSection { id, .. }
        | PluginContribution::RulePreset { id, .. }
        | PluginContribution::EntityGlossary { id, .. } => id.as_str(),
    }
}

fn contribution_max_spans(contrib: Option<&PluginContribution>) -> Option<u16> {
    match contrib {
        Some(
            PluginContribution::ReaderPanel { max_spans, .. }
            | PluginContribution::AgentPromptTool { max_spans, .. },
        ) if *max_spans > 0 => Some(*max_spans),
        _ => None,
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => &text[..byte_idx],
        None => text,
    }
}
