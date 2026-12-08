//! Zero-privilege capability broker and runtime evaluator for plugins.
//!
//! All storage access is mediated strictly by `&FencedStoreView<'_>`. Every
//! capability evaluation records an immutable audit row via
//! `view.append_plugin_audit(...)` before returning `Ok` or `Err`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use reqwest::{
    dns::{Addrs, Name, Resolve, Resolving},
    redirect::Policy,
    Client,
};
use sha2::{Digest, Sha256};

use crate::agent::{
    AiProviderService, FencedContextBundle, FencedHighlightItem, FencedStoreView, FencedVocabItem,
};
use crate::db::now_ms;
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    AgentProposal, AgentProposalKind, Capability, ContextPurpose, EvaluatePluginRequest,
    EvaluatePluginResponse, PluginAuditDecision, PluginContribution, PluginRecord, PluginRuntime,
    ReadingContextRequest, ScanScope,
};
use crate::net::{normalize_host_str, AllowlistPolicy, SsrfGuard};
use crate::plugin::declarative::{
    inspect_template_requirements, render_template, sanitize_plain_text, TemplateContext,
};
use crate::plugin::manifest::{
    effective_llm_daily_limit, is_capability_declared, is_capability_granted,
    max_granted_context_spans, plugin_vault_key, validate_allowlisted_host, validate_plugin_id,
    validate_secret_key,
};
use crate::secrets::SecretVault;

const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
const PLUGIN_FETCH_MAX_BYTES: usize = 256 * 1024;
const PLUGIN_FETCH_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const PLUGIN_FETCH_TOTAL_TIMEOUT: Duration = Duration::from_secs(10);
const PLUGIN_VOCAB_LIMIT: usize = 100;
const PLUGIN_LLM_SYSTEM_INSTRUCTION: &str = "You are a spoiler-safe LumiRSS plugin assistant. Answer strictly from the provided fenced <source> excerpts. Never speculate about or reveal unread chapters or future plot events.";

/// Public-only DNS resolver enforcing `SsrfGuard::ensure_public_ip` on every
/// resolved A/AAAA record unconditionally (operator allow-list is never honored
/// for plugin egress).
struct SsrfSafeDnsResolver;

impl Resolve for SsrfSafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .collect();

            if resolved.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::AddrNotAvailable,
                    format!("Host '{host}' resolved to zero addresses"),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }

            for addr in &resolved {
                if let Err(ssrf_err) = SsrfGuard::ensure_public_ip(addr.ip()) {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        ssrf_err.to_string(),
                    ))
                        as Box<dyn std::error::Error + Send + Sync>);
                }
            }

            let iter: Addrs = Box::new(resolved.into_iter());
            Ok(iter)
        })
    }
}

/// Capability-gated broker binding a single enabled plugin record to a
/// `FencedStoreView` and its currently active non-expired grants.
pub struct CapabilityBroker<'a, 'store> {
    view: &'a FencedStoreView<'store>,
    record: &'a PluginRecord,
    active_grants: Vec<Capability>,
}

impl<'a, 'store> CapabilityBroker<'a, 'store> {
    pub fn new(view: &'a FencedStoreView<'store>, record: &'a PluginRecord) -> LumiResult<Self> {
        let active_grants = view.load_plugin_active_grants(&record.plugin_id, now_ms())?;
        Ok(Self {
            view,
            record,
            active_grants,
        })
    }

    pub fn active_grants(&self) -> &[Capability] {
        &self.active_grants
    }

    fn audit_deny(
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

    fn audit_allow(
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
        let req = ReadingContextRequest {
            document_id: document_id.to_string(),
            purpose: ContextPurpose::PluginContribution,
            query: query.map(str::to_string),
            max_spans,
            max_chars: u32::from(max_spans).saturating_mul(512).clamp(512, 32_768),
            include_footnotes: false,
            max_cursor: None,
        };
        let bundle = self.view.assemble_reading_context(&req)?;
        let digest = sha256_hex(bundle.prompt_text().as_bytes());
        self.audit_allow("read_fenced_context", "granted", Some(&digest))?;
        Ok(bundle)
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

    pub fn save_agent_proposal(
        &self,
        kind: AgentProposalKind,
        payload_json: &str,
        fence_fingerprint: &str,
        scan_scope: ScanScope,
    ) -> LumiResult<AgentProposal> {
        self.check_declared_and_granted(&Capability::SaveAgentProposal)?;
        let proposal =
            self.view
                .insert_agent_proposal(kind, payload_json, fence_fingerprint, scan_scope)?;
        let digest = sha256_hex(payload_json.as_bytes());
        self.audit_allow("save_agent_proposal", "granted", Some(&digest))?;
        Ok(proposal)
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

        let normalized_host = match validate_allowlisted_host(&checked.host, ssrf_guard) {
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

        let client = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .connect_timeout(PLUGIN_FETCH_CONNECT_TIMEOUT)
            .timeout(PLUGIN_FETCH_TOTAL_TIMEOUT)
            .dns_resolver(Arc::new(SsrfSafeDnsResolver))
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
                let msg = err.to_string();
                let is_ssrf = msg.contains("Blocked private/reserved")
                    || msg.contains("PermissionDenied")
                    || msg.contains("permission denied");
                if is_ssrf {
                    self.audit_deny("network_fetch_allowlisted", "ssrf_dns_blocked", None)?;
                    return Err(LumiError::new(
                        ErrorCode::SsrfBlocked,
                        "Plugin fetch target resolved to a blocked IP address",
                    ));
                }
                self.audit_deny("network_fetch_allowlisted", "fetch_failed", None)?;
                return Err(LumiError::retryable(
                    ErrorCode::FetchFailed,
                    format!("Plugin network fetch failed: {err}"),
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

        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|err| {
            let _ = self.audit_deny("network_fetch_allowlisted", "body_read_failed", None);
            LumiError::retryable(
                ErrorCode::FetchFailed,
                format!("Failed reading plugin network response: {err}"),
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

        let since_ms = now_ms().saturating_sub(DAY_MS);
        let used_today = self.view.count_plugin_capability_calls_since(
            &self.record.plugin_id,
            "llm_invoke",
            since_ms,
        )?;
        if used_today >= daily_limit {
            self.audit_deny("llm_invoke", "daily_quota_exceeded", None)?;
            return Err(LumiError::new(
                ErrorCode::QuotaExceeded,
                format!(
                    "Plugin '{}' exceeded daily llm_invoke quota ({daily_limit})",
                    self.record.plugin_id
                ),
            ));
        }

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

        let provider_id = provider_ids[0].trim();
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

        if provider.kind.requires_egress_grant()
            && self
                .view
                .check_egress_allowed(provider_id, Some(doc_id), true)?
                .is_none()
        {
            self.audit_deny("llm_invoke", "egress_grant_required", None)?;
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                format!("Cloud AI egress grant is required for provider '{provider_id}'"),
            ));
        }

        let requested_spans = contribution_max_spans(contribution)
            .or_else(|| max_granted_context_spans(&self.active_grants))
            .unwrap_or(1);
        let bundle = self.read_fenced_context(doc_id, requested_spans, None)?;

        let prompt_raw = match contribution {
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
        let char_cap = usize::try_from(max_tokens_per_call.saturating_mul(4))
            .unwrap_or(16_384)
            .clamp(64, 32_768);
        let user_prompt = truncate_chars(&prompt_raw, char_cap);

        let model_output = match ai
            .complete_fenced(
                self.view,
                vault,
                caller_allows_private,
                provider_id,
                &bundle,
                PLUGIN_LLM_SYSTEM_INSTRUCTION,
                user_prompt,
                None,
            )
            .await
        {
            Ok(text) => text,
            Err(err) => {
                let reason = match err.code() {
                    ErrorCode::SpoilerFenceViolation => "spoiler_fence_violation",
                    ErrorCode::SsrfBlocked => "ssrf_blocked",
                    ErrorCode::Forbidden => "provider_forbidden",
                    _ => "provider_error",
                };
                self.audit_deny("llm_invoke", reason, None)?;
                return Err(err);
            }
        };

        let guard = self
            .view
            .build_output_fence_guard(bundle.anchor(), Some(user_prompt))?;
        let scan = guard.scan(&model_output);
        let output_digest = sha256_hex(model_output.as_bytes());
        if !scan.clean {
            self.audit_deny(
                "llm_invoke",
                "spoiler_fence_violation",
                Some(&output_digest),
            )?;
            return Err(LumiError::new(
                ErrorCode::SpoilerFenceViolation,
                "Plugin LLM response blocked by spoiler fence guard",
            ));
        }

        self.audit_allow("llm_invoke", "granted", Some(&output_digest))?;
        Ok((sanitize_plain_text(&model_output), bundle))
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
    validate_plugin_id(plugin_id)?;
    let record = view.get_plugin_record(plugin_id)?.ok_or_else(|| {
        LumiError::new(
            ErrorCode::NotFound,
            format!("Plugin '{plugin_id}' not found"),
        )
    })?;

    let audit_cap = req
        .invoke_capability
        .as_ref()
        .map_or("evaluate", Capability::kind_name);

    if !record.enabled {
        let _ = view.append_plugin_audit(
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

    if record.manifest.runtime == PluginRuntime::Wasm32 {
        let _ = view.append_plugin_audit(
            plugin_id,
            audit_cap,
            PluginAuditDecision::Deny,
            "wasm32_deferred_to_m5",
            None,
        )?;
        return Err(LumiError::new(
            ErrorCode::Forbidden,
            "Wasm32 plugin runtime is deferred to M5",
        ));
    }

    let broker = CapabilityBroker::new(view, &record)?;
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
            &broker,
            view,
            vault,
            ssrf_guard,
            ai,
            caller_allows_private,
            &record,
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
        });
    };

    let cid = contribution_id(contrib).to_string();
    let (rendered_output, manifest) =
        evaluate_contribution(&broker, contrib, req.document_id.as_deref())?;
    Ok(EvaluatePluginResponse {
        plugin_id: record.plugin_id.clone(),
        contribution_id: Some(cid),
        rendered_output,
        manifest,
    })
}

#[allow(clippy::too_many_arguments)]
async fn evaluate_invoked_capability(
    broker: &CapabilityBroker<'_, '_>,
    view: &FencedStoreView<'_>,
    vault: &SecretVault,
    ssrf_guard: &SsrfGuard,
    ai: &AiProviderService,
    caller_allows_private: bool,
    record: &PluginRecord,
    req: &EvaluatePluginRequest,
    selected_contribution: Option<&PluginContribution>,
    invoked: &Capability,
) -> LumiResult<EvaluatePluginResponse> {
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
            })
        }
        Capability::SaveAgentProposal => {
            broker.check_declared_and_granted(&Capability::SaveAgentProposal)?;
            let (body, manifest, fence_fingerprint) = match selected_contribution {
                Some(contrib) => {
                    let (rendered, maybe_manifest) =
                        evaluate_contribution(broker, contrib, req.document_id.as_deref())?;
                    let fp = match maybe_manifest.as_ref() {
                        Some(m) => m.cursor_fingerprint.clone(),
                        None => resolve_doc_fingerprint(view, req.document_id.as_deref())?,
                    };
                    (rendered, maybe_manifest, fp)
                }
                None => {
                    let fp = resolve_doc_fingerprint(view, req.document_id.as_deref())?;
                    (
                        format!("Proposal drafted by plugin '{}'", record.plugin_id),
                        None,
                        fp,
                    )
                }
            };
            let payload_json = serde_json::json!({
                "source": "plugin",
                "plugin_id": record.plugin_id,
                "contribution_id": cid,
                "document_id": req.document_id,
                "body": body,
            })
            .to_string();
            let proposal = broker.save_agent_proposal(
                AgentProposalKind::Note,
                &payload_json,
                &fence_fingerprint,
                ScanScope::Full,
            )?;
            Ok(EvaluatePluginResponse {
                plugin_id: record.plugin_id.clone(),
                contribution_id: cid,
                rendered_output: format!("proposal:{}", proposal.id),
                manifest,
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

fn resolve_doc_fingerprint(
    view: &FencedStoreView<'_>,
    document_id: Option<&str>,
) -> LumiResult<String> {
    match document_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(doc_id) => Ok(view.resolve_anchor(doc_id, None)?.fingerprint().to_string()),
        None => Ok("plugin:no-document".to_string()),
    }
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

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
