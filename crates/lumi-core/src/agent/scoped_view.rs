//! Self-contained, scope-restricted spoiler-fenced gatekeeper for external MCP clients.
//!
//! All fields are strictly private with ZERO `Deref` and ZERO `inner()` accessor so `crate::mcp`
//! can only invoke the high-level fenced operations declared here.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use chrono::{NaiveDate, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::agent::provider::LOCAL_AI_PROVIDER_ID;
use crate::agent::raw_access::proposed_knowledge_target;
use crate::agent::{AiProviderService, FenceAnchor, FencedStoreView, FencedVocabItem};
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    now_ms, AgentAskRequest, AgentAskResponse, AgentCardsRequest, AgentCardsResponse,
    AgentProposal, AgentProposalKind, AgentProposalState, AgentProposerKind, AgentSummaryRequest,
    AgentSummaryResponse, AiProviderKind, CitationAnchor, CitationState, CitedStatement,
    ContextPurpose, DailyDigestRecord, DocumentKind, DocumentStreamItem,
    GenerateDailyDigestRequest, McpAccessScope, McpKnowledgeGraphView, McpSubmitProposalRequest,
    ProposedDomainCommand, ReadingContextRequest, ReadingContextResponse, ReadingCursor, ScanScope,
};
use crate::secrets::SecretVault;
use crate::synthesis::extract::{
    build_character_concept_cards_attributed, build_character_concept_cards_with_options,
    validate_and_compile_proposed_command,
};
use crate::synthesis::summarize::{
    ask_reading_agent_with_owner, generate_daily_digest_with_check, summarize_document_with_check,
    write_fenced_markdown_bullet,
};

pub(crate) const MCP_EGRESS_PROVIDER_ID: &str = "mcp_external";
const UNIFORM_ANCHOR_ERR: &str =
    "Proposed anchor is outside the current spoiler fence or could not be verified";
const KNOWLEDGE_TARGET_CONFLICT: &str =
    "Proposed knowledge item conflicts with current workspace state";
const MAX_DIGEST_RECENT_LIBRARY_GUARDS: usize = 8;
const MAX_MCP_PROPOSAL_TITLE_CHARS: usize = 200;
const MAX_MCP_PROPOSAL_SUMMARY_BYTES: usize = 16 * 1024;
const MAX_MCP_CONTEXT_SPANS: u32 = 200;
const MAX_MCP_CONTEXT_CHARS: u32 = 65_536;
const MAX_MCP_STREAM_LIMIT: usize = 100;
const MAX_MCP_VOCAB_LIMIT: usize = 200;

/// Scope-enforcing wrapper around `&FencedStoreView` exposed exclusively to MCP transports.
///
/// Enforces:
/// - All fields strictly private (`no Deref`, `no inner()`).
/// - `ReadFencedOnly` strictly validates `provider.kind == AiProviderKind::LocalDeterministic`
///   (never matching provider ID strings alone), performs zero agent/domain state writes
///   (`persist_thread = false`, `persist_proposals = false`, `generate_if_missing = false`),
///   and denies `submit_proposal` with `ErrorCode::Forbidden`.
/// - Zero query exemption (`trusted_user_query = None`) on every MCP tool invocation.
/// - `"mcp_external"` `ai_egress_grants` checks (`Document > Source > Folder > All`) and
///   `ai_egress_log` audit recording for body-carrying responses.
pub struct ScopedFencedView<'a> {
    view: &'a FencedStoreView<'a>,
    vault: &'a SecretVault,
    ai: &'a AiProviderService,
    scope: McpAccessScope,
    caller_allows_private: bool,
    session_tag: String,
    authorizer: Option<&'a (dyn Fn() -> LumiResult<()> + Send + Sync)>,
}

impl<'a> ScopedFencedView<'a> {
    pub fn new(
        view: &'a FencedStoreView<'a>,
        vault: &'a SecretVault,
        ai: &'a AiProviderService,
        scope: McpAccessScope,
        caller_allows_private: bool,
        session_tag: String,
    ) -> Self {
        let clean_tag = session_tag.trim();
        let normalized_tag = if clean_tag.is_empty() {
            "mcp:anonymous".to_string()
        } else {
            clean_tag.chars().take(128).collect()
        };
        Self {
            view,
            vault,
            ai,
            scope,
            caller_allows_private,
            session_tag: normalized_tag,
            authorizer: None,
        }
    }

    pub fn with_authorizer(
        mut self,
        authorizer: &'a (dyn Fn() -> LumiResult<()> + Send + Sync),
    ) -> Self {
        self.authorizer = Some(authorizer);
        self
    }

    fn check_authorized(&self) -> LumiResult<()> {
        if let Some(auth) = self.authorizer {
            auth()?;
        }
        Ok(())
    }

    pub fn scope(&self) -> McpAccessScope {
        // This introspection method is infallible; never advertise write access after revocation.
        self.check_authorized()
            .map_or(McpAccessScope::ReadFencedOnly, |()| self.scope)
    }

    pub fn session_tag(&self) -> &str {
        self.check_authorized()
            .map_or("", |()| self.session_tag.as_str())
    }

    pub fn query_stream(
        &self,
        query: Option<&str>,
        unread_only: bool,
        starred_only: bool,
        folder: Option<&str>,
        limit: usize,
    ) -> LumiResult<Vec<DocumentStreamItem>> {
        self.check_authorized()?;
        let bounded_limit = limit.min(MAX_MCP_STREAM_LIMIT);
        if bounded_limit == 0 {
            return Ok(Vec::new());
        }
        let has_global = self.view.check_mcp_egress_allowed(None, false).is_ok();
        if !has_global
            && !self
                .view
                .has_any_active_egress_grant(MCP_EGRESS_PROVIDER_ID)?
        {
            self.log_egress_denied(None, "mcp_query_stream")?;
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "External MCP egress denied: grant explicit 'mcp_external' permission for this scope first",
            ));
        }

        let candidates =
            self.view
                .query_fenced_stream_items(query, unread_only, starred_only, folder, 200)?;
        let mut allowed = Vec::with_capacity(bounded_limit.min(candidates.len()));
        for mut item in candidates {
            if self
                .view
                .check_egress_allowed(MCP_EGRESS_PROVIDER_ID, Some(&item.id), false)?
                .is_some()
            {
                if let Some(body_grant) =
                    self.view
                        .check_egress_allowed(MCP_EGRESS_PROVIDER_ID, Some(&item.id), true)?
                {
                    item.summary = self.view.fenced_visible_excerpt(&item.id, 200)?;
                    if !item.summary.is_empty() {
                        self.log_body_egress_ok(
                            Some(&item.id),
                            "mcp_query_stream",
                            Some(&body_grant),
                            1,
                            "mcp_query_stream",
                            item.summary.chars().count(),
                        )?;
                    }
                }
                allowed.push(item);
                if allowed.len() >= bounded_limit {
                    break;
                }
            }
        }
        self.check_authorized()?;
        Ok(allowed)
    }

    pub fn get_fenced_context(
        &self,
        document_id: &str,
        max_cursor: Option<ReadingCursor>,
        max_spans: u32,
        max_chars: u32,
        include_footnotes: bool,
    ) -> LumiResult<ReadingContextResponse> {
        self.check_authorized()?;
        let doc_id = document_id.trim();
        let grant_id = self.require_body_egress(Some(doc_id), "mcp_get_fenced_context")?;
        let spans_cap = u16::try_from(max_spans.clamp(1, MAX_MCP_CONTEXT_SPANS))
            .unwrap_or(MAX_MCP_CONTEXT_SPANS as u16);
        let chars_cap = max_chars.clamp(1, MAX_MCP_CONTEXT_CHARS);

        let bundle = self.view.assemble_reading_context(&ReadingContextRequest {
            document_id: doc_id.to_string(),
            purpose: ContextPurpose::SpoilerSafeChat,
            query: None,
            max_spans: spans_cap,
            max_chars: chars_cap,
            include_footnotes,
            max_cursor,
        })?;

        let response_chars: usize = bundle.spans().iter().map(|s| s.text.chars().count()).sum();
        self.log_body_egress_ok(
            Some(bundle.anchor().document_id()),
            bundle.anchor().fingerprint(),
            Some(&grant_id),
            bundle.spans().len(),
            "mcp_get_fenced_context",
            response_chars,
        )?;

        Ok(ReadingContextResponse {
            document_id: bundle.anchor().document_id().to_string(),
            manifest: bundle.manifest().clone(),
            spans: bundle.spans().to_vec(),
        })
    }

    pub async fn summarize_fenced(
        &self,
        req: &AgentSummaryRequest,
    ) -> LumiResult<AgentSummaryResponse> {
        self.check_authorized()?;
        let provider_id = self.ensure_provider_allowed(req.provider_id.as_deref())?;
        let doc_id = req.document_id.trim();
        let grant_id = self.require_body_egress(Some(doc_id), "mcp_summarize")?;
        let effective_req = AgentSummaryRequest {
            document_id: req.document_id.clone(),
            target_sentences: req.target_sentences,
            include_footnotes: req.include_footnotes,
            provider_id: Some(provider_id),
            max_cursor: req.max_cursor.clone(),
        };
        let check = || self.check_body_authorized(Some(doc_id), "mcp_summarize");
        check()?;
        let resp = summarize_document_with_check(
            self.view,
            self.ai,
            self.vault,
            self.caller_allows_private,
            &effective_req,
            Some(&check),
        )
        .await;
        check()?;
        let resp = resp?;

        let response_chars: usize = resp.statements.iter().map(|s| s.text.chars().count()).sum();
        self.log_body_egress_ok(
            Some(&resp.document_id),
            &resp.manifest.cursor_fingerprint,
            Some(&grant_id),
            resp.statements.len(),
            "mcp_summarize",
            response_chars,
        )?;
        Ok(resp)
    }

    pub async fn build_cards_fenced(
        &self,
        req: &AgentCardsRequest,
    ) -> LumiResult<AgentCardsResponse> {
        self.check_authorized()?;
        let doc_id = req.document_id.trim();
        let grant_id = self.require_body_egress(Some(doc_id), "mcp_build_cards")?;
        let check = || self.check_body_authorized(Some(doc_id), "mcp_build_cards");
        let resp = if self.scope == McpAccessScope::ReadFencedOnly {
            build_character_concept_cards_with_options(self.view, req, false)?
        } else {
            build_character_concept_cards_attributed(
                self.view,
                req,
                true,
                AgentProposerKind::Mcp,
                &self.session_tag,
                Some(&check),
            )?
        };
        check()?;

        let response_chars: usize = resp
            .cards
            .iter()
            .map(|c| c.canonical_name.chars().count() + c.summary.chars().count())
            .sum();
        self.log_body_egress_ok(
            Some(&resp.document_id),
            &resp.manifest.cursor_fingerprint,
            Some(&grant_id),
            resp.cards.len(),
            "mcp_build_cards",
            response_chars,
        )?;
        Ok(resp)
    }

    pub async fn ask_fenced(&self, req: &AgentAskRequest) -> LumiResult<AgentAskResponse> {
        self.check_authorized()?;
        let provider_id = self.ensure_provider_allowed(req.provider_id.as_deref())?;
        let doc_id = req.document_id.trim();
        let grant_id = self.require_body_egress(Some(doc_id), "mcp_ask")?;
        let persist_thread = self.scope == McpAccessScope::ReadAndPropose;
        let effective_req = AgentAskRequest {
            document_id: req.document_id.clone(),
            thread_id: req.thread_id.clone(),
            question: req.question.clone(),
            include_footnotes: req.include_footnotes,
            provider_id: Some(provider_id),
            max_cursor: req.max_cursor.clone(),
        };
        // External MCP callers NEVER receive the trusted_user_query guard exemption (H3 / L3).
        let owner_tag = format!("mcp:{}", self.session_tag);
        let check = || self.check_body_authorized(Some(doc_id), "mcp_ask");
        check()?;
        let resp = ask_reading_agent_with_owner(
            self.view,
            self.ai,
            self.vault,
            self.caller_allows_private,
            &effective_req,
            persist_thread,
            false,
            &owner_tag,
            Some(&check),
        )
        .await;
        check()?;
        let resp = resp?;

        self.log_body_egress_ok(
            Some(&effective_req.document_id),
            &resp.manifest.cursor_fingerprint,
            Some(&grant_id),
            resp.matched_spans,
            &effective_req.question,
            resp.answer.content.chars().count(),
        )?;
        Ok(resp)
    }

    pub fn get_knowledge_graph(
        &self,
        filter_document_id: Option<&str>,
    ) -> LumiResult<McpKnowledgeGraphView> {
        self.check_authorized()?;
        let clean_filter = filter_document_id.map(str::trim).filter(|s| !s.is_empty());
        let grant_id = if let Some(doc_id) = clean_filter {
            Some(self.require_body_egress(Some(doc_id), "mcp_knowledge_graph")?)
        } else {
            match self.view.check_mcp_egress_allowed(None, true) {
                Ok(gid) => Some(gid),
                Err(_)
                    if self
                        .view
                        .has_any_active_egress_grant(MCP_EGRESS_PROVIDER_ID)? =>
                {
                    None
                }
                Err(err) => {
                    self.log_egress_denied(None, "mcp_knowledge_graph")?;
                    return Err(err);
                }
            }
        };

        let graph = self
            .view
            .fenced_knowledge_graph_view_with_egress(clean_filter, Some(MCP_EGRESS_PROVIDER_ID))?;

        let response_chars: usize = graph
            .entities
            .iter()
            .map(|e| e.canonical_name.chars().count() + e.description.chars().count())
            .sum::<usize>()
            + graph
                .edges
                .iter()
                .flat_map(|e| &e.evidence)
                .map(|a| a.quote_prefix.chars().count())
                .sum::<usize>();
        self.log_body_egress_ok(
            clean_filter,
            "mcp_knowledge_graph",
            grant_id.as_deref(),
            graph.entities.len() + graph.edges.len(),
            "mcp_knowledge_graph",
            response_chars,
        )?;
        Ok(graph)
    }

    pub fn submit_proposal(&self, req: &McpSubmitProposalRequest) -> LumiResult<AgentProposal> {
        self.check_authorized()?;
        if self.scope != McpAccessScope::ReadAndPropose {
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "ReadFencedOnly MCP scope cannot submit proposals",
            ));
        }
        let title = req.title.trim();
        let title_chars = title.chars().count();
        if title_chars == 0
            || title_chars > MAX_MCP_PROPOSAL_TITLE_CHARS
            || title.chars().any(char::is_control)
        {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                format!(
                    "Proposal title must be 1 to {MAX_MCP_PROPOSAL_TITLE_CHARS} printable characters"
                ),
            ));
        }
        if req.summary_md.len() > MAX_MCP_PROPOSAL_SUMMARY_BYTES {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Proposal summary_md exceeds size budget",
            ));
        }

        let is_anchor_sensitive = matches!(
            req.command,
            ProposedDomainCommand::ProposeAnnotation { .. }
                | ProposedDomainCommand::ProposeVocabCard { .. }
        );
        let primary_doc = req
            .document_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut referenced_docs = BTreeSet::<String>::new();
        if let Some(doc_id) = primary_doc {
            referenced_docs.insert(doc_id.to_string());
        }
        for cit in &req.citations {
            let trimmed = cit.document_id.trim();
            if !trimmed.is_empty() {
                referenced_docs.insert(trimmed.to_string());
            }
        }
        match &req.command {
            ProposedDomainCommand::ProposeAnnotation { document_id, .. } => {
                let trimmed = document_id.trim();
                if !trimmed.is_empty() {
                    referenced_docs.insert(trimmed.to_string());
                }
            }
            ProposedDomainCommand::ProposeVocabCard { document_id, .. } => {
                if let Some(trimmed) = document_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    referenced_docs.insert(trimmed.to_string());
                }
            }
            ProposedDomainCommand::ProposeKnowledgeEdge { evidence, .. } => {
                for cit in evidence {
                    let trimmed = cit.document_id.trim();
                    if !trimmed.is_empty() {
                        referenced_docs.insert(trimmed.to_string());
                    }
                }
            }
            ProposedDomainCommand::ProposeSynthesisNote { anchors, .. } => {
                for cit in anchors {
                    let trimmed = cit.document_id.trim();
                    if !trimmed.is_empty() {
                        referenced_docs.insert(trimmed.to_string());
                    }
                }
            }
            ProposedDomainCommand::ProposeKnowledgeEntity { .. } => {}
        }

        // Authorize before resolving any document or comparing a target's current version.
        for doc_id in &referenced_docs {
            self.require_body_egress(Some(doc_id), "mcp_submit_proposal")?;
        }
        if referenced_docs.is_empty()
            || matches!(
                req.command,
                ProposedDomainCommand::ProposeKnowledgeEntity { .. }
                    | ProposedDomainCommand::ProposeKnowledgeEdge { .. }
            )
        {
            self.require_body_egress(None, "mcp_submit_proposal")?;
        }

        // A caller can only condition a write on a version already visible to it. Check this
        // before the generic validator probes the projection, including for an absent target.
        if let Some((kind, id, Some(expected_hlc))) = proposed_knowledge_target(&req.command) {
            let graph = self.get_knowledge_graph(None)?;
            let visible_version = match kind {
                AgentProposalKind::Entity => graph
                    .entities
                    .iter()
                    .any(|entity| entity.id == id && entity.updated_hlc == expected_hlc),
                AgentProposalKind::Edge => graph
                    .edges
                    .iter()
                    .any(|edge| edge.id == id && edge.updated_hlc == expected_hlc),
                _ => false,
            };
            if !visible_version {
                return Err(LumiError::new(
                    ErrorCode::Conflict,
                    KNOWLEDGE_TARGET_CONFLICT,
                ));
            }
        }

        let mut anchors_by_doc = BTreeMap::<String, FenceAnchor>::new();
        for doc_id in &referenced_docs {
            let cursor_cap = if primary_doc == Some(doc_id.as_str()) {
                req.max_cursor.as_ref()
            } else {
                None
            };
            let resolved = self
                .view
                .resolve_anchor(doc_id, cursor_cap)
                .map_err(|err| {
                    if is_anchor_sensitive {
                        LumiError::new(ErrorCode::SpoilerFenceViolation, UNIFORM_ANCHOR_ERR)
                    } else {
                        err
                    }
                })?;
            anchors_by_doc.insert(doc_id.clone(), resolved);
        }

        let fingerprint = primary_doc
            .and_then(|d| anchors_by_doc.get(d))
            .or_else(|| anchors_by_doc.values().next())
            .map(|a| a.fingerprint().to_string())
            .unwrap_or_else(|| "mcp:no-document".to_string());

        let validated = validate_and_compile_proposed_command(
            self.view,
            req.proposal_kind,
            &req.command,
            &fingerprint,
            &self.session_tag,
        )
        .map_err(|err| {
            if err.code() == ErrorCode::Conflict {
                LumiError::new(ErrorCode::Conflict, KNOWLEDGE_TARGET_CONFLICT)
            } else {
                err
            }
        })?;

        if req.max_cursor.is_some() {
            self.view.validate_proposed_command_cursor_cap(
                &validated,
                primary_doc,
                req.max_cursor.as_ref(),
            )?;
        }

        verify_anchor_list(self.view, &req.citations, &anchors_by_doc)?;
        match &validated {
            ProposedDomainCommand::ProposeKnowledgeEdge { evidence, .. } => {
                verify_anchor_list(self.view, evidence, &anchors_by_doc)?;
            }
            ProposedDomainCommand::ProposeSynthesisNote { anchors, .. } => {
                verify_anchor_list(self.view, anchors, &anchors_by_doc)?;
            }
            _ => {}
        }

        // Scan title, summary_md, and all string leaves inside the proposed command with ZERO
        // query exemption (`trusted_user_query = None`).
        let mut combined_text = String::new();
        combined_text.push_str(title);
        combined_text.push('\n');
        combined_text.push_str(&req.summary_md);
        let cmd_val = serde_json::to_value(&validated)?;
        collect_json_strings(&cmd_val, &mut combined_text);

        for anchor in anchors_by_doc.values() {
            let guard = self.view.build_output_fence_guard(anchor, None)?;
            if !guard.scan(&combined_text).clean {
                return Err(LumiError::new(
                    ErrorCode::SpoilerFenceViolation,
                    if is_anchor_sensitive {
                        UNIFORM_ANCHOR_ERR
                    } else {
                        "Proposed content was blocked by the spoiler fence"
                    },
                ));
            }
        }

        let scan_scope = if anchors_by_doc.is_empty() {
            ScanScope::Partial
        } else {
            ScanScope::Full
        };
        let payload_json = serde_json::to_string(&validated)?;
        self.check_authorized()?;
        self.view.insert_attributed_agent_proposal(
            req.proposal_kind,
            &payload_json,
            &fingerprint,
            scan_scope,
            AgentProposalState::NeedsConfirmation,
            AgentProposerKind::Mcp,
            &self.session_tag,
        )
    }

    pub async fn get_daily_digest(
        &self,
        generate_if_missing: bool,
        provider_id: Option<String>,
    ) -> LumiResult<Option<DailyDigestRecord>> {
        self.check_authorized()?;
        if generate_if_missing && self.scope == McpAccessScope::ReadFencedOnly {
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "ReadFencedOnly MCP scope cannot generate daily digests",
            ));
        }
        let grant_id = self.require_body_egress(None, "mcp_daily_digest")?;
        let today = Utc::now().date_naive().format("%Y-%m-%d").to_string();

        let record = if let Some(existing) = self.view.get_daily_digest_by_date(&today)? {
            Some(existing)
        } else if !generate_if_missing {
            self.view.list_daily_digests(1)?.into_iter().next()
        } else {
            let pid = self.ensure_provider_allowed(provider_id.as_deref())?;
            let check = || self.check_body_authorized(None, "mcp_daily_digest");
            let req = GenerateDailyDigestRequest {
                digest_date: Some(today),
                force: false,
                provider_id: Some(pid),
            };
            check()?;
            let generated = generate_daily_digest_with_check(
                self.view,
                self.ai,
                self.vault,
                self.caller_allows_private,
                &req,
                Some(&check),
            )
            .await;
            check()?;
            Some(generated?)
        };

        let Some(mut digest) = record else {
            return Ok(None);
        };
        self.revalidate_daily_digest(&mut digest)?;
        self.check_body_authorized(None, "mcp_daily_digest")?;
        self.log_body_egress_ok(
            None,
            &digest.digest_date,
            Some(&grant_id),
            digest.statements.len(),
            "mcp_daily_digest",
            digest.markdown.chars().count(),
        )?;
        Ok(Some(digest))
    }

    fn revalidate_daily_digest(&self, digest: &mut DailyDigestRecord) -> LumiResult<()> {
        let mut vocabulary = self.list_due_vocab(8, None)?;
        let doc_ids: BTreeSet<_> = digest
            .statements
            .iter()
            .flat_map(|stmt| &stmt.anchors)
            .map(|cit| cit.document_id.clone())
            .chain(
                vocabulary
                    .iter()
                    .filter_map(|item| item.document_id.clone()),
            )
            .collect();
        let mut docs = BTreeMap::new();
        for doc_id in doc_ids {
            if let Some(doc) = self.resolve_digest_fence(&doc_id)? {
                docs.insert(doc_id, doc);
            }
        }

        let mut verified_statements = Vec::new();
        'statements: for mut stmt in std::mem::take(&mut digest.statements) {
            if stmt.anchors.is_empty() {
                continue;
            }
            let mut is_book_statement = false;
            for cit in &mut stmt.anchors {
                let Some(DigestDocumentFence {
                    anchor,
                    kind: Some(kind),
                    ..
                }) = docs.get(&cit.document_id)
                else {
                    continue 'statements;
                };
                if cit.revision_id != anchor.revision_id() {
                    continue 'statements;
                }
                let mut probe = vec![CitedStatement {
                    text: String::new(),
                    anchors: vec![cit.clone()],
                    state: CitationState::Unresolvable,
                }];
                self.view.verify_citations(anchor, true, &mut probe)?;
                let Some(verified) = probe
                    .pop()
                    .filter(|stmt| stmt.state == CitationState::Verified)
                    .and_then(|mut stmt| stmt.anchors.pop())
                else {
                    continue 'statements;
                };
                *cit = verified;
                is_book_statement |= *kind == DocumentKind::LibraryItem;
            }
            stmt.state = CitationState::Verified;
            verified_statements.push((stmt, is_book_statement));
        }
        vocabulary.retain(|item| {
            item.document_id
                .as_ref()
                .is_none_or(|id| docs.get(id).is_some_and(|doc| doc.kind.is_some()))
        });

        // Compile guards only for the surviving evidence and a bounded recent book window.
        let mut referenced_docs: BTreeSet<_> = verified_statements
            .iter()
            .flat_map(|(stmt, _)| &stmt.anchors)
            .map(|cit| cit.document_id.clone())
            .chain(
                vocabulary
                    .iter()
                    .filter_map(|item| item.document_id.clone()),
            )
            .collect();
        for doc_id in self
            .view
            .list_active_library_document_ids(MAX_DIGEST_RECENT_LIBRARY_GUARDS)?
        {
            if let Entry::Vacant(entry) = docs.entry(doc_id.clone()) {
                let Some(doc) = self.resolve_digest_fence(&doc_id)? else {
                    continue;
                };
                entry.insert(doc);
            }
            referenced_docs.insert(doc_id);
        }
        let guards = referenced_docs
            .iter()
            .map(|id| {
                let doc = &docs[id];
                self.view
                    .build_egress_output_guard(&doc.anchor, doc.body_allowed)
            })
            .collect::<LumiResult<Vec<_>>>()?;

        let mut stream_statements = Vec::new();
        let mut book_statements = Vec::new();
        let mut stream_docs = BTreeSet::new();
        let mut book_docs = BTreeSet::new();
        for (stmt, is_book_statement) in verified_statements {
            if guards.iter().any(|guard| {
                !guard.scan(&stmt.text).clean
                    || stmt
                        .anchors
                        .iter()
                        .any(|cit| !guard.scan(&cit.quote_prefix).clean)
            }) {
                continue;
            }
            for cit in &stmt.anchors {
                let target = if docs[&cit.document_id].kind == Some(DocumentKind::LibraryItem) {
                    &mut book_docs
                } else {
                    &mut stream_docs
                };
                target.insert(cit.document_id.clone());
            }
            if is_book_statement {
                book_statements.push(stmt);
            } else {
                stream_statements.push(stmt);
            }
        }
        vocabulary.retain(|item| guards.iter().all(|guard| guard.scan(&item.word).clean));

        let date = NaiveDate::parse_from_str(&digest.digest_date, "%Y-%m-%d").map_err(|_| {
            LumiError::new(
                ErrorCode::StorageError,
                "Stored daily digest date is invalid",
            )
        })?;
        digest.title = format!("Daily Digest — {date}");
        let markdown = render_digest_markdown(
            &digest.title,
            &stream_statements,
            &book_statements,
            &vocabulary,
        );
        if guards.iter().any(|guard| !guard.scan(&markdown).clean) {
            return Err(LumiError::new(
                ErrorCode::SpoilerFenceViolation,
                "Daily digest was blocked by the spoiler fence",
            ));
        }
        digest.markdown = markdown;
        digest.statements = stream_statements;
        digest.statements.extend(book_statements);
        digest.unread_stream_count = stream_docs.len();
        digest.fenced_book_count = book_docs.len();
        digest.due_vocab_count = vocabulary.len();
        Ok(())
    }

    fn resolve_digest_fence(&self, doc_id: &str) -> LumiResult<Option<DigestDocumentFence>> {
        let body_allowed = self
            .view
            .check_egress_allowed(MCP_EGRESS_PROVIDER_ID, Some(doc_id), true)?
            .is_some();
        let Some(anchor) = self.view.resolve_existing_anchor(doc_id)? else {
            return Ok(None);
        };
        let kind = if body_allowed && anchor.is_enabled() {
            self.view.document_kind(doc_id)?
        } else {
            None
        };
        Ok(Some(DigestDocumentFence {
            anchor,
            body_allowed,
            kind,
        }))
    }

    pub fn list_due_vocab(
        &self,
        limit: usize,
        filter_document_id: Option<&str>,
    ) -> LumiResult<Vec<FencedVocabItem>> {
        self.check_authorized()?;
        let bounded_limit = limit.min(MAX_MCP_VOCAB_LIMIT);
        if bounded_limit == 0 {
            return Ok(Vec::new());
        }
        let clean_filter = filter_document_id.map(str::trim).filter(|s| !s.is_empty());

        let grant_id = if let Some(doc_id) = clean_filter {
            Some(self.require_body_egress(Some(doc_id), "mcp_due_vocab")?)
        } else {
            match self.view.check_mcp_egress_allowed(None, true) {
                Ok(gid) => Some(gid),
                Err(_)
                    if self
                        .view
                        .has_any_active_egress_grant(MCP_EGRESS_PROVIDER_ID)? =>
                {
                    None
                }
                Err(err) => {
                    self.log_egress_denied(None, "mcp_due_vocab")?;
                    return Err(err);
                }
            }
        };

        let candidates = self.view.fenced_due_vocab(Some(now_ms()), 500)?;
        let mut items = Vec::with_capacity(bounded_limit.min(candidates.len()));
        for item in candidates {
            if let Some(fid) = clean_filter {
                if item.document_id.as_deref() != Some(fid) {
                    continue;
                }
            }
            let permitted = match item.document_id.as_deref() {
                Some(did) => self
                    .view
                    .check_egress_allowed(MCP_EGRESS_PROVIDER_ID, Some(did), true)?
                    .is_some(),
                None => grant_id.is_some(),
            };
            if permitted {
                items.push(item);
                if items.len() >= bounded_limit {
                    break;
                }
            }
        }

        let response_chars: usize = items
            .iter()
            .map(|i| {
                i.word.chars().count()
                    + i.definition.chars().count()
                    + i.usage_excerpt.chars().count()
            })
            .sum();
        self.log_body_egress_ok(
            clean_filter,
            "mcp_due_vocab",
            grant_id.as_deref(),
            items.len(),
            "mcp_due_vocab",
            response_chars,
        )?;
        Ok(items)
    }

    fn ensure_provider_allowed(&self, requested_provider_id: Option<&str>) -> LumiResult<String> {
        let pid = requested_provider_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(LOCAL_AI_PROVIDER_ID);
        if self.scope == McpAccessScope::ReadFencedOnly {
            let provider = self
                .view
                .get_ai_provider(self.vault, pid)?
                .ok_or_else(|| LumiError::new(ErrorCode::NotFound, "AI provider not found"))?;
            if provider.kind != AiProviderKind::LocalDeterministic {
                return Err(LumiError::new(
                    ErrorCode::Forbidden,
                    "ReadFencedOnly MCP scope strictly requires a local_deterministic AI provider",
                ));
            }
        }
        Ok(pid.to_string())
    }

    fn check_body_authorized(&self, document_id: Option<&str>, op_label: &str) -> LumiResult<()> {
        self.check_authorized()?;
        self.require_body_egress(document_id, op_label)?;
        Ok(())
    }

    fn require_body_egress(&self, document_id: Option<&str>, op_label: &str) -> LumiResult<String> {
        if let Some(grant) =
            self.view
                .check_egress_allowed(MCP_EGRESS_PROVIDER_ID, document_id, true)?
        {
            return Ok(grant);
        }
        self.log_egress_denied(document_id, op_label)?;
        Err(LumiError::new(
            ErrorCode::Forbidden,
            "External MCP egress denied: grant explicit 'mcp_external' body permission for this scope first",
        ))
    }

    fn log_egress_denied(&self, document_id: Option<&str>, prompt_tag: &str) -> LumiResult<()> {
        let digest = hex::encode(Sha256::digest(prompt_tag.as_bytes()));
        self.check_authorized()?;
        let _ = self.view.record_ai_egress_log(
            MCP_EGRESS_PROVIDER_ID,
            document_id,
            Some(&self.session_tag),
            "mcp:denied",
            None,
            0,
            prompt_tag.chars().count(),
            &digest,
            0,
            "skipped",
            "egress_denied",
        );
        Ok(())
    }

    fn log_body_egress_ok(
        &self,
        document_id: Option<&str>,
        fingerprint: &str,
        grant_id: Option<&str>,
        span_count: usize,
        prompt_text: &str,
        response_chars: usize,
    ) -> LumiResult<()> {
        let digest = hex::encode(Sha256::digest(prompt_text.as_bytes()));
        self.check_authorized()?;
        let _ = self.view.record_ai_egress_log(
            MCP_EGRESS_PROVIDER_ID,
            document_id,
            Some(&self.session_tag),
            fingerprint,
            grant_id,
            span_count,
            prompt_text.chars().count(),
            &digest,
            response_chars,
            "clean",
            "ok",
        );
        Ok(())
    }
}

struct DigestDocumentFence {
    anchor: FenceAnchor,
    body_allowed: bool,
    // Only populated for currently enabled, body-authorized documents.
    kind: Option<DocumentKind>,
}

fn render_digest_markdown(
    title: &str,
    stream: &[CitedStatement],
    books: &[CitedStatement],
    vocabulary: &[FencedVocabItem],
) -> String {
    let mut markdown = format!("# {title}\n");
    for (heading, statements) in [("Unread stream", stream), ("Reading in progress", books)] {
        let _ = writeln!(markdown, "\n## {heading}\n");
        if statements.is_empty() {
            markdown.push_str("No in-fence evidence.\n");
        }
        for stmt in statements {
            write_fenced_markdown_bullet(&mut markdown, &stmt.text, &stmt.anchors);
        }
    }
    markdown.push_str("\n## Vocabulary review\n\n");
    if vocabulary.is_empty() {
        markdown.push_str("No items due.\n");
    }
    for item in vocabulary {
        write_fenced_markdown_bullet(&mut markdown, &item.word, &[]);
    }
    markdown
}

fn verify_anchor_list(
    view: &FencedStoreView<'_>,
    citations: &[CitationAnchor],
    anchors_by_doc: &BTreeMap<String, FenceAnchor>,
) -> LumiResult<()> {
    for cit in citations {
        let Some(fence) = anchors_by_doc.get(cit.document_id.trim()) else {
            return Err(LumiError::new(
                ErrorCode::SpoilerFenceViolation,
                "Citation references an unresolved or out-of-fence document",
            ));
        };
        let mut stmts = vec![CitedStatement {
            text: cit.quote_prefix.clone(),
            anchors: vec![cit.clone()],
            state: CitationState::Unresolvable,
        }];
        view.verify_citations(fence, true, &mut stmts)?;
        if stmts
            .first()
            .is_none_or(|s| s.state != CitationState::Verified)
        {
            return Err(LumiError::new(
                ErrorCode::SpoilerFenceViolation,
                "Citation anchor is outside the current spoiler fence or failed verification",
            ));
        }
    }
    Ok(())
}

fn collect_json_strings(value: &Value, out: &mut String) {
    match value {
        Value::String(s) => {
            if !s.is_empty() {
                out.push('\n');
                out.push_str(s);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_json_strings(item, out);
            }
        }
        Value::Object(map) => {
            for val in map.values() {
                collect_json_strings(val, out);
            }
        }
        _ => {}
    }
}
