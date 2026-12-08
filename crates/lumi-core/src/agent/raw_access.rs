//! Sole allowlisted SQLite gatekeeper (`FencedStoreView<'a>`) for `agent`, `synthesis`, and
//! `plugin` modules (enforced by `scripts/check_agent_fence.mjs`).
//!
//! No module under `crates/lumi-core/src/{agent,synthesis,plugin}` outside this file may import
//! `UserStore`, `rusqlite`, or query raw document/chapter/annotation/vocab tables directly.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::IpAddr;

use rusqlite::{params, Connection, OptionalExtension, Row};
use scraper::{ElementRef, Html, Node, Selector};
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;

use crate::agent::citation::{
    escape_untrusted_xml_attr, escape_untrusted_xml_text, quote_sha256_and_prefix,
};
use crate::agent::fence::{chapter_visible_prefix, FenceAnchor};
use crate::agent::guard::{is_cjk_char, OutputFenceGuard};
use crate::agent::provider::{
    ai_provider_origin_key, default_ai_endpoint, is_metadata_ip, local_deterministic_provider,
    LOCAL_AI_PROVIDER_ID,
};
use crate::agent::{
    FencedContextBundle, FencedHighlightItem, FencedStreamCandidate, FencedVocabItem,
};
use crate::coordinates::{
    build_coordinates, chapter_content_sha256, normalize_plain_text, reanchor_quote_exclusive,
};
use crate::db::now_ms;
use crate::db::user::{
    read_knowledge_edges_on_conn, read_knowledge_entities_on_conn, read_synthesis_notes_on_conn,
};
use crate::error::{ErrorCode, LumiError, LumiResult, PUBLIC_SSRF_BLOCKED_MESSAGE};
use crate::models::{
    AgentMessageRole, AgentMessageView, AgentProposal, AgentProposalKind, AgentProposalState,
    AgentThreadDetail, AgentThreadSummary, AiEgressGrant, AiProviderConfig, AiProviderKind,
    AnchorState, Capability, CitationAnchor, CitationState, CitedStatement, CommitBatchResponse,
    ContextPurpose, DailyDigestRecord, DocumentChapterSummary, DocumentCoordinates, DocumentKind,
    DomainCommand, EgressScopeKind, EventActor, FenceAnchorPolicy, FenceManifest, FenceSettings,
    FenceStrictness, FencedSpan, KnowledgeEdge, KnowledgeEntity, PluginAuditDecision,
    PluginCapabilityAuditEntry, PluginManifestV1, PluginRecord, ReadingContextRequest,
    ReadingCursor, ScanScope, SynthesisNote, TocEntry, TopicClusterView,
    UpdateFenceSettingsRequest, UpsertAiEgressGrantRequest, UpsertAiProviderRequest,
};
use crate::net::normalize_host_str;
use crate::secrets::SecretVault;
use crate::UserStore;

const INDEX_ALGO_VERSION: u32 = 1;
const MAX_DOM_NODES: usize = 50_000;
const MAX_ANCHOR_ID_LEN: usize = 128;
const MAX_PLUGIN_AUDIT_PER_PLUGIN: i64 = 5_000;
const DEFAULT_MAX_CONTEXT_CHARS: u32 = 24_000;

const FORBIDDEN_HTML_TAGS: &[&str] = &[
    "script", "style", "noscript", "svg", "iframe", "object", "embed", "applet", "form", "input",
    "button", "select", "textarea", "canvas", "base", "link", "meta", "template", "head", "title",
    "source", "track", "audio", "video", "frame", "frameset", "param", "portal",
];

/// Exact 3-branch fenced FTS5 trigram search SQL (`?6 = anchor_enabled = 1`).
const FENCED_SEARCH_SQL: &str = "\
SELECT s.span_id, s.document_id, s.revision_id, s.chapter_index, s.is_nonlinear,
       s.block_index, s.sentence_index, s.char_start, s.char_end, s.chapter_title, s.text,
       bm25(spans_fts) AS fts_rank
FROM spans_fts
JOIN retrieval_spans s ON s.span_id = spans_fts.span_id
WHERE ?6 = 1
  AND spans_fts MATCH ?7
  AND s.document_id = ?1
  AND s.revision_id = ?2
  AND s.granularity = 'sentence'
  AND (
    (s.is_nonlinear = 0 AND s.chapter_index < ?3)
    OR (s.is_nonlinear = 0 AND s.chapter_index = ?3 AND s.char_end <= ?4)
    OR (
      ?5 = 1
      AND s.is_nonlinear = 1
      AND EXISTS (
        SELECT 1 FROM chapter_anchor_refs r
        WHERE r.document_id = ?1
          AND r.revision_id = ?2
          AND r.footnote_chapter_index = s.chapter_index
          AND (
            r.anchor_chapter_index < ?3
            OR (r.anchor_chapter_index = ?3 AND ?4 > 0 AND r.anchor_char_offset < ?4)
          )
      )
    )
  )
ORDER BY fts_rank ASC, s.is_nonlinear ASC, s.chapter_index ASC, s.block_index ASC, s.sentence_index ASC
LIMIT ?8";

/// Exact 3-branch fenced `LIKE ... ESCAPE '\'` fallback for 1–2 character queries (`?6 = 1`).
const FENCED_SEARCH_LIKE_SQL: &str = "\
SELECT s.span_id, s.document_id, s.revision_id, s.chapter_index, s.is_nonlinear,
       s.block_index, s.sentence_index, s.char_start, s.char_end, s.chapter_title, s.text
FROM retrieval_spans s
WHERE ?6 = 1
  AND s.document_id = ?1
  AND s.revision_id = ?2
  AND s.granularity = 'sentence'
  AND s.text LIKE ?7 ESCAPE '\\'
  AND (
    (s.is_nonlinear = 0 AND s.chapter_index < ?3)
    OR (s.is_nonlinear = 0 AND s.chapter_index = ?3 AND s.char_end <= ?4)
    OR (
      ?5 = 1
      AND s.is_nonlinear = 1
      AND EXISTS (
        SELECT 1 FROM chapter_anchor_refs r
        WHERE r.document_id = ?1
          AND r.revision_id = ?2
          AND r.footnote_chapter_index = s.chapter_index
          AND (
            r.anchor_chapter_index < ?3
            OR (r.anchor_chapter_index = ?3 AND ?4 > 0 AND r.anchor_char_offset < ?4)
          )
      )
    )
  )
ORDER BY s.is_nonlinear ASC, s.chapter_index ASC, s.block_index ASC, s.sentence_index ASC
LIMIT ?8";

/// Exact 3-branch fenced sequential scan for non-query context assembly (`?6 = 1`).
const FENCED_SCAN_SQL: &str = "\
SELECT s.span_id, s.document_id, s.revision_id, s.chapter_index, s.is_nonlinear,
       s.block_index, s.sentence_index, s.char_start, s.char_end, s.chapter_title, s.text
FROM retrieval_spans s
WHERE ?6 = 1
  AND s.document_id = ?1
  AND s.revision_id = ?2
  AND s.granularity = 'sentence'
  AND (
    (s.is_nonlinear = 0 AND s.chapter_index < ?3)
    OR (s.is_nonlinear = 0 AND s.chapter_index = ?3 AND s.char_end <= ?4)
    OR (
      ?5 = 1
      AND s.is_nonlinear = 1
      AND EXISTS (
        SELECT 1 FROM chapter_anchor_refs r
        WHERE r.document_id = ?1
          AND r.revision_id = ?2
          AND r.footnote_chapter_index = s.chapter_index
          AND (
            r.anchor_chapter_index < ?3
            OR (r.anchor_chapter_index = ?3 AND ?4 > 0 AND r.anchor_char_offset < ?4)
          )
      )
    )
  )
ORDER BY s.is_nonlinear ASC, s.chapter_index ASC, s.block_index ASC, s.sentence_index ASC
LIMIT ?7";

const AI_PROVIDER_SELECT: &str = "\
SELECT p.id, p.name, p.kind, p.endpoint_url, p.model, p.allow_private_endpoint,
       p.enabled, p.max_context_chars, COALESCE(r.consecutive_failures, 0),
       r.backoff_until, r.last_error, p.updated_at
FROM ai_providers p
LEFT JOIN ai_provider_runtime r ON r.provider_id = p.id";

type WatermarkUpdate = (String, String, u32, u32, u32, u32);
type RawPluginRow = (
    String,
    String,
    String,
    i64,
    String,
    i64,
    Option<i64>,
    i64,
    i64,
);

/// Spoiler-fenced view wrapping `&'a UserStore`. The inner reference is strictly private.
pub struct FencedStoreView<'a> {
    store: &'a UserStore,
}

impl<'a> FencedStoreView<'a> {
    pub fn new(store: &'a crate::UserStore) -> Self {
        Self { store }
    }

    pub fn head_seq(&self) -> LumiResult<i64> {
        self.store.head_seq()
    }

    // ==================== Fence settings & context ====================

    pub fn get_fence_settings(&self) -> LumiResult<FenceSettings> {
        self.store.with_connection(read_fence_settings_on_conn)
    }

    pub fn update_fence_settings(
        &self,
        req: &UpdateFenceSettingsRequest,
    ) -> LumiResult<FenceSettings> {
        if req.pinned_chapter.is_some_and(|c| c >= 10_000) {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "pinned_chapter exceeds maximum chapter bound",
            ));
        }
        let now = now_ms();
        self.store.with_immediate_tx(|tx| {
            tx.execute(
                "INSERT INTO fence_settings
                    (singleton_id, strictness, anchor_policy, pinned_chapter, pinned_block,
                     pinned_sentence, updated_at)
                 VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(singleton_id) DO UPDATE SET
                    strictness = excluded.strictness,
                    anchor_policy = excluded.anchor_policy,
                    pinned_chapter = excluded.pinned_chapter,
                    pinned_block = excluded.pinned_block,
                    pinned_sentence = excluded.pinned_sentence,
                    updated_at = excluded.updated_at",
                params![
                    req.strictness.as_str(),
                    req.anchor_policy.as_str(),
                    req.pinned_chapter,
                    req.pinned_block,
                    req.pinned_sentence,
                    now,
                ],
            )?;
            Ok(FenceSettings {
                strictness: req.strictness,
                anchor_policy: req.anchor_policy,
                pinned_chapter: req.pinned_chapter,
                pinned_block: req.pinned_block,
                pinned_sentence: req.pinned_sentence,
                updated_at: now,
            })
        })
    }

    pub fn resolve_anchor(
        &self,
        document_id: &str,
        max_cursor: Option<&ReadingCursor>,
    ) -> LumiResult<FenceAnchor> {
        let doc_id = document_id.trim();
        if doc_id.is_empty() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "document_id is required",
            ));
        }
        self.ensure_document_index_fresh(doc_id)?;

        let settings = self.store.with_connection(read_fence_settings_on_conn)?;
        let strictness = settings.strictness;

        let (resolved, watermark_to_save) = self.store.with_connection(|conn| {
            let doc_row: Option<(String, String)> = conn
                .query_row(
                    "SELECT kind, plain_text FROM documents WHERE id = ?1",
                    [doc_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((kind_str, doc_plain)) = doc_row else {
                return Err(LumiError::new(ErrorCode::NotFound, "Document not found"));
            };
            let kind = DocumentKind::parse(&kind_str);

            let meta_row: Option<(String, u32, i64, String)> = conn
                .query_row(
                    "SELECT revision_id, linear_chapters, updated_hlc, COALESCE(updated_event_id, '')
                     FROM library_document_meta
                     WHERE document_id = ?1",
                    [doc_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;

            let state_row: Option<(Option<String>, i64, String)> = conn
                .query_row(
                    "SELECT cursor_json, COALESCE(cursor_hlc, 0), COALESCE(cursor_event_id, '')
                     FROM document_states
                     WHERE document_id = ?1",
                    [doc_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;

            let (cursor_json_opt, cursor_hlc, cursor_event_id) =
                state_row.unwrap_or((None, 0, String::new()));

            // Case 1: Imported multi-chapter LibraryItem (`library_document_meta` exists).
            if kind == DocumentKind::LibraryItem {
                if let Some((meta_rev, linear_chapters, meta_hlc, meta_eid)) = meta_row {
                    let Some(raw_cursor) = cursor_json_opt else {
                        return Ok((
                            FenceAnchor::zero_visible(
                                doc_id.to_string(),
                                meta_rev,
                                AnchorState::NoCursor,
                                strictness,
                            ),
                            None,
                        ));
                    };
                    let Ok(stored) = serde_json::from_str::<ReadingCursor>(&raw_cursor) else {
                        return Ok((
                            FenceAnchor::zero_visible(
                                doc_id.to_string(),
                                meta_rev,
                                AnchorState::InvalidCursor,
                                strictness,
                            ),
                            None,
                        ));
                    };

                    // Revision binding check (§2.1.1 Blocker A)
                    let rev_ok = match stored.revision_id.as_deref() {
                        Some(crev) => crev == meta_rev.as_str(),
                        None => {
                            (cursor_hlc, cursor_event_id.as_str())
                                >= (meta_hlc, meta_eid.as_str())
                        }
                    };
                    if !rev_ok {
                        return Ok((
                            FenceAnchor::zero_visible(
                                doc_id.to_string(),
                                meta_rev,
                                AnchorState::InvalidCursor,
                                strictness,
                            ),
                            None,
                        ));
                    }

                    // Validate stored cursor chapter + coordinates (fail-closed across whole doc!)
                    let Ok(stored_phi) = validate_multichapter_cursor_on_conn(
                        conn,
                        doc_id,
                        &meta_rev,
                        linear_chapters,
                        &stored,
                        strictness,
                    ) else {
                        return Ok((
                            FenceAnchor::zero_visible(
                                doc_id.to_string(),
                                meta_rev,
                                AnchorState::InvalidCursor,
                                strictness,
                            ),
                            None,
                        ));
                    };

                    let mut watermark_update: Option<WatermarkUpdate> = None;
                    let policy_cursor = match settings.anchor_policy {
                        FenceAnchorPolicy::FollowCursor => stored.clone(),
                        FenceAnchorPolicy::SessionHighWaterMark => {
                            let existing_wm = load_watermark_on_conn(conn, doc_id, &meta_rev)?;
                            match existing_wm {
                                Some(wm)
                                    if cursor_tuple(&wm) > cursor_tuple(&stored)
                                        && validate_multichapter_cursor_on_conn(
                                            conn,
                                            doc_id,
                                            &meta_rev,
                                            linear_chapters,
                                            &wm,
                                            strictness,
                                        )
                                        .is_ok() =>
                                {
                                    wm
                                }
                                _ => {
                                    watermark_update = Some((
                                        doc_id.to_string(),
                                        meta_rev.clone(),
                                        stored.chapter_index,
                                        stored.block_index,
                                        stored.sentence_index,
                                        stored_phi,
                                    ));
                                    stored.clone()
                                }
                            }
                        }
                        FenceAnchorPolicy::PinnedCursor => {
                            if let Some(pc) = settings.pinned_chapter {
                                let pinned = ReadingCursor {
                                    chapter_index: pc,
                                    block_index: settings.pinned_block.unwrap_or(0),
                                    sentence_index: settings.pinned_sentence.unwrap_or(0),
                                    scroll_ratio: 0.0,
                                    media_position_ms: None,
                                    revision_id: Some(meta_rev.clone()),
                                };
                                if validate_multichapter_cursor_on_conn(
                                    conn,
                                    doc_id,
                                    &meta_rev,
                                    linear_chapters,
                                    &pinned,
                                    strictness,
                                )
                                .is_err()
                                {
                                    return Ok((
                                        FenceAnchor::zero_visible(
                                            doc_id.to_string(),
                                            meta_rev,
                                            AnchorState::InvalidCursor,
                                            strictness,
                                        ),
                                        None,
                                    ));
                                }
                                min_cursor(&stored, &pinned)
                            } else {
                                stored.clone()
                            }
                        }
                    };

                    let effective = if let Some(mc) = max_cursor {
                        if mc
                            .revision_id
                            .as_deref()
                            .is_some_and(|r| r != meta_rev.as_str())
                        {
                            return Ok((
                                FenceAnchor::zero_visible(
                                    doc_id.to_string(),
                                    meta_rev,
                                    AnchorState::InvalidCursor,
                                    strictness,
                                ),
                                None,
                            ));
                        }
                        if validate_multichapter_cursor_on_conn(
                            conn,
                            doc_id,
                            &meta_rev,
                            linear_chapters,
                            mc,
                            strictness,
                        )
                        .is_err()
                        {
                            return Ok((
                                FenceAnchor::zero_visible(
                                    doc_id.to_string(),
                                    meta_rev,
                                    AnchorState::InvalidCursor,
                                    strictness,
                                ),
                                None,
                            ));
                        }
                        min_cursor(&policy_cursor, mc)
                    } else {
                        policy_cursor
                    };

                    let phi = match validate_multichapter_cursor_on_conn(
                        conn,
                        doc_id,
                        &meta_rev,
                        linear_chapters,
                        &effective,
                        strictness,
                    ) {
                        Ok(limit) => limit,
                        Err(state) => {
                            return Ok((
                                FenceAnchor::zero_visible(
                                    doc_id.to_string(),
                                    meta_rev,
                                    state,
                                    strictness,
                                ),
                                None,
                            ));
                        }
                    };

                    let ref_footnotes = load_ref_footnote_chapters_on_conn(
                        conn,
                        doc_id,
                        &meta_rev,
                        effective.chapter_index,
                        phi,
                    )?;

                    return Ok((
                        FenceAnchor::ready(
                            doc_id.to_string(),
                            meta_rev,
                            strictness,
                            effective.chapter_index,
                            effective.block_index,
                            effective.sentence_index,
                            phi,
                            ref_footnotes,
                        ),
                        watermark_update,
                    ));
                }

                // Case 2: Promoted single-chapter LibraryItem (no `library_document_meta`).
                let rev = format!("promoted:{}", chapter_content_sha256(&doc_plain));
                let char_count = doc_plain.chars().count() as u32;
                let coords = read_chapter_coords_on_conn(conn, doc_id, 0)?
                    .unwrap_or_else(|| build_coordinates(0, &doc_plain));

                let Some(raw_cursor) = cursor_json_opt else {
                    return Ok((
                        FenceAnchor::zero_visible(
                            doc_id.to_string(),
                            rev,
                            AnchorState::NoCursor,
                            strictness,
                        ),
                        None,
                    ));
                };
                let Ok(stored) = serde_json::from_str::<ReadingCursor>(&raw_cursor) else {
                    return Ok((
                        FenceAnchor::zero_visible(
                            doc_id.to_string(),
                            rev,
                            AnchorState::InvalidCursor,
                            strictness,
                        ),
                        None,
                    ));
                };
                if stored.chapter_index != 0
                    || stored
                        .revision_id
                        .as_deref()
                        .is_some_and(|r| r != rev.as_str())
                {
                    return Ok((
                        FenceAnchor::zero_visible(
                            doc_id.to_string(),
                            rev,
                            AnchorState::InvalidCursor,
                            strictness,
                        ),
                        None,
                    ));
                }
                let Ok(stored_phi) =
                    chapter_visible_prefix(&coords, char_count, &stored, strictness)
                else {
                    return Ok((
                        FenceAnchor::zero_visible(
                            doc_id.to_string(),
                            rev,
                            AnchorState::InvalidCursor,
                            strictness,
                        ),
                        None,
                    ));
                };

                let mut watermark_update = None;
                let policy_cursor = apply_single_chapter_policy(
                    conn,
                    doc_id,
                    &rev,
                    &coords,
                    char_count,
                    &stored,
                    stored_phi,
                    &settings,
                    &mut watermark_update,
                )?;
                let Some(policy_cursor) = policy_cursor else {
                    return Ok((
                        FenceAnchor::zero_visible(
                            doc_id.to_string(),
                            rev,
                            AnchorState::InvalidCursor,
                            strictness,
                        ),
                        None,
                    ));
                };

                let effective = if let Some(mc) = max_cursor {
                    if mc.chapter_index != 0
                        || mc.revision_id.as_deref().is_some_and(|r| r != rev.as_str())
                        || chapter_visible_prefix(&coords, char_count, mc, strictness).is_err()
                    {
                        return Ok((
                            FenceAnchor::zero_visible(
                                doc_id.to_string(),
                                rev,
                                AnchorState::InvalidCursor,
                                strictness,
                            ),
                            None,
                        ));
                    }
                    min_cursor(&policy_cursor, mc)
                } else {
                    policy_cursor
                };

                let phi = match chapter_visible_prefix(&coords, char_count, &effective, strictness)
                {
                    Ok(lim) => lim,
                    Err(st) => {
                        return Ok((
                            FenceAnchor::zero_visible(doc_id.to_string(), rev, st, strictness),
                            None,
                        ));
                    }
                };
                return Ok((
                    FenceAnchor::ready(
                        doc_id.to_string(),
                        rev,
                        strictness,
                        0,
                        effective.block_index,
                        effective.sentence_index,
                        phi,
                        Vec::new(),
                    ),
                    watermark_update,
                ));
            }

            // Case 3: Un-promoted StreamItem.
            let rev = format!("stream:{}", chapter_content_sha256(&doc_plain));
            let char_count = doc_plain.chars().count() as u32;
            let coords = read_chapter_coords_on_conn(conn, doc_id, 0)?
                .unwrap_or_else(|| build_coordinates(0, &doc_plain));

            if cursor_json_opt.is_none() && max_cursor.is_none() {
                let last_block = coords.block_offsets.len().saturating_sub(1) as u32;
                let last_sent = coords.sentence_offsets.len().saturating_sub(1) as u32;
                return Ok((
                    FenceAnchor::ready(
                        doc_id.to_string(),
                        rev,
                        strictness,
                        0,
                        last_block,
                        last_sent,
                        char_count,
                        Vec::new(),
                    ),
                    None,
                ));
            }

            let mut watermark_update = None;
            let base_cursor = if let Some(raw_cursor) = cursor_json_opt {
                let Ok(stored) = serde_json::from_str::<ReadingCursor>(&raw_cursor) else {
                    return Ok((
                        FenceAnchor::zero_visible(
                            doc_id.to_string(),
                            rev,
                            AnchorState::InvalidCursor,
                            strictness,
                        ),
                        None,
                    ));
                };
                if stored.chapter_index != 0
                    || stored
                        .revision_id
                        .as_deref()
                        .is_some_and(|r| r != rev.as_str())
                {
                    return Ok((
                        FenceAnchor::zero_visible(
                            doc_id.to_string(),
                            rev,
                            AnchorState::InvalidCursor,
                            strictness,
                        ),
                        None,
                    ));
                }
                let Ok(stored_phi) =
                    chapter_visible_prefix(&coords, char_count, &stored, strictness)
                else {
                    return Ok((
                        FenceAnchor::zero_visible(
                            doc_id.to_string(),
                            rev,
                            AnchorState::InvalidCursor,
                            strictness,
                        ),
                        None,
                    ));
                };
                let Some(pol) = apply_single_chapter_policy(
                    conn,
                    doc_id,
                    &rev,
                    &coords,
                    char_count,
                    &stored,
                    stored_phi,
                    &settings,
                    &mut watermark_update,
                )?
                else {
                    return Ok((
                        FenceAnchor::zero_visible(
                            doc_id.to_string(),
                            rev,
                            AnchorState::InvalidCursor,
                            strictness,
                        ),
                        None,
                    ));
                };
                Some(pol)
            } else {
                None
            };

            let effective = match (base_cursor, max_cursor) {
                (Some(bc), Some(mc)) => {
                    if mc.chapter_index != 0
                        || mc.revision_id.as_deref().is_some_and(|r| r != rev.as_str())
                        || chapter_visible_prefix(&coords, char_count, mc, strictness).is_err()
                    {
                        return Ok((
                            FenceAnchor::zero_visible(
                                doc_id.to_string(),
                                rev,
                                AnchorState::InvalidCursor,
                                strictness,
                            ),
                            None,
                        ));
                    }
                    min_cursor(&bc, mc)
                }
                (Some(bc), None) => bc,
                (None, Some(mc)) => {
                    if mc.chapter_index != 0
                        || mc.revision_id.as_deref().is_some_and(|r| r != rev.as_str())
                        || chapter_visible_prefix(&coords, char_count, mc, strictness).is_err()
                    {
                        return Ok((
                            FenceAnchor::zero_visible(
                                doc_id.to_string(),
                                rev,
                                AnchorState::InvalidCursor,
                                strictness,
                            ),
                            None,
                        ));
                    }
                    mc.clone()
                }
                (None, None) => unreachable!("handled above"),
            };

            let phi = match chapter_visible_prefix(&coords, char_count, &effective, strictness) {
                Ok(lim) => lim,
                Err(st) => {
                    return Ok((
                        FenceAnchor::zero_visible(doc_id.to_string(), rev, st, strictness),
                        None,
                    ));
                }
            };

            Ok((
                FenceAnchor::ready(
                    doc_id.to_string(),
                    rev,
                    strictness,
                    0,
                    effective.block_index,
                    effective.sentence_index,
                    phi,
                    Vec::new(),
                ),
                watermark_update,
            ))
        })?;

        if let Some((did, rid, c, b, s, lim)) = watermark_to_save {
            let now = now_ms();
            let _ = self.store.with_immediate_tx(|tx| {
                tx.execute(
                    "INSERT INTO fence_watermarks
                        (document_id, revision_id, chapter_index, block_index, sentence_index,
                         char_limit, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(document_id, revision_id) DO UPDATE SET
                        chapter_index = excluded.chapter_index,
                        block_index = excluded.block_index,
                        sentence_index = excluded.sentence_index,
                        char_limit = excluded.char_limit,
                        updated_at = excluded.updated_at
                     WHERE (excluded.chapter_index, excluded.block_index, excluded.sentence_index)
                         > (fence_watermarks.chapter_index, fence_watermarks.block_index, fence_watermarks.sentence_index)",
                    params![did, rid, c, b, s, lim, now],
                )?;
                Ok(())
            });
        }

        Ok(resolved)
    }

    pub fn assemble_reading_context(
        &self,
        req: &ReadingContextRequest,
    ) -> LumiResult<FencedContextBundle> {
        let anchor = self.resolve_anchor(&req.document_id, req.max_cursor.as_ref())?;
        let max_spans = (req.max_spans as usize).min(1_000);
        let max_chars = (req.max_chars as usize).min(256 * 1024);
        let include_fn_flag = i64::from(req.include_footnotes);
        let enabled_flag = i64::from(anchor.is_enabled());

        let (doc_title, raw_candidates, manifest) = self.store.with_connection(|conn| {
            let doc_title: String = conn
                .query_row(
                    "SELECT title FROM documents WHERE id = ?1",
                    [anchor.document_id()],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| LumiError::new(ErrorCode::NotFound, "Document not found"))?;

            let manifest = compute_fence_manifest_on_conn(conn, &anchor, req.include_footnotes)?;

            if !anchor.is_enabled() || max_spans == 0 || max_chars == 0 {
                return Ok((doc_title, Vec::new(), manifest));
            }

            let fetch_cap = (max_spans.saturating_mul(4)).clamp(16, 1_500) as i64;
            let trimmed_q = req
                .query
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let rows: Vec<(FencedSpan, bool)> = if let Some(q) = trimmed_q {
                run_fenced_query_on_conn(
                    conn,
                    &anchor,
                    include_fn_flag,
                    enabled_flag,
                    q,
                    fetch_cap,
                )?
            } else {
                let mut stmt = conn.prepare(FENCED_SCAN_SQL)?;
                let mapped = stmt.query_map(
                    params![
                        anchor.document_id(),
                        anchor.revision_id(),
                        anchor.cursor_chapter(),
                        anchor.cursor_char_limit(),
                        include_fn_flag,
                        enabled_flag,
                        fetch_cap,
                    ],
                    |r| {
                        let is_nl = r.get::<_, i64>(4)? != 0;
                        Ok((
                            FencedSpan {
                                span_id: r.get(0)?,
                                document_id: r.get(1)?,
                                revision_id: r.get(2)?,
                                chapter_index: r.get(3)?,
                                block_index: r.get(5)?,
                                sentence_index: r.get(6)?,
                                char_start: r.get(7)?,
                                char_end: r.get(8)?,
                                chapter_title: r.get(9)?,
                                text: r.get(10)?,
                                injection_flagged: false,
                                score: 1.0,
                            },
                            is_nl,
                        ))
                    },
                )?;
                mapped.collect::<Result<Vec<_>, _>>()?
            };

            Ok((doc_title, rows, manifest))
        })?;

        // Enforce post-query defense-in-depth invariant & budgets, escaping untrusted XML.
        let mut selected: Vec<FencedSpan> = Vec::new();
        let mut used_chars = 0usize;

        let state_str = match anchor.state() {
            AnchorState::Ready => "ready",
            AnchorState::NoCursor => "no_cursor",
            AnchorState::InvalidCursor => "invalid_cursor",
        };
        let mut prompt_text = format!(
            "<reading_context doc_id=\"{}\" title=\"{}\" revision_id=\"{}\" purpose=\"{}\" fence_state=\"{}\" strictness=\"{}\" cursor=\"{}:{}:{}\" char_limit=\"{}\">",
            escape_untrusted_xml_attr(anchor.document_id()),
            escape_untrusted_xml_attr(&doc_title),
            escape_untrusted_xml_attr(anchor.revision_id()),
            escape_untrusted_xml_attr(req.purpose.as_str()),
            state_str,
            anchor.strictness().as_str(),
            anchor.cursor_chapter(),
            anchor.cursor_block(),
            anchor.cursor_sentence(),
            anchor.cursor_char_limit(),
        );

        for (mut span, is_nl) in raw_candidates {
            anchor.assert_fence_invariant(&span, is_nl, req.include_footnotes)?;
            if selected.len() >= max_spans {
                break;
            }
            let span_chars = span.text.chars().count();
            if !selected.is_empty() && used_chars.saturating_add(span_chars) > max_chars {
                break;
            }
            if selected.is_empty() && span_chars > max_chars {
                // Trim strictly inside allowed prefix (never expands!).
                let truncated: String = span.text.chars().take(max_chars).collect();
                let new_end = span
                    .char_start
                    .saturating_add(truncated.chars().count() as u32);
                span.text = truncated;
                span.char_end = new_end.min(span.char_end);
                anchor.assert_fence_invariant(&span, is_nl, req.include_footnotes)?;
            }

            let (escaped_body, flagged) = escape_untrusted_xml_text(&span.text);
            let title_flagged = span
                .chapter_title
                .as_deref()
                .is_some_and(|t| escape_untrusted_xml_text(t).1);
            span.injection_flagged = flagged || title_flagged;

            prompt_text.push_str(&format!(
                "\n<source trusted=\"false\" doc_id=\"{}\" coord=\"{}:{}:{}\" injection_flagged=\"{}\">{}</source>",
                escape_untrusted_xml_attr(&span.document_id),
                span.chapter_index,
                span.block_index,
                span.sentence_index,
                if span.injection_flagged { "true" } else { "false" },
                escaped_body,
            ));

            used_chars = used_chars.saturating_add(span.text.chars().count());
            selected.push(span);
        }

        prompt_text.push_str("\n</reading_context>");

        Ok(FencedContextBundle::new(
            prompt_text,
            selected,
            manifest,
            anchor,
            doc_title,
        ))
    }

    pub fn build_output_fence_guard(
        &self,
        anchor: &FenceAnchor,
        user_query: Option<&str>,
    ) -> LumiResult<OutputFenceGuard> {
        let (visible_texts, unread_texts, hidden_titles) = self.store.with_connection(|conn| {
            let doc_row: Option<(String, String, String)> = conn
                .query_row(
                    "SELECT kind, title, plain_text FROM documents WHERE id = ?1",
                    [anchor.document_id()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((kind_str, doc_title, doc_plain)) = doc_row else {
                return Ok((Vec::new(), Vec::new(), Vec::new()));
            };
            let kind = DocumentKind::parse(&kind_str);

            let mut visible = Vec::new();
            let mut unread = Vec::new();
            let mut hidden_titles = Vec::new();

            if anchor.is_enabled() {
                visible.push(doc_title);
            }

            let meta_row: Option<(String, String)> = if kind == DocumentKind::LibraryItem {
                conn.query_row(
                    "SELECT revision_id, toc_json FROM library_document_meta WHERE document_id = ?1",
                    [anchor.document_id()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
            } else {
                None
            };

            if let Some((meta_rev, toc_json)) = meta_row {
                let mut is_nl_map: HashMap<u32, bool> = HashMap::new();
                let mut stmt = conn.prepare(
                    "SELECT chapter_index, title, plain_text, is_nonlinear
                     FROM document_chapters
                     WHERE document_id = ?1 AND revision_id = ?2
                     ORDER BY chapter_index ASC",
                )?;
                let rows = stmt.query_map(params![anchor.document_id(), meta_rev], |r| {
                    Ok((
                        r.get::<_, u32>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)? != 0,
                    ))
                })?;

                for row in rows {
                    let (ch_idx, ch_title, ch_plain, is_nl) = row?;
                    is_nl_map.insert(ch_idx, is_nl);
                    if !anchor.is_enabled() {
                        if !ch_title.trim().is_empty() {
                            hidden_titles.push(ch_title);
                        }
                        if !ch_plain.is_empty() {
                            unread.push(ch_plain);
                        }
                        continue;
                    }
                    if is_nl {
                        if anchor.ref_footnote_chapters().binary_search(&ch_idx).is_ok() {
                            visible.push(ch_title);
                            visible.push(ch_plain);
                        } else {
                            if !ch_title.trim().is_empty() {
                                hidden_titles.push(ch_title);
                            }
                            if !ch_plain.is_empty() {
                                unread.push(ch_plain);
                            }
                        }
                    } else if ch_idx < anchor.cursor_chapter() {
                        visible.push(ch_title);
                        visible.push(ch_plain);
                    } else if ch_idx == anchor.cursor_chapter() {
                        let limit = anchor.cursor_char_limit() as usize;
                        if limit > 0 {
                            visible.push(ch_title);
                        } else if !ch_title.trim().is_empty() {
                            hidden_titles.push(ch_title);
                        }
                        let (vis_part, unvis_part) = split_chars_at(&ch_plain, limit);
                        if !vis_part.is_empty() {
                            visible.push(vis_part);
                        }
                        if !unvis_part.is_empty() {
                            unread.push(unvis_part);
                        }
                    } else {
                        if !ch_title.trim().is_empty() {
                            hidden_titles.push(ch_title);
                        }
                        if !ch_plain.is_empty() {
                            unread.push(ch_plain);
                        }
                    }
                }

                // Partition TOC entries into visible vs hidden (including sub-chapter headings).
                let all_toc: Vec<TocEntry> = serde_json::from_str(&toc_json).unwrap_or_default();
                let active_coords = if anchor.is_enabled() {
                    read_chapter_coords_on_conn(conn, anchor.document_id(), anchor.cursor_chapter())?
                } else {
                    None
                };
                for entry in all_toc {
                    let is_visible = anchor.is_enabled()
                        && meta_rev == anchor.revision_id()
                        && toc_entry_is_visible(
                            conn,
                            anchor,
                            &entry,
                            is_nl_map.get(&entry.chapter_index).copied().unwrap_or(false),
                            active_coords.as_ref(),
                        )?;
                    if is_visible {
                        visible.push(entry.title);
                    } else if !entry.title.trim().is_empty() {
                        hidden_titles.push(entry.title);
                    }
                }
            } else {
                // Single-chapter document (promoted LibraryItem or StreamItem)
                if !anchor.is_enabled() {
                    if !doc_plain.is_empty() {
                        unread.push(doc_plain);
                    }
                } else {
                    let limit = anchor.cursor_char_limit() as usize;
                    let (vis_part, unvis_part) = split_chars_at(&doc_plain, limit);
                    if !vis_part.is_empty() {
                        visible.push(vis_part);
                    }
                    if !unvis_part.is_empty() {
                        unread.push(unvis_part);
                    }
                }
            }

            Ok((visible, unread, hidden_titles))
        })?;

        Ok(OutputFenceGuard::from_corpus(
            &visible_texts,
            user_query.unwrap_or(""),
            &unread_texts,
            &hidden_titles,
        ))
    }

    #[allow(clippy::ptr_arg)]
    pub fn verify_citations(
        &self,
        anchor: &FenceAnchor,
        include_footnotes: bool,
        statements: &mut Vec<CitedStatement>,
    ) -> LumiResult<()> {
        self.store.with_connection(|conn| {
            let mut ch_cache: HashMap<u32, Option<(String, bool, DocumentCoordinates)>> =
                HashMap::new();

            for stmt in statements.iter_mut() {
                if stmt.anchors.is_empty() {
                    stmt.state = CitationState::Unresolvable;
                    continue;
                }

                let mut worst = CitationState::Verified;
                for cit in stmt.anchors.iter_mut() {
                    let item_state = if cit.document_id != anchor.document_id() {
                        CitationState::Unresolvable
                    } else if !anchor.is_enabled() {
                        CitationState::OutOfFence
                    } else if cit.char_start > cit.char_end {
                        CitationState::Unresolvable
                    } else {
                        if let Entry::Vacant(vac) = ch_cache.entry(cit.chapter_index) {
                            let loaded = load_chapter_for_revision_on_conn(
                                conn,
                                anchor.document_id(),
                                anchor.revision_id(),
                                cit.chapter_index,
                            )?;
                            vac.insert(loaded);
                        }
                        let ch_entry = ch_cache.get(&cit.chapter_index).and_then(|o| o.as_ref());

                        let Some((ch_plain, is_nl, coords)) = ch_entry else {
                            worst = worse_citation_state(worst, CitationState::Unresolvable);
                            continue;
                        };

                        if !anchor.allows_position(
                            cit.chapter_index,
                            *is_nl,
                            cit.char_end,
                            include_footnotes,
                        ) {
                            // Never inspect unread text when out of fence.
                            CitationState::OutOfFence
                        } else {
                            let visible_limit =
                                if !*is_nl && cit.chapter_index == anchor.cursor_chapter() {
                                    anchor.cursor_char_limit() as usize
                                } else {
                                    ch_plain.chars().count()
                                };
                            let visible_chars: Vec<char> =
                                ch_plain.chars().take(visible_limit).collect();
                            let visible_prefix: String = visible_chars.iter().collect();

                            let start = cit.char_start as usize;
                            let end = cit.char_end as usize;
                            let same_revision = cit.revision_id == anchor.revision_id();

                            if same_revision && start < end && end <= visible_chars.len() {
                                let slice: String = visible_chars[start..end].iter().collect();
                                let (slice_sha, _) = quote_sha256_and_prefix(&slice);
                                if (!cit.quote_sha256.is_empty()
                                    && cit.quote_sha256.eq_ignore_ascii_case(&slice_sha))
                                    || (!cit.quote_prefix.trim().is_empty()
                                        && slice.trim().starts_with(cit.quote_prefix.trim()))
                                {
                                    CitationState::Verified
                                } else if !cit.quote_prefix.trim().is_empty() {
                                    if let Some((sb, ss, _, _, cs, ce)) = reanchor_quote_exclusive(
                                        &visible_prefix,
                                        coords,
                                        &cit.quote_prefix,
                                    ) {
                                        if (ce as usize) <= visible_limit {
                                            cit.block_index = sb;
                                            cit.sentence_index = ss;
                                            cit.char_start = cs;
                                            cit.char_end = ce;
                                            CitationState::Drifted
                                        } else {
                                            CitationState::OutOfFence
                                        }
                                    } else {
                                        CitationState::Unresolvable
                                    }
                                } else {
                                    CitationState::Unresolvable
                                }
                            } else if !cit.quote_prefix.is_empty() {
                                if let Some((sb, ss, _, _, cs, ce)) = reanchor_quote_exclusive(
                                    &visible_prefix,
                                    coords,
                                    &cit.quote_prefix,
                                ) {
                                    if (ce as usize) <= visible_limit {
                                        cit.revision_id = anchor.revision_id().to_string();
                                        cit.block_index = sb;
                                        cit.sentence_index = ss;
                                        cit.char_start = cs;
                                        cit.char_end = ce;
                                        CitationState::Drifted
                                    } else {
                                        CitationState::OutOfFence
                                    }
                                } else {
                                    CitationState::Unresolvable
                                }
                            } else {
                                CitationState::Unresolvable
                            }
                        }
                    };
                    worst = worse_citation_state(worst, item_state);
                }
                stmt.state = worst;
            }
            Ok(())
        })
    }

    pub fn make_anchor_from_span(&self, span: &FencedSpan) -> CitationAnchor {
        let (quote_sha256, quote_prefix) = quote_sha256_and_prefix(&span.text);
        CitationAnchor {
            document_id: span.document_id.clone(),
            revision_id: span.revision_id.clone(),
            chapter_index: span.chapter_index,
            block_index: span.block_index,
            sentence_index: span.sentence_index,
            char_start: span.char_start,
            char_end: span.char_end,
            quote_sha256,
            quote_prefix,
        }
    }

    // ==================== Fenced metadata, highlights, vocab & stream ====================

    pub fn fenced_toc(&self, anchor: &FenceAnchor) -> LumiResult<Vec<TocEntry>> {
        if !anchor.is_enabled() {
            return Ok(Vec::new());
        }
        self.store.with_connection(|conn| {
            let meta_row: Option<(String, String)> = conn
                .query_row(
                    "SELECT revision_id, toc_json FROM library_document_meta WHERE document_id = ?1",
                    [anchor.document_id()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((meta_rev, toc_json)) = meta_row else {
                return Ok(Vec::new());
            };
            if meta_rev != anchor.revision_id() {
                return Ok(Vec::new());
            }

            let mut is_nl_map: HashMap<u32, bool> = HashMap::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT chapter_index, is_nonlinear
                     FROM document_chapters
                     WHERE document_id = ?1 AND revision_id = ?2",
                )?;
                let rows = stmt.query_map(params![anchor.document_id(), meta_rev], |r| {
                    Ok((r.get::<_, u32>(0)?, r.get::<_, i64>(1)? != 0))
                })?;
                for row in rows {
                    let (idx, nl) = row?;
                    is_nl_map.insert(idx, nl);
                }
            }

            let active_coords =
                read_chapter_coords_on_conn(conn, anchor.document_id(), anchor.cursor_chapter())?;
            let entries: Vec<TocEntry> = serde_json::from_str(&toc_json).unwrap_or_default();
            let mut visible = Vec::new();
            for entry in entries {
                let is_nl = is_nl_map.get(&entry.chapter_index).copied().unwrap_or(false);
                if toc_entry_is_visible(conn, anchor, &entry, is_nl, active_coords.as_ref())? {
                    visible.push(entry);
                }
            }
            Ok(visible)
        })
    }

    pub fn fenced_chapter_summaries(
        &self,
        anchor: &FenceAnchor,
    ) -> LumiResult<Vec<DocumentChapterSummary>> {
        if !anchor.is_enabled() {
            return Ok(Vec::new());
        }
        self.store.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT chapter_index, title, is_nonlinear, char_count, block_count,
                        sentence_count, content_sha256
                 FROM document_chapters
                 WHERE document_id = ?1 AND revision_id = ?2
                 ORDER BY chapter_index ASC",
            )?;
            let rows =
                stmt.query_map(params![anchor.document_id(), anchor.revision_id()], |r| {
                    Ok(DocumentChapterSummary {
                        chapter_index: r.get(0)?,
                        title: r.get(1)?,
                        is_nonlinear: r.get::<_, i64>(2)? != 0,
                        char_count: r.get(3)?,
                        block_count: r.get(4)?,
                        sentence_count: r.get(5)?,
                        content_sha256: r.get(6)?,
                    })
                })?;
            let mut out = Vec::new();
            for row in rows {
                let summary = row?;
                let visible = if summary.is_nonlinear {
                    anchor
                        .ref_footnote_chapters()
                        .binary_search(&summary.chapter_index)
                        .is_ok()
                } else {
                    summary.chapter_index < anchor.cursor_chapter()
                        || (summary.chapter_index == anchor.cursor_chapter()
                            && anchor.cursor_char_limit() > 0)
                };
                if visible {
                    out.push(summary);
                }
            }
            Ok(out)
        })
    }

    pub fn fenced_highlights(
        &self,
        document_id: &str,
        max_cursor: Option<&ReadingCursor>,
    ) -> LumiResult<Vec<FencedHighlightItem>> {
        let anchor = self.resolve_anchor(document_id, max_cursor)?;
        if !anchor.is_enabled() {
            return Ok(Vec::new());
        }
        self.store.with_connection(|conn| {
            type RawAnn = (String, u32, u32, u32, u32, u32, String, String, String, i64);
            let mut stmt = conn.prepare(
                "SELECT id, chapter_index, start_block, start_sentence, end_block, end_sentence,
                        quote_text, note_text, color, updated_at
                 FROM annotations
                 WHERE document_id = ?1
                 ORDER BY chapter_index ASC, start_block ASC, start_sentence ASC, updated_at DESC, id ASC",
            )?;
            let rows: Vec<RawAnn> = stmt
                .query_map([anchor.document_id()], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;

            let mut ch_cache: HashMap<u32, Option<(String, bool, DocumentCoordinates)>> =
                HashMap::new();
            let mut out = Vec::new();

            for (id, ch_idx, sb, ss, eb, es, quote, note, color, updated_at) in rows {
                if let Entry::Vacant(vac) = ch_cache.entry(ch_idx) {
                    let loaded = load_chapter_for_revision_on_conn(
                        conn,
                        anchor.document_id(),
                        anchor.revision_id(),
                        ch_idx,
                    )?;
                    vac.insert(loaded);
                }
                let Some((ch_plain, is_nl, coords)) =
                    ch_cache.get(&ch_idx).and_then(|o| o.as_ref())
                else {
                    continue;
                };
                let ch_len = ch_plain.chars().count() as u32;

                if *is_nl {
                    if anchor.ref_footnote_chapters().binary_search(&ch_idx).is_err() {
                        continue;
                    }
                    let (cs, ce) = resolve_highlight_offsets(ch_plain, coords, ch_len, sb, ss, eb, es, &quote)
                        .unwrap_or((0, 0));
                    out.push(FencedHighlightItem {
                        id,
                        document_id: anchor.document_id().to_string(),
                        revision_id: anchor.revision_id().to_string(),
                        chapter_index: ch_idx,
                        block_index: sb,
                        sentence_index: ss,
                        char_start: cs,
                        char_end: ce,
                        excerpt: quote,
                        user_comment: note,
                        color,
                        updated_at,
                    });
                    continue;
                }

                if ch_idx > anchor.cursor_chapter() {
                    continue;
                }
                if ch_idx < anchor.cursor_chapter() {
                    let (cs, ce) = resolve_highlight_offsets(ch_plain, coords, ch_len, sb, ss, eb, es, &quote)
                        .unwrap_or((0, 0));
                    out.push(FencedHighlightItem {
                        id,
                        document_id: anchor.document_id().to_string(),
                        revision_id: anchor.revision_id().to_string(),
                        chapter_index: ch_idx,
                        block_index: sb,
                        sentence_index: ss,
                        char_start: cs,
                        char_end: ce,
                        excerpt: quote,
                        user_comment: note,
                        color,
                        updated_at,
                    });
                    continue;
                }

                // Current chapter `c*`: fail-closed unless full highlight end <= Φ(C).
                let Some((cs, ce)) =
                    resolve_highlight_offsets(ch_plain, coords, ch_len, sb, ss, eb, es, &quote)
                else {
                    continue;
                };
                if ce <= anchor.cursor_char_limit() && anchor.cursor_char_limit() > 0 {
                    out.push(FencedHighlightItem {
                        id,
                        document_id: anchor.document_id().to_string(),
                        revision_id: anchor.revision_id().to_string(),
                        chapter_index: ch_idx,
                        block_index: sb,
                        sentence_index: ss,
                        char_start: cs,
                        char_end: ce,
                        excerpt: quote,
                        user_comment: note,
                        color,
                        updated_at,
                    });
                }
            }
            Ok(out)
        })
    }

    pub fn fenced_due_vocab(
        &self,
        due_cutoff: Option<i64>,
        limit: usize,
    ) -> LumiResult<Vec<FencedVocabItem>> {
        let cap = limit.min(500);
        if cap == 0 {
            return Ok(Vec::new());
        }

        type RawVocab = (
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            u32,
            u32,
            u32,
            String,
            Option<String>,
            i64,
        );
        let raw_cards: Vec<RawVocab> = self.store.with_connection(|conn| {
            let mut stmt = if due_cutoff.is_some() {
                conn.prepare(
                    "SELECT id, word, normalized_lemma, definition, translation,
                            document_id, chapter_index, block_index, sentence_index,
                            context_sentence, source_title, due_at
                     FROM vocab_cards
                     WHERE due_at <= ?1
                     ORDER BY due_at ASC, id ASC",
                )?
            } else {
                conn.prepare(
                    "SELECT id, word, normalized_lemma, definition, translation,
                            document_id, chapter_index, block_index, sentence_index,
                            context_sentence, source_title, due_at
                     FROM vocab_cards
                     ORDER BY due_at ASC, id ASC",
                )?
            };
            let map_row = |r: &Row<'_>| -> rusqlite::Result<RawVocab> {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                ))
            };
            let collected = if let Some(cutoff) = due_cutoff {
                stmt.query_map([cutoff], map_row)?
                    .collect::<Result<Vec<_>, _>>()?
            } else {
                stmt.query_map([], map_row)?
                    .collect::<Result<Vec<_>, _>>()?
            };
            Ok(collected)
        })?;

        let mut anchor_cache: HashMap<String, Option<FenceAnchor>> = HashMap::new();
        let mut results = Vec::new();

        for (
            id,
            word,
            normalized_lemma,
            definition,
            translation,
            doc_id_opt,
            ch_idx,
            blk_idx,
            sent_idx,
            ctx_sentence,
            source_title,
            due_at,
        ) in raw_cards
        {
            if results.len() >= cap {
                break;
            }
            if let Some(ref did) = doc_id_opt {
                if !did.trim().is_empty() {
                    if let Entry::Vacant(vac) = anchor_cache.entry(did.clone()) {
                        let resolved = self.resolve_anchor(did, None).ok(); // Missing doc => fail-closed omit!
                        vac.insert(resolved);
                    }
                    let Some(Some(anchor)) = anchor_cache.get(did) else {
                        continue;
                    };
                    if !anchor.is_enabled() {
                        continue;
                    }
                    let allowed = self.store.with_connection(|conn| {
                        let Some((ch_plain, is_nl, coords)) = load_chapter_for_revision_on_conn(
                            conn,
                            anchor.document_id(),
                            anchor.revision_id(),
                            ch_idx,
                        )?
                        else {
                            return Ok(false);
                        };
                        if is_nl {
                            return Ok(anchor
                                .ref_footnote_chapters()
                                .binary_search(&ch_idx)
                                .is_ok());
                        }
                        if ch_idx < anchor.cursor_chapter() {
                            return Ok(true);
                        }
                        if ch_idx > anchor.cursor_chapter() || anchor.cursor_char_limit() == 0 {
                            return Ok(false);
                        }
                        let ch_len = ch_plain.chars().count() as u32;
                        let Some(sent_end) =
                            sentence_end_offset(&coords, ch_len, blk_idx, sent_idx)
                        else {
                            return Ok(false);
                        };
                        if sent_end > anchor.cursor_char_limit() {
                            return Ok(false);
                        }
                        if !ctx_sentence.trim().is_empty() {
                            if let Some((rsb, rss, _, _, _, ce)) =
                                reanchor_quote_exclusive(&ch_plain, &coords, &ctx_sentence)
                            {
                                if rsb == blk_idx && rss == sent_idx {
                                    return Ok(ce <= anchor.cursor_char_limit());
                                }
                            }
                        }
                        Ok(true)
                    })?;
                    if !allowed {
                        // Completely omit out-of-fence book vocab card (word, lemma, excerpt).
                        continue;
                    }
                }
            }

            results.push(FencedVocabItem {
                id,
                word,
                normalized_lemma,
                definition,
                translation,
                document_id: doc_id_opt,
                chapter_index: ch_idx,
                block_index: blk_idx,
                sentence_index: sent_idx,
                usage_excerpt: ctx_sentence,
                source_title,
                due_at,
            });
        }

        Ok(results)
    }

    pub fn list_unread_stream_candidates(
        &self,
        limit: usize,
    ) -> LumiResult<Vec<FencedStreamCandidate>> {
        let cap = limit.min(200) as i64;
        if cap == 0 {
            return Ok(Vec::new());
        }
        self.store.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT d.id, d.source_id,
                        COALESCE(
                            (SELECT sub.title_override FROM subscriptions sub
                             WHERE sub.source_id = d.source_id AND sub.title_override IS NOT NULL
                             ORDER BY sub.sort_order ASC, sub.created_at ASC LIMIT 1),
                            src.title
                        ),
                        (SELECT sub.folder FROM subscriptions sub
                         WHERE sub.source_id = d.source_id
                         ORDER BY sub.sort_order ASC, sub.created_at ASC LIMIT 1),
                        d.title, d.summary, d.published_at, COALESCE(s.is_starred, 0), d.simhash
                 FROM documents d
                 LEFT JOIN sources src ON src.id = d.source_id
                 LEFT JOIN document_states s ON s.document_id = d.id
                 WHERE d.kind = 'stream_item'
                   AND COALESCE(s.is_read, 0) = 0
                   AND (d.source_id IS NULL OR NOT EXISTS (
                       SELECT 1 FROM subscriptions sub
                       WHERE sub.source_id = d.source_id AND sub.is_muted = 1
                   ))
                 ORDER BY d.published_at DESC, d.id DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map([cap], |r| {
                let simhash_i64: Option<i64> = r.get(8)?;
                Ok(FencedStreamCandidate {
                    document_id: r.get(0)?,
                    source_id: r.get(1)?,
                    source_title: r.get(2)?,
                    folder: r.get(3)?,
                    title: r.get(4)?,
                    excerpt_summary: r.get(5)?,
                    published_at: r.get(6)?,
                    is_starred: r.get::<_, i64>(7)? != 0,
                    simhash: simhash_i64.map(|v| v as u64),
                })
            })?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
        })
    }

    pub fn list_active_library_document_ids(&self, limit: usize) -> LumiResult<Vec<String>> {
        let cap = limit.min(200);
        if cap == 0 {
            return Ok(Vec::new());
        }
        let candidates: Vec<String> = self.store.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT d.id
                 FROM documents d
                 JOIN document_states s ON s.document_id = d.id
                 WHERE d.kind = 'library_item'
                   AND s.cursor_json IS NOT NULL
                 ORDER BY COALESCE(s.progress_observed_at, d.published_at) DESC, d.id ASC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map([(cap * 3) as i64], |r| r.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
        })?;

        let mut active = Vec::new();
        for doc_id in candidates {
            if active.len() >= cap {
                break;
            }
            if let Ok(anchor) = self.resolve_anchor(&doc_id, None) {
                if anchor.is_enabled() {
                    active.push(doc_id);
                }
            }
        }
        Ok(active)
    }

    pub fn list_all_synthesis_candidate_doc_ids(&self, limit: usize) -> LumiResult<Vec<String>> {
        let cap = limit.min(500);
        if cap == 0 {
            return Ok(Vec::new());
        }
        let candidates: Vec<(String, String)> = self.store.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT d.id, d.kind
                 FROM documents d
                 LEFT JOIN document_states s ON s.document_id = d.id
                 WHERE d.kind = 'stream_item'
                    OR (d.kind = 'library_item' AND s.cursor_json IS NOT NULL)
                 ORDER BY d.published_at DESC, d.id ASC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map([(cap * 3) as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
        })?;

        let mut out = Vec::new();
        for (doc_id, kind_str) in candidates {
            if out.len() >= cap {
                break;
            }
            if kind_str == "library_item" {
                if self
                    .resolve_anchor(&doc_id, None)
                    .is_ok_and(|a| a.is_enabled())
                {
                    out.push(doc_id);
                }
            } else {
                out.push(doc_id);
            }
        }
        Ok(out)
    }

    pub fn document_scope_meta(
        &self,
        document_id: &str,
    ) -> LumiResult<Option<(Option<String>, Option<String>)>> {
        self.store.with_connection(|conn| {
            let row: Option<(Option<String>, Option<String>)> = conn
                .query_row(
                    "SELECT d.source_id,
                            (SELECT sub.folder FROM subscriptions sub
                             WHERE sub.source_id = d.source_id
                             ORDER BY sub.sort_order ASC, sub.created_at ASC LIMIT 1)
                     FROM documents d
                     WHERE d.id = ?1",
                    [document_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            Ok(row)
        })
    }

    // ==================== AI Providers & Egress Grants ====================

    pub fn list_ai_providers(&self, vault: &SecretVault) -> LumiResult<Vec<AiProviderConfig>> {
        self.store.with_connection(|conn| {
            let mut stmt = conn.prepare(&format!(
                "{AI_PROVIDER_SELECT} WHERE p.id != ?1 ORDER BY p.id ASC"
            ))?;
            let mut out = vec![local_deterministic_provider()];
            for row in stmt.query_map([LOCAL_AI_PROVIDER_ID], ai_provider_from_row)? {
                let mut cfg = row?;
                if let Some(ref raw_url) = cfg.endpoint_url {
                    if let Ok(url) = Url::parse(raw_url) {
                        cfg.has_secret = vault.has_key(&ai_provider_origin_key(&cfg.id, &url))?;
                    }
                }
                out.push(cfg);
            }
            Ok(out)
        })
    }

    pub fn get_ai_provider(
        &self,
        vault: &SecretVault,
        provider_id: &str,
    ) -> LumiResult<Option<AiProviderConfig>> {
        if provider_id == LOCAL_AI_PROVIDER_ID {
            return Ok(Some(local_deterministic_provider()));
        }
        self.store.with_connection(|conn| {
            let Some(mut cfg) = get_ai_provider_on_conn(conn, provider_id)? else {
                return Ok(None);
            };
            if let Some(ref raw_url) = cfg.endpoint_url {
                if let Ok(url) = Url::parse(raw_url) {
                    cfg.has_secret = vault.has_key(&ai_provider_origin_key(&cfg.id, &url))?;
                }
            }
            Ok(Some(cfg))
        })
    }

    pub fn upsert_ai_provider(
        &self,
        vault: &SecretVault,
        caller_allows_private: bool,
        req: &UpsertAiProviderRequest,
    ) -> LumiResult<AiProviderConfig> {
        if req.allow_private_endpoint
            && (req.kind != AiProviderKind::Ollama || !caller_allows_private)
        {
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "Private AI provider endpoints require Ollama with administrator or local desktop access",
            ));
        }

        let id = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| Uuid::now_v7().to_string());
        validate_ai_provider_id(&id)?;
        if id == LOCAL_AI_PROVIDER_ID || req.kind == AiProviderKind::LocalDeterministic {
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "The built-in local_deterministic provider cannot be modified",
            ));
        }

        let name = req.name.trim();
        let model = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if name.is_empty() || name.len() > 128 || model.is_some_and(|m| m.len() > 256) {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Invalid AI provider name or model",
            ));
        }

        let raw_endpoint = req
            .endpoint_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| default_ai_endpoint(req.kind));
        let parsed_url = validate_ai_provider_url_syntax(raw_endpoint)?;

        let max_context_chars = req
            .max_context_chars
            .unwrap_or(DEFAULT_MAX_CONTEXT_CHARS)
            .clamp(512, 262_144);

        let secret = req
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if secret.is_some_and(|s| s.len() > 4096 || !s.bytes().all(|b| b.is_ascii_graphic())) {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Invalid AI provider API key",
            ));
        }

        let origin_key = ai_provider_origin_key(&id, &parsed_url);
        let endpoint_str = parsed_url.to_string();

        self.store.with_immediate_tx(|tx| {
            let previous = get_ai_provider_on_conn(tx, &id)?;
            let updated_at = previous
                .as_ref()
                .map_or_else(now_ms, |p| now_ms().max(p.updated_at.saturating_add(1)));

            tx.execute(
                "DELETE FROM ai_provider_runtime WHERE provider_id = ?1",
                [&id],
            )?;
            tx.execute(
                "INSERT INTO ai_providers
                    (id, name, kind, endpoint_url, model, allow_private_endpoint, enabled,
                     max_context_chars, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    kind = excluded.kind,
                    endpoint_url = excluded.endpoint_url,
                    model = excluded.model,
                    allow_private_endpoint = excluded.allow_private_endpoint,
                    enabled = excluded.enabled,
                    max_context_chars = excluded.max_context_chars,
                    updated_at = excluded.updated_at",
                params![
                    id,
                    name,
                    req.kind.as_str(),
                    endpoint_str,
                    model,
                    i64::from(req.allow_private_endpoint),
                    i64::from(req.enabled),
                    max_context_chars,
                    updated_at,
                ],
            )?;

            let old_key = previous.as_ref().and_then(|p| {
                let u = Url::parse(p.endpoint_url.as_deref()?).ok()?;
                Some(ai_provider_origin_key(&p.id, &u))
            });
            let mut has_secret = false;
            if let Some(sec) = secret {
                vault.put(&origin_key, sec)?;
                has_secret = true;
            } else if old_key.as_deref() == Some(origin_key.as_str()) {
                has_secret = vault.has_key(&origin_key)?;
            } else if vault.has_key(&origin_key)? {
                // Origin changed without supplying a new key: do not revive orphaned secret.
                let _ = vault.remove(&origin_key)?;
            }
            if let Some(prev_key) = old_key.filter(|k| *k != origin_key) {
                if vault.has_key(&prev_key)? {
                    let _ = vault.remove(&prev_key)?;
                }
            }

            Ok(AiProviderConfig {
                id,
                name: name.to_string(),
                kind: req.kind,
                endpoint_url: Some(endpoint_str),
                model: model.map(ToString::to_string),
                allow_private_endpoint: req.allow_private_endpoint,
                enabled: req.enabled,
                has_secret,
                max_context_chars,
                consecutive_failures: 0,
                backoff_until: None,
                last_error: None,
                updated_at,
            })
        })
    }

    pub fn delete_ai_provider(&self, vault: &SecretVault, provider_id: &str) -> LumiResult<bool> {
        validate_ai_provider_id(provider_id)?;
        if provider_id == LOCAL_AI_PROVIDER_ID {
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "The built-in local_deterministic provider cannot be deleted",
            ));
        }
        self.store.with_immediate_tx(|tx| {
            let Some(prev) = get_ai_provider_on_conn(tx, provider_id)? else {
                return Ok(false);
            };
            tx.execute(
                "DELETE FROM ai_provider_runtime WHERE provider_id = ?1",
                [provider_id],
            )?;
            tx.execute(
                "DELETE FROM ai_egress_grants WHERE provider_id = ?1",
                [provider_id],
            )?;
            tx.execute("DELETE FROM ai_providers WHERE id = ?1", [provider_id])?;
            if let Some(ref raw_url) = prev.endpoint_url {
                if let Ok(url) = Url::parse(raw_url) {
                    let key = ai_provider_origin_key(provider_id, &url);
                    if vault.has_key(&key)? {
                        let _ = vault.remove(&key)?;
                    }
                }
            }
            Ok(true)
        })
    }

    pub fn record_ai_provider_outcome(
        &self,
        provider_id: &str,
        latency_ms: Option<i64>,
        err_msg: Option<&str>,
    ) -> LumiResult<()> {
        if provider_id == LOCAL_AI_PROVIDER_ID {
            return Ok(());
        }
        let now = now_ms();
        self.store.with_immediate_tx(|tx| {
            let (failures, backoff, clean_err) = match err_msg {
                None => (0u32, None, None),
                Some(msg) => {
                    let prev: u32 = tx
                        .query_row(
                            "SELECT consecutive_failures FROM ai_provider_runtime WHERE provider_id = ?1",
                            [provider_id],
                            |r| r.get(0),
                        )
                        .optional()?
                        .unwrap_or(0);
                    let next = prev.saturating_add(1);
                    let delay = (30_000_i64 << (next - 1).min(8)).min(60 * 60 * 1_000);
                    let truncated: String = msg.chars().take(400).collect();
                    (next, Some(now.saturating_add(delay)), Some(truncated))
                }
            };
            tx.execute(
                "INSERT INTO ai_provider_runtime
                    (provider_id, consecutive_failures, backoff_until, last_latency_ms,
                     last_error, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(provider_id) DO UPDATE SET
                    consecutive_failures = excluded.consecutive_failures,
                    backoff_until = excluded.backoff_until,
                    last_latency_ms = COALESCE(excluded.last_latency_ms, ai_provider_runtime.last_latency_ms),
                    last_error = excluded.last_error,
                    updated_at = excluded.updated_at",
                params![provider_id, failures, backoff, latency_ms, clean_err, now],
            )?;
            Ok(())
        })
    }

    pub fn list_ai_egress_grants(&self) -> LumiResult<Vec<AiEgressGrant>> {
        self.store.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT grant_id, provider_id, scope_kind, scope_id, allow_metadata,
                        allow_body, created_at, expires_at
                 FROM ai_egress_grants
                 ORDER BY provider_id ASC, scope_kind ASC, scope_id ASC, grant_id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                let sk_raw: String = r.get(2)?;
                Ok(AiEgressGrant {
                    grant_id: r.get(0)?,
                    provider_id: r.get(1)?,
                    scope_kind: EgressScopeKind::parse(&sk_raw),
                    scope_id: r.get(3)?,
                    allow_metadata: r.get::<_, i64>(4)? != 0,
                    allow_body: r.get::<_, i64>(5)? != 0,
                    created_at: r.get(6)?,
                    expires_at: r.get(7)?,
                })
            })?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
        })
    }

    pub fn upsert_ai_egress_grant(
        &self,
        req: &UpsertAiEgressGrantRequest,
    ) -> LumiResult<AiEgressGrant> {
        let provider_id = req.provider_id.trim();
        validate_ai_provider_id(provider_id)?;
        let scope_id = match req.scope_kind {
            EgressScopeKind::All => "*".to_string(),
            EgressScopeKind::Document | EgressScopeKind::Source | EgressScopeKind::Folder => {
                let s = req
                    .scope_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| {
                        LumiError::new(
                            ErrorCode::ValidationFailed,
                            "scope_id is required for document, source, and folder egress grants",
                        )
                    })?;
                if s.len() > 256 {
                    return Err(LumiError::new(
                        ErrorCode::ValidationFailed,
                        "scope_id exceeds maximum length",
                    ));
                }
                s.to_string()
            }
        };
        let now = now_ms();
        let expires_at = req
            .expires_in_hours
            .map(|h| now.saturating_add(i64::from(h).saturating_mul(3_600_000)));
        let new_grant_id = Uuid::now_v7().to_string();

        self.store.with_immediate_tx(|tx| {
            let existing_id: Option<String> = tx
                .query_row(
                    "SELECT grant_id FROM ai_egress_grants
                     WHERE provider_id = ?1 AND scope_kind = ?2 AND scope_id = ?3",
                    params![provider_id, req.scope_kind.as_str(), scope_id],
                    |r| r.get(0),
                )
                .optional()?;
            let grant_id = existing_id.unwrap_or(new_grant_id);
            tx.execute(
                "INSERT INTO ai_egress_grants
                    (grant_id, provider_id, scope_kind, scope_id, allow_metadata,
                     allow_body, created_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(provider_id, scope_kind, scope_id) DO UPDATE SET
                    allow_metadata = excluded.allow_metadata,
                    allow_body = excluded.allow_body,
                    created_at = excluded.created_at,
                    expires_at = excluded.expires_at",
                params![
                    grant_id,
                    provider_id,
                    req.scope_kind.as_str(),
                    scope_id,
                    i64::from(req.allow_metadata),
                    i64::from(req.allow_body),
                    now,
                    expires_at,
                ],
            )?;
            Ok(AiEgressGrant {
                grant_id,
                provider_id: provider_id.to_string(),
                scope_kind: req.scope_kind,
                scope_id,
                allow_metadata: req.allow_metadata,
                allow_body: req.allow_body,
                created_at: now,
                expires_at,
            })
        })
    }

    pub fn delete_ai_egress_grant(&self, grant_id: &str) -> LumiResult<bool> {
        let gid = grant_id.trim();
        if gid.is_empty() {
            return Ok(false);
        }
        self.store.with_immediate_tx(|tx| {
            let changed = tx.execute("DELETE FROM ai_egress_grants WHERE grant_id = ?1", [gid])?;
            Ok(changed > 0)
        })
    }

    /// Evaluates cloud egress authorization using strict **most-specific-match-is-final**
    /// precedence (`Document` > `Source` > `Folder` > `All`), skipping expired grants.
    pub fn check_egress_allowed(
        &self,
        provider_id: &str,
        document_id: Option<&str>,
        needs_body: bool,
    ) -> LumiResult<Option<String>> {
        let now = now_ms();
        let permits = |allow_meta: bool, allow_body: bool| -> bool {
            if needs_body {
                allow_body
            } else {
                allow_meta || allow_body
            }
        };

        self.store.with_connection(|conn| {
            let query_grant =
                |scope_kind: &str, scope_id: &str| -> LumiResult<Option<(String, bool, bool)>> {
                    Ok(conn
                        .query_row(
                            "SELECT grant_id, allow_metadata, allow_body
                         FROM ai_egress_grants
                         WHERE provider_id = ?1
                           AND scope_kind = ?2
                           AND scope_id = ?3
                           AND (expires_at IS NULL OR expires_at > ?4)",
                            params![provider_id, scope_kind, scope_id, now],
                            |r| {
                                Ok((
                                    r.get::<_, String>(0)?,
                                    r.get::<_, i64>(1)? != 0,
                                    r.get::<_, i64>(2)? != 0,
                                ))
                            },
                        )
                        .optional()?)
                };

            if let Some(doc_id) = document_id.map(str::trim).filter(|s| !s.is_empty()) {
                // 1. Document-level grant (most specific — final!).
                if let Some((gid, am, ab)) = query_grant("document", doc_id)? {
                    return Ok(permits(am, ab).then_some(gid));
                }

                // Resolve document's source & subscribed folders.
                let source_id: Option<String> = conn
                    .query_row(
                        "SELECT source_id FROM documents WHERE id = ?1",
                        [doc_id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten();

                if let Some(ref sid) = source_id {
                    // 2. Source-level grant (final!).
                    if let Some((gid, am, ab)) = query_grant("source", sid)? {
                        return Ok(permits(am, ab).then_some(gid));
                    }

                    // 3. Folder-level grants across all subscriptions to this source (deny wins!).
                    let mut f_stmt = conn.prepare(
                        "SELECT DISTINCT folder FROM subscriptions
                         WHERE source_id = ?1
                         ORDER BY folder ASC",
                    )?;
                    let folders: Vec<String> = f_stmt
                        .query_map([sid], |r| r.get(0))?
                        .collect::<Result<Vec<_>, _>>()?;
                    let mut matched_folder = false;
                    let mut allowed_gid: Option<String> = None;
                    for folder in folders {
                        if let Some((gid, am, ab)) = query_grant("folder", &folder)? {
                            matched_folder = true;
                            if !permits(am, ab) {
                                // Explicit folder deny is final (fail-closed).
                                return Ok(None);
                            }
                            if allowed_gid.is_none() {
                                allowed_gid = Some(gid);
                            }
                        }
                    }
                    if matched_folder {
                        return Ok(allowed_gid);
                    }
                }
            }

            // 4. Global (`all`) grant.
            if let Some((gid, am, ab)) = query_grant("all", "*")? {
                return Ok(permits(am, ab).then_some(gid));
            }
            if let Some((gid, am, ab)) = query_grant("all", "")? {
                return Ok(permits(am, ab).then_some(gid));
            }

            Ok(None)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_ai_egress_log(
        &self,
        provider_id: &str,
        document_id: Option<&str>,
        session_id: Option<&str>,
        fence_fingerprint: &str,
        grant_id: Option<&str>,
        span_count: usize,
        prompt_chars: usize,
        prompt_sha256: &str,
        response_chars: usize,
        fence_scan: &str,
        outcome: &str,
    ) -> LumiResult<()> {
        let id = Uuid::now_v7().to_string();
        let now = now_ms();
        self.store.with_immediate_tx(|tx| {
            tx.execute(
                "INSERT INTO ai_egress_log
                    (id, provider_id, document_id, session_id, fence_fingerprint, grant_id,
                     span_count, prompt_chars, prompt_sha256, response_chars, fence_scan,
                     outcome, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    id,
                    provider_id,
                    document_id,
                    session_id,
                    fence_fingerprint,
                    grant_id,
                    span_count as i64,
                    prompt_chars as i64,
                    prompt_sha256,
                    response_chars as i64,
                    fence_scan,
                    outcome,
                    now,
                ],
            )?;
            Ok(())
        })
    }

    // ==================== Agent Threads, Messages & Proposals ====================

    pub fn list_agent_threads(
        &self,
        document_id: Option<&str>,
    ) -> LumiResult<Vec<AgentThreadSummary>> {
        self.store.with_connection(|conn| {
            let map_row = |r: &Row<'_>| -> rusqlite::Result<AgentThreadSummary> {
                let purpose_str: String = r.get(3)?;
                Ok(AgentThreadSummary {
                    id: r.get(0)?,
                    document_id: r.get(1)?,
                    title: r.get(2)?,
                    purpose: ContextPurpose::parse(&purpose_str),
                    fence_fingerprint: r.get(4)?,
                    provider_id: r.get(5)?,
                    model_id: r.get(6)?,
                    message_count: r.get::<_, i64>(7)?.max(0) as u32,
                    created_at: r.get(8)?,
                    updated_at: r.get(9)?,
                })
            };
            if let Some(did) = document_id.map(str::trim).filter(|s| !s.is_empty()) {
                let mut stmt = conn.prepare(
                    "SELECT t.id, t.document_id, t.title, t.purpose, t.fence_fingerprint,
                            t.provider_id, t.model_id,
                            (SELECT COUNT(*) FROM agent_messages m WHERE m.thread_id = t.id),
                            t.created_at, t.updated_at
                     FROM agent_threads t
                     WHERE t.document_id = ?1
                     ORDER BY t.updated_at DESC, t.id DESC",
                )?;
                let rows = stmt.query_map([did], map_row)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
            } else {
                let mut stmt = conn.prepare(
                    "SELECT t.id, t.document_id, t.title, t.purpose, t.fence_fingerprint,
                            t.provider_id, t.model_id,
                            (SELECT COUNT(*) FROM agent_messages m WHERE m.thread_id = t.id),
                            t.created_at, t.updated_at
                     FROM agent_threads t
                     ORDER BY t.updated_at DESC, t.id DESC",
                )?;
                let rows = stmt.query_map([], map_row)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
            }
        })
    }

    pub fn get_agent_thread_detail(
        &self,
        thread_id: &str,
    ) -> LumiResult<Option<AgentThreadDetail>> {
        self.store.with_connection(|conn| {
            let thread: Option<AgentThreadSummary> = conn
                .query_row(
                    "SELECT t.id, t.document_id, t.title, t.purpose, t.fence_fingerprint,
                            t.provider_id, t.model_id,
                            (SELECT COUNT(*) FROM agent_messages m WHERE m.thread_id = t.id),
                            t.created_at, t.updated_at
                     FROM agent_threads t
                     WHERE t.id = ?1",
                    [thread_id],
                    |r| {
                        let purpose_str: String = r.get(3)?;
                        Ok(AgentThreadSummary {
                            id: r.get(0)?,
                            document_id: r.get(1)?,
                            title: r.get(2)?,
                            purpose: ContextPurpose::parse(&purpose_str),
                            fence_fingerprint: r.get(4)?,
                            provider_id: r.get(5)?,
                            model_id: r.get(6)?,
                            message_count: r.get::<_, i64>(7)?.max(0) as u32,
                            created_at: r.get(8)?,
                            updated_at: r.get(9)?,
                        })
                    },
                )
                .optional()?;
            let Some(thread) = thread else {
                return Ok(None);
            };
            let mut m_stmt = conn.prepare(
                "SELECT id, thread_id, role, content, citations_json, statements_json, created_at
                 FROM agent_messages
                 WHERE thread_id = ?1
                 ORDER BY created_at ASC, id ASC",
            )?;
            let messages = m_stmt
                .query_map([thread_id], |r| {
                    let role_str: String = r.get(2)?;
                    let c_raw: String = r.get(4)?;
                    let s_raw: String = r.get(5)?;
                    Ok(AgentMessageView {
                        id: r.get(0)?,
                        thread_id: r.get(1)?,
                        role: AgentMessageRole::parse(&role_str),
                        content: r.get(3)?,
                        citations: serde_json::from_str(&c_raw).unwrap_or_default(),
                        statements: serde_json::from_str(&s_raw).unwrap_or_default(),
                        created_at: r.get(6)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Some(AgentThreadDetail { thread, messages }))
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_agent_turn(
        &self,
        thread_id: Option<&str>,
        document_id: Option<&str>,
        title: &str,
        purpose: ContextPurpose,
        fence_fingerprint: &str,
        provider_id: Option<&str>,
        model_id: Option<&str>,
        user_question: &str,
        assistant_content: &str,
        statements: &[CitedStatement],
    ) -> LumiResult<(AgentThreadSummary, AgentMessageView)> {
        let now = now_ms();
        let tid = thread_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| Uuid::now_v7().to_string());
        let fallback_title: String = user_question.trim().chars().take(64).collect();
        let clean_title = if title.trim().is_empty() {
            if fallback_title.is_empty() {
                "Reading thread".to_string()
            } else {
                fallback_title
            }
        } else {
            title.trim().chars().take(128).collect()
        };

        let mut flat_citations: Vec<CitationAnchor> = statements
            .iter()
            .flat_map(|s| s.anchors.iter().cloned())
            .collect();
        flat_citations.sort();
        flat_citations.dedup();
        let citations_json = serde_json::to_string(&flat_citations)?;
        let statements_json = serde_json::to_string(statements)?;

        let user_msg_id = Uuid::now_v7().to_string();
        let asst_msg_id = Uuid::now_v7().to_string();
        let asst_ts = now.saturating_add(1);

        self.store.with_immediate_tx(|tx| {
            type ExistingThreadRow = (
                String,
                Option<String>,
                ContextPurpose,
                Option<String>,
                Option<String>,
                i64,
            );
            let existing: Option<ExistingThreadRow> = tx
                .query_row(
                    "SELECT title, document_id, purpose, provider_id, model_id, created_at
                     FROM agent_threads WHERE id = ?1",
                    [&tid],
                    |r| {
                        let p_raw: String = r.get(2)?;
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            ContextPurpose::parse(&p_raw),
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                        ))
                    },
                )
                .optional()?;

            let (final_title, final_doc_id, final_purpose, final_provider, final_model, created_at) =
                match existing {
                    Some((ex_title, ex_doc, ex_purpose, ex_prov, ex_model, ex_created)) => {
                        tx.execute(
                            "UPDATE agent_threads
                             SET fence_fingerprint = ?2,
                                 provider_id = COALESCE(?3, provider_id),
                                 model_id = COALESCE(?4, model_id),
                                 updated_at = ?5
                             WHERE id = ?1",
                            params![tid, fence_fingerprint, provider_id, model_id, asst_ts],
                        )?;
                        (
                            ex_title,
                            ex_doc,
                            ex_purpose,
                            provider_id.map(ToString::to_string).or(ex_prov),
                            model_id.map(ToString::to_string).or(ex_model),
                            ex_created,
                        )
                    }
                    None => {
                        tx.execute(
                            "INSERT INTO agent_threads
                                (id, document_id, title, purpose, fence_fingerprint, provider_id,
                                 model_id, created_at, updated_at)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                            params![
                                tid,
                                document_id,
                                clean_title,
                                purpose.as_str(),
                                fence_fingerprint,
                                provider_id,
                                model_id,
                                now,
                                asst_ts,
                            ],
                        )?;
                        (
                            clean_title,
                            document_id.map(ToString::to_string),
                            purpose,
                            provider_id.map(ToString::to_string),
                            model_id.map(ToString::to_string),
                            now,
                        )
                    }
                };

            tx.execute(
                "INSERT INTO agent_messages
                    (id, thread_id, role, content, citations_json, statements_json, created_at)
                 VALUES (?1, ?2, 'user', ?3, '[]', '[]', ?4)",
                params![user_msg_id, tid, user_question, now],
            )?;
            tx.execute(
                "INSERT INTO agent_messages
                    (id, thread_id, role, content, citations_json, statements_json, created_at)
                 VALUES (?1, ?2, 'assistant', ?3, ?4, ?5, ?6)",
                params![
                    asst_msg_id,
                    tid,
                    assistant_content,
                    citations_json,
                    statements_json,
                    asst_ts,
                ],
            )?;

            let message_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM agent_messages WHERE thread_id = ?1",
                [&tid],
                |r| r.get(0),
            )?;

            let summary = AgentThreadSummary {
                id: tid.clone(),
                document_id: final_doc_id,
                title: final_title,
                purpose: final_purpose,
                fence_fingerprint: fence_fingerprint.to_string(),
                provider_id: final_provider,
                model_id: final_model,
                message_count: message_count.max(0) as u32,
                created_at,
                updated_at: asst_ts,
            };
            let answer = AgentMessageView {
                id: asst_msg_id,
                thread_id: tid,
                role: AgentMessageRole::Assistant,
                content: assistant_content.to_string(),
                citations: flat_citations,
                statements: statements.to_vec(),
                created_at: asst_ts,
            };
            Ok((summary, answer))
        })
    }

    pub fn insert_agent_proposal(
        &self,
        kind: AgentProposalKind,
        payload_json: &str,
        fence_fingerprint: &str,
        scan_scope: ScanScope,
    ) -> LumiResult<AgentProposal> {
        let id = Uuid::now_v7().to_string();
        let now = now_ms();
        let state = AgentProposalState::NeedsConfirmation;
        self.store.with_immediate_tx(|tx| {
            tx.execute(
                "INSERT INTO agent_proposals
                    (id, proposal_kind, payload_json, fence_fingerprint, scan_scope, state,
                     created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                params![
                    id,
                    kind.as_str(),
                    payload_json,
                    fence_fingerprint,
                    scan_scope.as_str(),
                    state.as_str(),
                    now,
                ],
            )?;
            Ok(AgentProposal {
                id,
                proposal_kind: kind,
                payload_json: payload_json.to_string(),
                fence_fingerprint: fence_fingerprint.to_string(),
                scan_scope,
                state,
                created_at: now,
                updated_at: now,
            })
        })
    }

    pub fn list_agent_proposals(
        &self,
        state: Option<AgentProposalState>,
    ) -> LumiResult<Vec<AgentProposal>> {
        self.store.with_connection(|conn| {
            if let Some(st) = state {
                let mut stmt = conn.prepare(
                    "SELECT id, proposal_kind, payload_json, fence_fingerprint, scan_scope,
                            state, created_at, updated_at
                     FROM agent_proposals
                     WHERE state = ?1
                     ORDER BY updated_at DESC, id DESC",
                )?;
                let rows = stmt.query_map([st.as_str()], agent_proposal_from_row)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, proposal_kind, payload_json, fence_fingerprint, scan_scope,
                            state, created_at, updated_at
                     FROM agent_proposals
                     ORDER BY updated_at DESC, id DESC",
                )?;
                let rows = stmt.query_map([], agent_proposal_from_row)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
            }
        })
    }

    pub fn get_agent_proposal(&self, proposal_id: &str) -> LumiResult<Option<AgentProposal>> {
        self.store.with_connection(|conn| {
            conn.query_row(
                "SELECT id, proposal_kind, payload_json, fence_fingerprint, scan_scope,
                        state, created_at, updated_at
                 FROM agent_proposals
                 WHERE id = ?1",
                [proposal_id],
                agent_proposal_from_row,
            )
            .optional()
            .map_err(Into::into)
        })
    }

    pub fn set_agent_proposal_state(
        &self,
        proposal_id: &str,
        state: AgentProposalState,
    ) -> LumiResult<bool> {
        let now = now_ms();
        self.store.with_immediate_tx(|tx| {
            let changed = tx.execute(
                "UPDATE agent_proposals SET state = ?2, updated_at = ?3 WHERE id = ?1",
                params![proposal_id, state.as_str(), now],
            )?;
            Ok(changed > 0)
        })
    }

    // ==================== Knowledge Projections, Clusters, Digests & Export ====================

    pub fn list_knowledge_entities(&self) -> LumiResult<Vec<KnowledgeEntity>> {
        self.store.with_connection(read_knowledge_entities_on_conn)
    }

    pub fn list_knowledge_edges(&self) -> LumiResult<Vec<KnowledgeEdge>> {
        self.store.with_connection(read_knowledge_edges_on_conn)
    }

    pub fn list_synthesis_notes(&self) -> LumiResult<Vec<SynthesisNote>> {
        self.store.with_connection(read_synthesis_notes_on_conn)
    }

    pub fn commit_user_commands(
        &self,
        commands: &[DomainCommand],
    ) -> LumiResult<CommitBatchResponse> {
        self.store.commit_events(EventActor::User, commands)
    }

    pub fn commit_agent_commands(
        &self,
        commands: &[DomainCommand],
    ) -> LumiResult<CommitBatchResponse> {
        self.store.commit_events(EventActor::Agent, commands)
    }

    pub fn save_topic_clusters(
        &self,
        method: &str,
        params_hash: &str,
        corpus_hash: &str,
        entity_count: usize,
        clusters: &[TopicClusterView],
    ) -> LumiResult<()> {
        let run_id = Uuid::now_v7().to_string();
        let now = now_ms();
        self.store.with_immediate_tx(|tx| {
            tx.execute(
                "INSERT INTO cluster_runs
                    (run_id, method, params_hash, corpus_hash, entity_count, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    run_id,
                    method,
                    params_hash,
                    corpus_hash,
                    entity_count as i64,
                    now
                ],
            )?;
            for c in clusters {
                let eids_json = serde_json::to_string(&c.entity_ids)?;
                let cohesion = if c.cohesion.is_finite() {
                    c.cohesion
                } else {
                    0.0
                };
                tx.execute(
                    "INSERT INTO topic_clusters
                        (run_id, cluster_id, label, entity_ids_json, cohesion, size)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        run_id,
                        c.cluster_id,
                        c.label,
                        eids_json,
                        cohesion,
                        c.size as i64
                    ],
                )?;
            }
            Ok(())
        })
    }

    pub fn list_latest_topic_clusters(&self) -> LumiResult<Vec<TopicClusterView>> {
        self.store.with_connection(|conn| {
            let latest_run: Option<String> = conn
                .query_row(
                    "SELECT run_id FROM cluster_runs ORDER BY created_at DESC, run_id DESC LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(run_id) = latest_run else {
                return Ok(Vec::new());
            };
            let mut stmt = conn.prepare(
                "SELECT cluster_id, label, entity_ids_json, cohesion, size
                 FROM topic_clusters
                 WHERE run_id = ?1
                 ORDER BY size DESC, cluster_id ASC",
            )?;
            let rows = stmt.query_map([run_id], |r| {
                let eids_raw: String = r.get(2)?;
                Ok(TopicClusterView {
                    cluster_id: r.get(0)?,
                    label: r.get(1)?,
                    entity_ids: serde_json::from_str(&eids_raw).unwrap_or_default(),
                    cohesion: r.get(3)?,
                    size: r.get::<_, i64>(4)?.max(0) as usize,
                })
            })?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
        })
    }

    pub fn upsert_daily_digest(&self, record: &DailyDigestRecord) -> LumiResult<()> {
        let stmts_json = serde_json::to_string(&record.statements)?;
        self.store.with_immediate_tx(|tx| {
            tx.execute(
                "INSERT INTO daily_digests
                    (id, digest_date, title, markdown, statements_json,
                     unread_stream_count, fenced_book_count, due_vocab_count, generated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(digest_date) DO UPDATE SET
                    id = excluded.id,
                    title = excluded.title,
                    markdown = excluded.markdown,
                    statements_json = excluded.statements_json,
                    unread_stream_count = excluded.unread_stream_count,
                    fenced_book_count = excluded.fenced_book_count,
                    due_vocab_count = excluded.due_vocab_count,
                    generated_at = excluded.generated_at",
                params![
                    record.id,
                    record.digest_date,
                    record.title,
                    record.markdown,
                    stmts_json,
                    record.unread_stream_count as i64,
                    record.fenced_book_count as i64,
                    record.due_vocab_count as i64,
                    record.generated_at,
                ],
            )?;
            Ok(())
        })
    }

    pub fn list_daily_digests(&self, limit: usize) -> LumiResult<Vec<DailyDigestRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let cap = limit.min(100_000) as i64;
        self.store.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, digest_date, title, markdown, statements_json,
                        unread_stream_count, fenced_book_count, due_vocab_count, generated_at
                 FROM daily_digests
                 ORDER BY digest_date DESC, generated_at DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map([cap], daily_digest_from_row)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
        })
    }

    pub fn get_daily_digest_by_date(
        &self,
        digest_date: &str,
    ) -> LumiResult<Option<DailyDigestRecord>> {
        self.store.with_connection(|conn| {
            conn.query_row(
                "SELECT id, digest_date, title, markdown, statements_json,
                        unread_stream_count, fenced_book_count, due_vocab_count, generated_at
                 FROM daily_digests
                 WHERE digest_date = ?1",
                [digest_date],
                daily_digest_from_row,
            )
            .optional()
            .map_err(Into::into)
        })
    }

    pub fn get_export_state_hash(
        &self,
        target_id: &str,
        item_id: &str,
    ) -> LumiResult<Option<String>> {
        self.store.with_connection(|conn| {
            conn.query_row(
                "SELECT content_sha256 FROM export_state WHERE target_id = ?1 AND item_id = ?2",
                params![target_id, item_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
        })
    }

    pub fn upsert_export_state_hash(
        &self,
        target_id: &str,
        item_id: &str,
        rel_path: &str,
        content_sha256: &str,
        user_modified: bool,
    ) -> LumiResult<()> {
        let now = now_ms();
        self.store.with_immediate_tx(|tx| {
            tx.execute(
                "INSERT INTO export_state
                    (target_id, item_id, rel_path, content_sha256, user_modified, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(target_id, item_id) DO UPDATE SET
                    rel_path = excluded.rel_path,
                    content_sha256 = excluded.content_sha256,
                    user_modified = excluded.user_modified,
                    updated_at = excluded.updated_at",
                params![
                    target_id,
                    item_id,
                    rel_path,
                    content_sha256,
                    i64::from(user_modified),
                    now,
                ],
            )?;
            Ok(())
        })
    }

    // ==================== Plugin Manifests, Grants & Audit ====================

    pub fn list_plugin_records(&self) -> LumiResult<Vec<PluginRecord>> {
        let now = now_ms();
        self.store.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT m.plugin_id, m.manifest_json, m.manifest_sha256, m.enabled,
                        COALESCE(g.capabilities_json, '[]'), COALESCE(g.enabled, 0), g.expires_at,
                        m.installed_at, m.updated_at
                 FROM plugin_manifests m
                 LEFT JOIN plugin_grants g ON g.plugin_id = m.plugin_id
                 ORDER BY m.plugin_id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)? != 0,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)? != 0,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, i64>(8)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (pid, m_json, m_sha, m_en, g_json, g_en, g_exp, installed_at, updated_at) =
                    row?;
                let Ok(manifest) = serde_json::from_str::<PluginManifestV1>(&m_json) else {
                    continue;
                };
                let grant_active = g_en && g_exp.is_none_or(|e| e > now);
                let granted_capabilities = if grant_active {
                    serde_json::from_str(&g_json).unwrap_or_default()
                } else {
                    Vec::new()
                };
                out.push(PluginRecord {
                    plugin_id: pid,
                    manifest,
                    manifest_sha256: m_sha,
                    enabled: m_en && g_en,
                    granted_capabilities,
                    installed_at,
                    updated_at,
                });
            }
            Ok(out)
        })
    }

    pub fn get_plugin_record(&self, plugin_id: &str) -> LumiResult<Option<PluginRecord>> {
        let now = now_ms();
        self.store
            .with_connection(|conn| read_plugin_record_on_conn(conn, plugin_id, now))
    }

    pub fn upsert_plugin_manifest(
        &self,
        manifest: &PluginManifestV1,
        manifest_sha256: &str,
    ) -> LumiResult<PluginRecord> {
        let now = now_ms();
        let manifest_json = serde_json::to_string(manifest)?;
        self.store.with_immediate_tx(|tx| {
            let prev_sha: Option<String> = tx
                .query_row(
                    "SELECT manifest_sha256 FROM plugin_manifests WHERE plugin_id = ?1",
                    [&manifest.id],
                    |r| r.get(0),
                )
                .optional()?;
            let sha_changed = prev_sha.as_deref() != Some(manifest_sha256);

            if sha_changed {
                // Zero-privilege default on initial install or manifest hash change.
                tx.execute(
                    "INSERT INTO plugin_manifests
                        (plugin_id, manifest_json, manifest_sha256, enabled, installed_at, updated_at)
                     VALUES (?1, ?2, ?3, 0, ?4, ?4)
                     ON CONFLICT(plugin_id) DO UPDATE SET
                        manifest_json = excluded.manifest_json,
                        manifest_sha256 = excluded.manifest_sha256,
                        enabled = 0,
                        updated_at = excluded.updated_at",
                    params![manifest.id, manifest_json, manifest_sha256, now],
                )?;
                tx.execute(
                    "INSERT INTO plugin_grants
                        (plugin_id, capabilities_json, enabled, expires_at, updated_at)
                     VALUES (?1, '[]', 0, NULL, ?2)
                     ON CONFLICT(plugin_id) DO UPDATE SET
                        capabilities_json = '[]',
                        enabled = 0,
                        expires_at = NULL,
                        updated_at = excluded.updated_at",
                    params![manifest.id, now],
                )?;
            } else {
                tx.execute(
                    "UPDATE plugin_manifests
                     SET manifest_json = ?2, updated_at = ?3
                     WHERE plugin_id = ?1",
                    params![manifest.id, manifest_json, now],
                )?;
            }

            read_plugin_record_on_conn(tx, &manifest.id, now)?.ok_or_else(|| {
                LumiError::new(ErrorCode::StorageError, "Failed to read stored plugin record")
            })
        })
    }

    pub fn delete_plugin_record(&self, plugin_id: &str) -> LumiResult<bool> {
        self.store.with_immediate_tx(|tx| {
            tx.execute(
                "DELETE FROM plugin_grants WHERE plugin_id = ?1",
                [plugin_id],
            )?;
            let changed = tx.execute(
                "DELETE FROM plugin_manifests WHERE plugin_id = ?1",
                [plugin_id],
            )?;
            Ok(changed > 0)
        })
    }

    pub fn set_plugin_grants(
        &self,
        plugin_id: &str,
        capabilities: &[Capability],
        enabled: bool,
        expires_at: Option<i64>,
    ) -> LumiResult<PluginRecord> {
        let now = now_ms();
        let caps_json = serde_json::to_string(capabilities)?;
        self.store.with_immediate_tx(|tx| {
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM plugin_manifests WHERE plugin_id = ?1",
                    [plugin_id],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Err(LumiError::new(ErrorCode::NotFound, "Plugin not found"));
            }
            tx.execute(
                "INSERT INTO plugin_grants
                    (plugin_id, capabilities_json, enabled, expires_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(plugin_id) DO UPDATE SET
                    capabilities_json = excluded.capabilities_json,
                    enabled = excluded.enabled,
                    expires_at = excluded.expires_at,
                    updated_at = excluded.updated_at",
                params![plugin_id, caps_json, i64::from(enabled), expires_at, now],
            )?;
            tx.execute(
                "UPDATE plugin_manifests SET enabled = ?2, updated_at = ?3 WHERE plugin_id = ?1",
                params![plugin_id, i64::from(enabled), now],
            )?;
            read_plugin_record_on_conn(tx, plugin_id, now)?.ok_or_else(|| {
                LumiError::new(ErrorCode::StorageError, "Failed to reload plugin record")
            })
        })
    }

    pub fn load_plugin_active_grants(
        &self,
        plugin_id: &str,
        now_ms: i64,
    ) -> LumiResult<Vec<Capability>> {
        self.store.with_connection(|conn| {
            let row: Option<(i64, String, i64, Option<i64>)> = conn
                .query_row(
                    "SELECT m.enabled, COALESCE(g.capabilities_json, '[]'),
                            COALESCE(g.enabled, 0), g.expires_at
                     FROM plugin_manifests m
                     LEFT JOIN plugin_grants g ON g.plugin_id = m.plugin_id
                     WHERE m.plugin_id = ?1",
                    [plugin_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((m_en, g_json, g_en, g_exp)) = row else {
                return Ok(Vec::new());
            };
            if m_en == 0 || g_en == 0 || g_exp.is_some_and(|exp| exp <= now_ms) {
                return Ok(Vec::new());
            }
            Ok(serde_json::from_str(&g_json).unwrap_or_default())
        })
    }

    pub fn count_plugin_capability_calls_since(
        &self,
        plugin_id: &str,
        capability_kind: &str,
        since_ms: i64,
    ) -> LumiResult<u32> {
        self.store.with_connection(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM plugin_capability_audit
                 WHERE plugin_id = ?1
                   AND capability = ?2
                   AND decision = 'allow'
                   AND created_at >= ?3",
                params![plugin_id, capability_kind, since_ms],
                |r| r.get(0),
            )?;
            Ok(count.max(0).min(i64::from(u32::MAX)) as u32)
        })
    }

    pub fn append_plugin_audit(
        &self,
        plugin_id: &str,
        capability: &str,
        decision: PluginAuditDecision,
        reason: &str,
        payload_sha256: Option<&str>,
    ) -> LumiResult<PluginCapabilityAuditEntry> {
        let id = Uuid::now_v7().to_string();
        let now = now_ms();
        let clean_reason: String = reason.chars().take(400).collect();
        self.store.with_immediate_tx(|tx| {
            tx.execute(
                "INSERT INTO plugin_capability_audit
                    (id, plugin_id, capability, decision, reason, payload_sha256, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    id,
                    plugin_id,
                    capability,
                    decision.as_str(),
                    clean_reason,
                    payload_sha256,
                    now,
                ],
            )?;
            let total: i64 = tx.query_row(
                "SELECT COUNT(*) FROM plugin_capability_audit WHERE plugin_id = ?1",
                [plugin_id],
                |r| r.get(0),
            )?;
            if total > MAX_PLUGIN_AUDIT_PER_PLUGIN {
                tx.execute(
                    "DELETE FROM plugin_capability_audit
                     WHERE plugin_id = ?1
                       AND id NOT IN (
                           SELECT id FROM plugin_capability_audit
                           WHERE plugin_id = ?1
                           ORDER BY created_at DESC, id DESC
                           LIMIT ?2
                       )",
                    params![plugin_id, MAX_PLUGIN_AUDIT_PER_PLUGIN],
                )?;
            }
            Ok(PluginCapabilityAuditEntry {
                id,
                plugin_id: plugin_id.to_string(),
                capability: capability.to_string(),
                decision,
                reason: clean_reason,
                payload_sha256: payload_sha256.map(ToString::to_string),
                created_at: now,
            })
        })
    }

    pub fn list_plugin_audit(
        &self,
        plugin_id: Option<&str>,
        limit: usize,
    ) -> LumiResult<Vec<PluginCapabilityAuditEntry>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let cap = limit.min(5_000) as i64;
        self.store.with_connection(|conn| {
            let map_row = |r: &Row<'_>| -> rusqlite::Result<PluginCapabilityAuditEntry> {
                let dec_raw: String = r.get(3)?;
                Ok(PluginCapabilityAuditEntry {
                    id: r.get(0)?,
                    plugin_id: r.get(1)?,
                    capability: r.get(2)?,
                    decision: PluginAuditDecision::parse(&dec_raw),
                    reason: r.get(4)?,
                    payload_sha256: r.get(5)?,
                    created_at: r.get(6)?,
                })
            };
            if let Some(pid) = plugin_id.map(str::trim).filter(|s| !s.is_empty()) {
                let mut stmt = conn.prepare(
                    "SELECT id, plugin_id, capability, decision, reason, payload_sha256, created_at
                     FROM plugin_capability_audit
                     WHERE plugin_id = ?1
                     ORDER BY created_at DESC, id DESC
                     LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![pid, cap], map_row)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, plugin_id, capability, decision, reason, payload_sha256, created_at
                     FROM plugin_capability_audit
                     ORDER BY created_at DESC, id DESC
                     LIMIT ?1",
                )?;
                let rows = stmt.query_map([cap], map_row)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
            }
        })
    }

    // ==================== Synchronous Retrieval Index Materialization ====================

    fn ensure_document_index_fresh(&self, document_id: &str) -> LumiResult<()> {
        let is_fresh = self.store.with_connection(|conn| {
            let Some((expected_rev, expected_digest)) =
                compute_document_index_signature_on_conn(conn, document_id)?
            else {
                return Ok(true); // Missing document handled by caller as NotFound.
            };
            let current: Option<(String, String, u32)> = conn
                .query_row(
                    "SELECT revision_id, chapters_digest, index_algo_version
                     FROM retrieval_index_state
                     WHERE document_id = ?1",
                    [document_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            Ok(current.is_some_and(|(r, d, v)| {
                r == expected_rev && d == expected_digest && v == INDEX_ALGO_VERSION
            }))
        })?;

        if is_fresh {
            return Ok(());
        }

        self.store
            .with_immediate_tx(|tx| ensure_document_index_fresh_in_tx(tx, document_id))
    }
}

// ==================== Internal Indexing & DOM Offset Helpers ====================

struct IndexChapterInput {
    chapter_index: u32,
    title: String,
    content_html: String,
    plain_text: String,
    is_nonlinear: bool,
    source_href: Option<String>,
    coords: DocumentCoordinates,
}

fn compute_document_index_signature_on_conn(
    conn: &Connection,
    document_id: &str,
) -> LumiResult<Option<(String, String)>> {
    let doc_row: Option<(String, String, String, String)> = conn
        .query_row(
            "SELECT kind, title, content_html, plain_text FROM documents WHERE id = ?1",
            [document_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((kind_str, doc_title, doc_html, doc_plain)) = doc_row else {
        return Ok(None);
    };
    let kind = DocumentKind::parse(&kind_str);

    if kind == DocumentKind::LibraryItem {
        let meta_rev: Option<String> = conn
            .query_row(
                "SELECT revision_id FROM library_document_meta WHERE document_id = ?1",
                [document_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(rev) = meta_rev {
            let mut hasher = Sha256::new();
            hasher.update(b"lumi:idx:multi:v1:");
            hasher.update(rev.as_bytes());
            let mut stmt = conn.prepare(
                "SELECT chapter_index, is_nonlinear, content_sha256, title, length(content_html), content_html, COALESCE(source_href, '')
                 FROM document_chapters
                 WHERE document_id = ?1 AND revision_id = ?2
                 ORDER BY chapter_index ASC",
            )?;
            let rows = stmt.query_map(params![document_id, rev], |r| {
                Ok((
                    r.get::<_, u32>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })?;
            for row in rows {
                let (idx, nl, sha, title, html_len, html, href) = row?;
                hasher.update(b"|");
                hasher.update(idx.to_be_bytes());
                hasher.update(nl.to_be_bytes());
                hasher.update(sha.as_bytes());
                hasher.update(b":");
                hasher.update(title.as_bytes());
                hasher.update(b":");
                hasher.update(html_len.to_be_bytes());
                hasher.update(Sha256::digest(html.as_bytes()));
                hasher.update(href.as_bytes());
            }
            return Ok(Some((rev, hex::encode(hasher.finalize()))));
        }
    }

    let prefix = if kind == DocumentKind::LibraryItem {
        "promoted"
    } else {
        "stream"
    };
    let rev = format!("{prefix}:{}", chapter_content_sha256(&doc_plain));
    let mut hasher = Sha256::new();
    hasher.update(b"lumi:idx:single:v1:");
    hasher.update(rev.as_bytes());
    hasher.update(b"|");
    hasher.update(doc_title.as_bytes());
    hasher.update(b"|");
    hasher.update(Sha256::digest(doc_html.as_bytes()));
    Ok(Some((rev, hex::encode(hasher.finalize()))))
}

fn ensure_document_index_fresh_in_tx(conn: &Connection, document_id: &str) -> LumiResult<()> {
    let Some((rev_id, digest)) = compute_document_index_signature_on_conn(conn, document_id)?
    else {
        return Ok(());
    };
    let current: Option<(String, String, u32)> = conn
        .query_row(
            "SELECT revision_id, chapters_digest, index_algo_version
             FROM retrieval_index_state
             WHERE document_id = ?1",
            [document_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if current.is_some_and(|(r, d, v)| r == rev_id && d == digest && v == INDEX_ALGO_VERSION) {
        return Ok(());
    }

    conn.execute(
        "DELETE FROM spans_fts WHERE document_id = ?1",
        [document_id],
    )?;
    conn.execute(
        "DELETE FROM retrieval_spans WHERE document_id = ?1",
        [document_id],
    )?;
    conn.execute(
        "DELETE FROM chapter_anchor_refs WHERE document_id = ?1",
        [document_id],
    )?;
    conn.execute(
        "DELETE FROM chapter_fragment_offsets WHERE document_id = ?1",
        [document_id],
    )?;

    let doc_row: Option<(String, String, String, String)> = conn
        .query_row(
            "SELECT kind, title, content_html, plain_text FROM documents WHERE id = ?1",
            [document_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((kind_str, doc_title, doc_html, doc_plain)) = doc_row else {
        return Ok(());
    };
    let kind = DocumentKind::parse(&kind_str);
    let has_meta = kind == DocumentKind::LibraryItem
        && conn
            .query_row(
                "SELECT 1 FROM library_document_meta WHERE document_id = ?1 AND revision_id = ?2",
                params![document_id, rev_id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .is_some();

    let mut chapters: Vec<IndexChapterInput> = Vec::new();
    if has_meta {
        let mut stmt = conn.prepare(
            "SELECT chapter_index, title, content_html, plain_text, is_nonlinear, source_href
             FROM document_chapters
             WHERE document_id = ?1 AND revision_id = ?2
             ORDER BY chapter_index ASC",
        )?;
        let rows = stmt.query_map(params![document_id, rev_id], |r| {
            Ok((
                r.get::<_, u32>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)? != 0,
                r.get::<_, Option<String>>(5)?,
            ))
        })?;
        for row in rows {
            let (ch_idx, title, content_html, plain_text, is_nonlinear, source_href) = row?;
            let coords = read_chapter_coords_on_conn(conn, document_id, ch_idx)?
                .unwrap_or_else(|| build_coordinates(ch_idx, &plain_text));
            chapters.push(IndexChapterInput {
                chapter_index: ch_idx,
                title,
                content_html,
                plain_text,
                is_nonlinear,
                source_href,
                coords,
            });
        }
    } else {
        let coords = read_chapter_coords_on_conn(conn, document_id, 0)?
            .unwrap_or_else(|| build_coordinates(0, &doc_plain));
        chapters.push(IndexChapterInput {
            chapter_index: 0,
            title: doc_title,
            content_html: doc_html,
            plain_text: doc_plain,
            is_nonlinear: false,
            source_href: None,
            coords,
        });
    }

    let nonlinear_chapters: HashSet<u32> = chapters
        .iter()
        .filter(|c| c.is_nonlinear)
        .map(|c| c.chapter_index)
        .collect();
    let mut href_to_chapter: HashMap<String, u32> = HashMap::new();
    for ch in &chapters {
        if let Some(ref href) = ch.source_href {
            let norm = normalize_rel_href(href);
            if !norm.is_empty() {
                href_to_chapter.insert(norm.clone(), ch.chapter_index);
                if let Some(base) = norm.rsplit('/').next() {
                    href_to_chapter
                        .entry(base.to_string())
                        .or_insert(ch.chapter_index);
                }
            }
        }
    }

    let mut ins_span = conn.prepare(
        "INSERT INTO retrieval_spans
            (span_id, document_id, revision_id, chapter_index, is_nonlinear, granularity,
             block_index, sentence_index, char_start, char_end, chapter_title, text)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )?;
    let mut ins_fts = conn.prepare(
        "INSERT INTO spans_fts (span_id, document_id, revision_id, text)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    let mut ins_ref = conn.prepare(
        "INSERT OR IGNORE INTO chapter_anchor_refs
            (document_id, revision_id, anchor_chapter_index, anchor_char_offset, footnote_chapter_index)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    let mut ins_frag = conn.prepare(
        "INSERT OR IGNORE INTO chapter_fragment_offsets
            (document_id, revision_id, chapter_index, fragment_id, char_offset)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;

    for ch in &chapters {
        let chars: Vec<char> = ch.plain_text.chars().collect();
        let len = chars.len();
        let ch_title_opt = (!ch.title.trim().is_empty()).then_some(ch.title.as_str());
        let is_nl_i64 = i64::from(ch.is_nonlinear);

        if len > 0 {
            let block_count = ch.coords.block_offsets.len();
            for b in 0..block_count {
                let b_start = (ch.coords.block_offsets[b] as usize).min(len);
                let b_raw_end = ch
                    .coords
                    .block_offsets
                    .get(b + 1)
                    .map_or(len, |&v| (v as usize).min(len));
                if b_start >= b_raw_end {
                    continue;
                }
                let first_s = ch
                    .coords
                    .sentence_offsets
                    .partition_point(|&off| (off as usize) < b_start);
                let end_s = ch
                    .coords
                    .sentence_offsets
                    .partition_point(|&off| (off as usize) < b_raw_end);

                // Block span (strictly exclusive right-trimmed `char_end`)
                let mut b_end = b_raw_end;
                while b_end > b_start && chars[b_end - 1].is_whitespace() {
                    b_end -= 1;
                }
                if b_end > b_start {
                    let b_text: String = chars[b_start..b_end].iter().collect();
                    let span_id = format!("{document_id}:{rev_id}:{}:b:{b}", ch.chapter_index);
                    ins_span.execute(params![
                        span_id,
                        document_id,
                        rev_id,
                        ch.chapter_index,
                        is_nl_i64,
                        "block",
                        b as u32,
                        first_s as u32,
                        b_start as u32,
                        b_end as u32,
                        ch_title_opt,
                        b_text,
                    ])?;
                    ins_fts.execute(params![span_id, document_id, rev_id, b_text])?;
                }

                // Sentence spans (strictly exclusive right-trimmed `char_end`)
                for s in first_s..end_s {
                    let s_start = (ch.coords.sentence_offsets[s] as usize).min(b_raw_end);
                    let s_raw_end = ch
                        .coords
                        .sentence_offsets
                        .get(s + 1)
                        .map_or(b_raw_end, |&v| (v as usize).min(b_raw_end));
                    let mut s_end = s_raw_end;
                    while s_end > s_start && chars[s_end - 1].is_whitespace() {
                        s_end -= 1;
                    }
                    if s_end > s_start {
                        let s_text: String = chars[s_start..s_end].iter().collect();
                        let span_id =
                            format!("{document_id}:{rev_id}:{}:s:{b}:{s}", ch.chapter_index);
                        ins_span.execute(params![
                            span_id,
                            document_id,
                            rev_id,
                            ch.chapter_index,
                            is_nl_i64,
                            "sentence",
                            b as u32,
                            s as u32,
                            s_start as u32,
                            s_end as u32,
                            ch_title_opt,
                            s_text,
                        ])?;
                        ins_fts.execute(params![span_id, document_id, rev_id, s_text])?;
                    }
                }
            }
        }

        // Extract `chapter_fragment_offsets` & 1-hop linear -> nonlinear `chapter_anchor_refs`
        // using the exact same iterative DOM block-flush Unicode code-point counter as `library.rs`.
        if !ch.content_html.trim().is_empty() {
            let (fragments, refs) = extract_html_fragments_and_refs(
                &ch.content_html,
                len as u32,
                ch.source_href.as_deref(),
                &href_to_chapter,
                if ch.is_nonlinear {
                    None
                } else {
                    Some(&nonlinear_chapters)
                },
            );
            for (frag_id, off) in fragments {
                ins_frag.execute(params![document_id, rev_id, ch.chapter_index, frag_id, off])?;
            }
            if !ch.is_nonlinear {
                for (off, target_fn_ch) in refs {
                    ins_ref.execute(params![
                        document_id,
                        rev_id,
                        ch.chapter_index,
                        off,
                        target_fn_ch,
                    ])?;
                }
            }
        }
    }

    drop(ins_span);
    drop(ins_fts);
    drop(ins_ref);
    drop(ins_frag);

    let now = now_ms();
    conn.execute(
        "INSERT INTO retrieval_index_state
            (document_id, revision_id, chapters_digest, index_algo_version, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(document_id) DO UPDATE SET
            revision_id = excluded.revision_id,
            chapters_digest = excluded.chapters_digest,
            index_algo_version = excluded.index_algo_version,
            updated_at = excluded.updated_at",
        params![document_id, rev_id, digest, INDEX_ALGO_VERSION, now],
    )?;
    Ok(())
}

enum WalkOp<'a> {
    Text(&'a str),
    Enter(ElementRef<'a>),
    Exit {
        is_block: bool,
        append_cell_space: bool,
    },
}

/// Walks chapter HTML identically to `library.rs::sanitize_book_chapter_html` (same block tag set,
/// `<br>`/`<hr>` flush, `td`/`th`/`dt` cell space, `normalize_plain_text` block flushing, and
/// Unicode scalar value offsets joined by `"\n\n"`), recording `(fragment_id, char_offset)` and
/// 1-hop `(anchor_char_offset, nonlinear_chapter_index)`.
type HtmlFragmentsAndRefs = (Vec<(String, u32)>, Vec<(u32, u32)>);

fn extract_html_fragments_and_refs(
    html: &str,
    plain_char_count: u32,
    current_href: Option<&str>,
    href_to_chapter: &HashMap<String, u32>,
    nonlinear_targets: Option<&HashSet<u32>>,
) -> HtmlFragmentsAndRefs {
    let looks_like_doc = contains_ascii_ci(html.as_bytes(), b"<body")
        || contains_ascii_ci(html.as_bytes(), b"<html");
    let parsed = if looks_like_doc {
        Html::parse_document(html)
    } else {
        Html::parse_fragment(html)
    };
    let root = if looks_like_doc {
        Selector::parse("body")
            .ok()
            .and_then(|sel| parsed.select(&sel).next())
            .unwrap_or_else(|| parsed.root_element())
    } else {
        parsed.root_element()
    };

    let mut stack: Vec<WalkOp<'_>> = Vec::new();
    push_walk_children(&mut stack, root);

    let mut committed_chars: u32 = 0;
    let mut has_committed_block = false;
    let mut inline_acc = String::new();
    let mut seen_frags: HashSet<String> = HashSet::new();
    let mut fragments: Vec<(String, u32)> = Vec::new();
    let mut refs: Vec<(u32, u32)> = Vec::new();
    let mut visited = 0usize;

    let flush_block = |acc: &mut String, committed: &mut u32, has_block: &mut bool| {
        let norm = normalize_plain_text(acc);
        acc.clear();
        if !norm.is_empty() {
            for part in norm.split("\n\n") {
                let trimmed = part.trim();
                if !trimmed.is_empty() {
                    if *has_block {
                        *committed = committed.saturating_add(2);
                    }
                    *committed = committed.saturating_add(trimmed.chars().count() as u32);
                    *has_block = true;
                }
            }
        }
    };

    let current_offset = |acc: &str, committed: u32, has_block: bool| -> u32 {
        let pending = normalize_plain_text(acc);
        let raw = if pending.is_empty() {
            if has_block {
                committed.saturating_add(2)
            } else {
                0
            }
        } else {
            let base = if has_block {
                committed.saturating_add(2)
            } else {
                0
            };
            let trailing_space = u32::from(
                acc.chars()
                    .last()
                    .is_some_and(|c| c.is_whitespace() || c == '\u{00A0}'),
            );
            base.saturating_add(pending.chars().count() as u32)
                .saturating_add(trailing_space)
        };
        raw.min(plain_char_count)
    };

    while let Some(op) = stack.pop() {
        visited += 1;
        if visited > MAX_DOM_NODES {
            break;
        }
        match op {
            WalkOp::Text(raw) => inline_acc.push_str(raw),
            WalkOp::Exit {
                is_block,
                append_cell_space,
            } => {
                if append_cell_space && !inline_acc.ends_with(char::is_whitespace) {
                    inline_acc.push(' ');
                }
                if is_block {
                    flush_block(
                        &mut inline_acc,
                        &mut committed_chars,
                        &mut has_committed_block,
                    );
                }
            }
            WalkOp::Enter(el) => {
                let val = el.value();
                let tag = val.name();
                if FORBIDDEN_HTML_TAGS.contains(&tag) {
                    continue;
                }
                if matches!(tag, "br" | "hr") {
                    flush_block(
                        &mut inline_acc,
                        &mut committed_chars,
                        &mut has_committed_block,
                    );
                    continue;
                }
                if tag == "img" {
                    continue;
                }

                let is_block = is_book_block_tag(tag);
                if is_block {
                    flush_block(
                        &mut inline_acc,
                        &mut committed_chars,
                        &mut has_committed_block,
                    );
                }

                let off = current_offset(&inline_acc, committed_chars, has_committed_block);

                if let Some(raw_id) =
                    val.attr("id")
                        .or_else(|| if tag == "a" { val.attr("name") } else { None })
                {
                    let trimmed = raw_id.trim();
                    if !trimmed.is_empty()
                        && trimmed.len() <= MAX_ANCHOR_ID_LEN
                        && seen_frags.insert(trimmed.to_string())
                    {
                        fragments.push((trimmed.to_string(), off));
                    }
                }

                if tag == "a" {
                    if let Some(nl_set) = nonlinear_targets {
                        if let Some(target_ch) =
                            resolve_link_target_chapter(val, current_href, href_to_chapter)
                        {
                            if nl_set.contains(&target_ch) {
                                refs.push((off, target_ch));
                            }
                        }
                    }
                }

                stack.push(WalkOp::Exit {
                    is_block,
                    append_cell_space: matches!(tag, "td" | "th" | "dt"),
                });
                push_walk_children(&mut stack, el);
            }
        }
    }

    (fragments, refs)
}

fn push_walk_children<'a>(stack: &mut Vec<WalkOp<'a>>, parent: ElementRef<'a>) {
    let start = stack.len();
    for child in parent.children() {
        if let Node::Text(text) = child.value() {
            stack.push(WalkOp::Text(text.as_ref()));
        } else if let Some(el) = ElementRef::wrap(child) {
            stack.push(WalkOp::Enter(el));
        }
    }
    stack[start..].reverse();
}

fn resolve_link_target_chapter(
    val: &scraper::node::Element,
    current_href: Option<&str>,
    href_to_chapter: &HashMap<String, u32>,
) -> Option<u32> {
    if let Some(raw_ch) = val.attr("data-lumi-chapter") {
        if let Ok(idx) = raw_ch.trim().parse::<u32>() {
            return Some(idx);
        }
    }
    let raw_href = val.attr("href")?.trim();
    if raw_href.is_empty() {
        return None;
    }
    if let Some(rest) = raw_href.strip_prefix("#lumi-ch-") {
        if let Ok(idx) = rest.parse::<u32>() {
            return Some(idx);
        }
    }
    if raw_href.starts_with('#') || raw_href.starts_with('/') {
        return None;
    }
    let lower = raw_href.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("javascript:")
        || lower.starts_with("data:")
    {
        return None;
    }
    let path_part = raw_href.split('#').next()?.trim();
    if path_part.is_empty() {
        return None;
    }
    if let Some(resolved) = resolve_rel_path(current_href, path_part) {
        if let Some(&idx) = href_to_chapter.get(&resolved) {
            return Some(idx);
        }
    }
    let norm = normalize_rel_href(path_part);
    if let Some(&idx) = href_to_chapter.get(&norm) {
        return Some(idx);
    }
    norm.rsplit('/')
        .next()
        .and_then(|base| href_to_chapter.get(base).copied())
}

fn normalize_rel_href(raw: &str) -> String {
    raw.split('#')
        .next()
        .unwrap_or("")
        .trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

fn resolve_rel_path(base_href: Option<&str>, target: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    if let Some(base) = base_href {
        let b_norm = base.split('#').next().unwrap_or("").trim();
        let mut segs: Vec<&str> = b_norm.split('/').filter(|s| !s.is_empty()).collect();
        let _ = segs.pop(); // drop current filename
        parts.extend(segs);
    }
    for seg in target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn is_book_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "section"
            | "article"
            | "main"
            | "aside"
            | "header"
            | "footer"
            | "nav"
            | "blockquote"
            | "pre"
            | "ul"
            | "ol"
            | "li"
            | "dl"
            | "dt"
            | "dd"
            | "table"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "figure"
            | "figcaption"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
    )
}

fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    haystack.windows(needle_lower.len()).any(|w| {
        w.iter()
            .zip(needle_lower.iter())
            .all(|(h, n)| h.to_ascii_lowercase() == *n)
    })
}

// ==================== Internal Query & Validation Helpers ====================

type FenceSettingsRow = (String, String, Option<u32>, Option<u32>, Option<u32>, i64);

fn read_fence_settings_on_conn(conn: &Connection) -> LumiResult<FenceSettings> {
    let row: Option<FenceSettingsRow> = conn
        .query_row(
            "SELECT strictness, anchor_policy, pinned_chapter, pinned_block, pinned_sentence, updated_at
             FROM fence_settings WHERE singleton_id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    Ok(match row {
        Some((s, p, pc, pb, ps, u)) => FenceSettings {
            strictness: FenceStrictness::parse(&s),
            anchor_policy: FenceAnchorPolicy::parse(&p),
            pinned_chapter: pc,
            pinned_block: pb,
            pinned_sentence: ps,
            updated_at: u,
        },
        None => FenceSettings {
            strictness: FenceStrictness::Sentence,
            anchor_policy: FenceAnchorPolicy::FollowCursor,
            pinned_chapter: None,
            pinned_block: None,
            pinned_sentence: None,
            updated_at: 0,
        },
    })
}

fn read_chapter_coords_on_conn(
    conn: &Connection,
    document_id: &str,
    chapter_index: u32,
) -> LumiResult<Option<DocumentCoordinates>> {
    conn.query_row(
        "SELECT block_offsets_json, sentence_offsets_json
         FROM document_coordinates
         WHERE document_id = ?1 AND chapter_index = ?2",
        params![document_id, chapter_index],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    )
    .optional()?
    .map(|(b_json, s_json)| -> LumiResult<DocumentCoordinates> {
        Ok(DocumentCoordinates {
            chapter_index,
            block_offsets: serde_json::from_str(&b_json)?,
            sentence_offsets: serde_json::from_str(&s_json)?,
        })
    })
    .transpose()
}

fn load_watermark_on_conn(
    conn: &Connection,
    document_id: &str,
    revision_id: &str,
) -> LumiResult<Option<ReadingCursor>> {
    conn.query_row(
        "SELECT chapter_index, block_index, sentence_index
         FROM fence_watermarks
         WHERE document_id = ?1 AND revision_id = ?2",
        params![document_id, revision_id],
        |r| {
            Ok(ReadingCursor {
                chapter_index: r.get(0)?,
                block_index: r.get(1)?,
                sentence_index: r.get(2)?,
                scroll_ratio: 0.0,
                media_position_ms: None,
                revision_id: Some(revision_id.to_string()),
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

fn validate_multichapter_cursor_on_conn(
    conn: &Connection,
    document_id: &str,
    meta_rev: &str,
    linear_chapters: u32,
    cursor: &ReadingCursor,
    strictness: FenceStrictness,
) -> Result<u32, AnchorState> {
    if cursor.chapter_index >= linear_chapters {
        return Err(AnchorState::InvalidCursor);
    }
    let ch_row: Option<(String, i64, u32, String)> = conn
        .query_row(
            "SELECT revision_id, is_nonlinear, char_count, plain_text
             FROM document_chapters
             WHERE document_id = ?1 AND chapter_index = ?2",
            params![document_id, cursor.chapter_index],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(|_| AnchorState::InvalidCursor)?;
    let Some((ch_rev, is_nl, stored_char_count, ch_plain)) = ch_row else {
        return Err(AnchorState::InvalidCursor);
    };
    if ch_rev != meta_rev || is_nl != 0 {
        return Err(AnchorState::InvalidCursor);
    }
    let actual_chars = ch_plain.chars().count() as u32;
    let char_count = if stored_char_count == actual_chars {
        stored_char_count
    } else {
        actual_chars
    };
    let coords = read_chapter_coords_on_conn(conn, document_id, cursor.chapter_index)
        .map_err(|_| AnchorState::InvalidCursor)?
        .unwrap_or_else(|| build_coordinates(cursor.chapter_index, &ch_plain));
    chapter_visible_prefix(&coords, char_count, cursor, strictness)
}

#[allow(clippy::too_many_arguments)]
fn apply_single_chapter_policy(
    conn: &Connection,
    document_id: &str,
    revision_id: &str,
    coords: &DocumentCoordinates,
    char_count: u32,
    stored: &ReadingCursor,
    stored_phi: u32,
    settings: &FenceSettings,
    watermark_update: &mut Option<WatermarkUpdate>,
) -> LumiResult<Option<ReadingCursor>> {
    match settings.anchor_policy {
        FenceAnchorPolicy::FollowCursor => Ok(Some(stored.clone())),
        FenceAnchorPolicy::SessionHighWaterMark => {
            let existing = load_watermark_on_conn(conn, document_id, revision_id)?;
            match existing {
                Some(wm)
                    if wm.chapter_index == 0
                        && cursor_tuple(&wm) > cursor_tuple(stored)
                        && chapter_visible_prefix(coords, char_count, &wm, settings.strictness)
                            .is_ok() =>
                {
                    Ok(Some(wm))
                }
                _ => {
                    *watermark_update = Some((
                        document_id.to_string(),
                        revision_id.to_string(),
                        0,
                        stored.block_index,
                        stored.sentence_index,
                        stored_phi,
                    ));
                    Ok(Some(stored.clone()))
                }
            }
        }
        FenceAnchorPolicy::PinnedCursor => {
            if let Some(pc) = settings.pinned_chapter {
                if pc != 0 {
                    return Ok(None);
                }
                let pinned = ReadingCursor {
                    chapter_index: 0,
                    block_index: settings.pinned_block.unwrap_or(0),
                    sentence_index: settings.pinned_sentence.unwrap_or(0),
                    scroll_ratio: 0.0,
                    media_position_ms: None,
                    revision_id: Some(revision_id.to_string()),
                };
                if chapter_visible_prefix(coords, char_count, &pinned, settings.strictness).is_err()
                {
                    return Ok(None);
                }
                Ok(Some(min_cursor(stored, &pinned)))
            } else {
                Ok(Some(stored.clone()))
            }
        }
    }
}

fn cursor_tuple(c: &ReadingCursor) -> (u32, u32, u32) {
    (c.chapter_index, c.block_index, c.sentence_index)
}

fn min_cursor(a: &ReadingCursor, b: &ReadingCursor) -> ReadingCursor {
    if cursor_tuple(a) <= cursor_tuple(b) {
        a.clone()
    } else {
        b.clone()
    }
}

fn load_ref_footnote_chapters_on_conn(
    conn: &Connection,
    document_id: &str,
    revision_id: &str,
    cursor_chapter: u32,
    cursor_char_limit: u32,
) -> LumiResult<Vec<u32>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT footnote_chapter_index
         FROM chapter_anchor_refs
         WHERE document_id = ?1
           AND revision_id = ?2
           AND (
               anchor_chapter_index < ?3
               OR (anchor_chapter_index = ?3 AND ?4 > 0 AND anchor_char_offset < ?4)
           )
         ORDER BY footnote_chapter_index ASC",
    )?;
    let rows = stmt.query_map(
        params![document_id, revision_id, cursor_chapter, cursor_char_limit],
        |r| r.get::<_, u32>(0),
    )?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

fn compute_fence_manifest_on_conn(
    conn: &Connection,
    anchor: &FenceAnchor,
    include_footnotes: bool,
) -> LumiResult<FenceManifest> {
    let meta_total: Option<u32> = conn
        .query_row(
            "SELECT total_chapters FROM library_document_meta WHERE document_id = ?1 AND revision_id = ?2",
            params![anchor.document_id(), anchor.revision_id()],
            |r| r.get(0),
        )
        .optional()?;

    let (total_chapters, total_chars, visible_chapters, visible_chars) =
        if let Some(tot_ch) = meta_total {
            let tot_chars: i64 = conn.query_row(
                "SELECT COALESCE(SUM(char_count), 0) FROM document_chapters
             WHERE document_id = ?1 AND revision_id = ?2",
                params![anchor.document_id(), anchor.revision_id()],
                |r| r.get(0),
            )?;
            if !anchor.is_enabled() {
                (tot_ch, tot_chars.max(0) as u32, 0u32, 0u32)
            } else {
                let (prev_ch, prev_chars): (i64, i64) = conn.query_row(
                    "SELECT COUNT(*), COALESCE(SUM(char_count), 0)
                 FROM document_chapters
                 WHERE document_id = ?1 AND revision_id = ?2
                   AND is_nonlinear = 0 AND chapter_index < ?3",
                    params![
                        anchor.document_id(),
                        anchor.revision_id(),
                        anchor.cursor_chapter()
                    ],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let cur_ch_vis = i64::from(anchor.cursor_char_limit() > 0);
                let mut fn_ch_vis = 0i64;
                let mut fn_chars_vis = 0i64;
                if include_footnotes {
                    for &fn_idx in anchor.ref_footnote_chapters() {
                        if let Some(cc) = conn
                            .query_row(
                                "SELECT char_count FROM document_chapters
                             WHERE document_id = ?1 AND revision_id = ?2 AND chapter_index = ?3",
                                params![anchor.document_id(), anchor.revision_id(), fn_idx],
                                |r| r.get::<_, i64>(0),
                            )
                            .optional()?
                        {
                            fn_ch_vis += 1;
                            fn_chars_vis = fn_chars_vis.saturating_add(cc.max(0));
                        }
                    }
                }
                let vis_ch = (prev_ch + cur_ch_vis + fn_ch_vis).max(0) as u32;
                let vis_chars = (prev_chars
                    .saturating_add(i64::from(anchor.cursor_char_limit()))
                    .saturating_add(fn_chars_vis))
                .max(0)
                .min(i64::from(u32::MAX)) as u32;
                (
                    tot_ch,
                    tot_chars.max(0).min(i64::from(u32::MAX)) as u32,
                    vis_ch,
                    vis_chars,
                )
            }
        } else {
            let doc_len: i64 = conn
                .query_row(
                    "SELECT length(plain_text) FROM documents WHERE id = ?1",
                    [anchor.document_id()],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0);
            let tot_chars = doc_len.max(0).min(i64::from(u32::MAX)) as u32;
            if anchor.is_enabled() {
                let vis_ch = u32::from(anchor.cursor_char_limit() > 0 || tot_chars == 0);
                (
                    1u32,
                    tot_chars,
                    vis_ch,
                    anchor.cursor_char_limit().min(tot_chars),
                )
            } else {
                (1u32, tot_chars, 0u32, 0u32)
            }
        };

    // Structural non-visible sentence span count (query-independent: zero existence oracle!).
    let total_spans: i64 = conn.query_row(
        "SELECT COUNT(*) FROM retrieval_spans
         WHERE document_id = ?1 AND revision_id = ?2 AND granularity = 'sentence'",
        params![anchor.document_id(), anchor.revision_id()],
        |r| r.get(0),
    )?;
    let visible_spans: i64 = if anchor.is_enabled() {
        conn.query_row(
            "SELECT COUNT(*) FROM retrieval_spans s
             WHERE ?6 = 1
               AND s.document_id = ?1
               AND s.revision_id = ?2
               AND s.granularity = 'sentence'
               AND (
                 (s.is_nonlinear = 0 AND s.chapter_index < ?3)
                 OR (s.is_nonlinear = 0 AND s.chapter_index = ?3 AND s.char_end <= ?4)
                 OR (
                   ?5 = 1
                   AND s.is_nonlinear = 1
                   AND EXISTS (
                     SELECT 1 FROM chapter_anchor_refs r
                     WHERE r.document_id = ?1
                       AND r.revision_id = ?2
                       AND r.footnote_chapter_index = s.chapter_index
                       AND (
                         r.anchor_chapter_index < ?3
                         OR (r.anchor_chapter_index = ?3 AND ?4 > 0 AND r.anchor_char_offset < ?4)
                       )
                   )
                 )
               )",
            params![
                anchor.document_id(),
                anchor.revision_id(),
                anchor.cursor_chapter(),
                anchor.cursor_char_limit(),
                i64::from(include_footnotes),
                1i64,
            ],
            |r| r.get(0),
        )?
    } else {
        0
    };
    let dropped = total_spans
        .saturating_sub(visible_spans)
        .max(0)
        .min(i64::from(u32::MAX)) as u32;

    let footnote_chapters_included = if include_footnotes && anchor.is_enabled() {
        anchor.ref_footnote_chapters().to_vec()
    } else {
        Vec::new()
    };

    Ok(FenceManifest {
        schema_version: 1,
        document_id: anchor.document_id().to_string(),
        revision_id: anchor.revision_id().to_string(),
        anchor_state: anchor.state(),
        strictness: anchor.strictness(),
        cursor_chapter: anchor.cursor_chapter(),
        cursor_block: anchor.cursor_block(),
        cursor_sentence: anchor.cursor_sentence(),
        cursor_char_limit: anchor.cursor_char_limit(),
        visible_chapters,
        total_chapters,
        visible_chars,
        total_chars,
        dropped_cross_fence_spans: dropped,
        footnote_chapters_included,
        cursor_fingerprint: anchor.fingerprint().to_string(),
    })
}

fn run_fenced_query_on_conn(
    conn: &Connection,
    anchor: &FenceAnchor,
    include_fn_flag: i64,
    enabled_flag: i64,
    raw_query: &str,
    limit: i64,
) -> LumiResult<Vec<(FencedSpan, bool)>> {
    let q = raw_query.trim();
    if q.is_empty() || enabled_flag == 0 {
        return Ok(Vec::new());
    }

    let (fts_terms, short_terms) = split_search_terms(q);
    let mut merged: BTreeMap<String, (FencedSpan, bool)> = BTreeMap::new();

    if !fts_terms.is_empty() {
        let expr = fts_terms
            .iter()
            .take(12)
            .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" OR ");
        let mut stmt = conn.prepare(FENCED_SEARCH_SQL)?;
        let rows = stmt.query_map(
            params![
                anchor.document_id(),
                anchor.revision_id(),
                anchor.cursor_chapter(),
                anchor.cursor_char_limit(),
                include_fn_flag,
                enabled_flag,
                expr,
                limit,
            ],
            |r| {
                let is_nl = r.get::<_, i64>(4)? != 0;
                let rank: f64 = r.get::<_, f64>(11).unwrap_or(0.0);
                let score = if rank.is_finite() {
                    1.0 / (1.0 + rank.abs())
                } else {
                    0.5
                };
                Ok((
                    FencedSpan {
                        span_id: r.get(0)?,
                        document_id: r.get(1)?,
                        revision_id: r.get(2)?,
                        chapter_index: r.get(3)?,
                        block_index: r.get(5)?,
                        sentence_index: r.get(6)?,
                        char_start: r.get(7)?,
                        char_end: r.get(8)?,
                        chapter_title: r.get(9)?,
                        text: r.get(10)?,
                        injection_flagged: false,
                        score,
                    },
                    is_nl,
                ))
            },
        )?;
        for row in rows {
            let (span, is_nl) = row?;
            merged.insert(span.span_id.clone(), (span, is_nl));
        }
    }

    for term in short_terms.iter().take(8) {
        let escaped_like = escape_like_pattern(term);
        let pattern = format!("%{escaped_like}%");
        let mut stmt = conn.prepare(FENCED_SEARCH_LIKE_SQL)?;
        let rows = stmt.query_map(
            params![
                anchor.document_id(),
                anchor.revision_id(),
                anchor.cursor_chapter(),
                anchor.cursor_char_limit(),
                include_fn_flag,
                enabled_flag,
                pattern,
                limit,
            ],
            |r| {
                let is_nl = r.get::<_, i64>(4)? != 0;
                Ok((
                    FencedSpan {
                        span_id: r.get(0)?,
                        document_id: r.get(1)?,
                        revision_id: r.get(2)?,
                        chapter_index: r.get(3)?,
                        block_index: r.get(5)?,
                        sentence_index: r.get(6)?,
                        char_start: r.get(7)?,
                        char_end: r.get(8)?,
                        chapter_title: r.get(9)?,
                        text: r.get(10)?,
                        injection_flagged: false,
                        score: 0.75,
                    },
                    is_nl,
                ))
            },
        )?;
        for row in rows {
            let (span, is_nl) = row?;
            merged
                .entry(span.span_id.clone())
                .and_modify(|(existing, _)| existing.score += 0.5)
                .or_insert((span, is_nl));
        }
    }

    let q_lower = q.to_lowercase();
    let all_terms: Vec<String> = fts_terms
        .into_iter()
        .chain(short_terms)
        .map(|t| t.to_lowercase())
        .collect();
    let mut ranked: Vec<(FencedSpan, bool)> = merged
        .into_values()
        .map(|(mut sp, is_nl)| {
            let lower = sp.text.to_lowercase();
            let mut hits = 0.0f64;
            for t in &all_terms {
                if lower.contains(t.as_str()) {
                    hits += 1.0;
                }
            }
            if lower.contains(&q_lower) {
                hits += 3.0;
            }
            sp.score = (sp.score + hits).min(1_000.0);
            (sp, is_nl)
        })
        .collect();

    ranked.sort_by(|(a, a_nl), (b, b_nl)| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a_nl.cmp(b_nl))
            .then_with(|| a.chapter_index.cmp(&b.chapter_index))
            .then_with(|| a.block_index.cmp(&b.block_index))
            .then_with(|| a.sentence_index.cmp(&b.sentence_index))
    });
    ranked.truncate(limit as usize);
    Ok(ranked)
}

fn split_search_terms(q: &str) -> (Vec<String>, Vec<String>) {
    let mut fts = BTreeSet::new();
    let mut short = BTreeSet::new();

    if q.chars().count() <= 2 {
        short.insert(q.to_string());
        return (Vec::new(), short.into_iter().collect());
    }

    // Collect contiguous Latin/alnum-hyphen tokens and CJK runs.
    let chars: Vec<char> = q.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if is_cjk_char(chars[i]) {
            let start = i;
            i += 1;
            while i < chars.len() && is_cjk_char(chars[i]) {
                i += 1;
            }
            let run: String = chars[start..i].iter().collect();
            let rlen = i - start;
            if rlen >= 3 {
                fts.insert(run);
                // Also emit 2-char sub-terms for longer Chinese questions so e.g. `林川在哪里` matches `林川`.
                if rlen > 3 {
                    for win in chars[start..i].windows(2).take(12) {
                        let bg: String = win.iter().collect();
                        if !is_cjk_query_stop(&bg) {
                            short.insert(bg);
                        }
                    }
                }
            } else {
                short.insert(run);
            }
        } else if chars[i].is_ascii_alphanumeric() || chars[i] == '-' || chars[i] == '_' {
            let start = i;
            i += 1;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '-' || chars[i] == '_')
            {
                i += 1;
            }
            let tok: String = chars[start..i]
                .iter()
                .collect::<String>()
                .trim_matches(|c| c == '-' || c == '_')
                .to_string();
            let lc = tok.to_ascii_lowercase();
            if tok.is_empty() || is_english_query_stop(&lc) {
                continue;
            }
            if tok.chars().count() >= 3 {
                fts.insert(tok);
            } else {
                short.insert(tok);
            }
        } else {
            i += 1;
        }
    }

    if fts.is_empty() && short.is_empty() && q.chars().count() >= 3 {
        fts.insert(q.to_string());
    }

    (fts.into_iter().collect(), short.into_iter().collect())
}

fn is_english_query_stop(w: &str) -> bool {
    matches!(
        w,
        "a" | "an"
            | "the"
            | "and"
            | "or"
            | "but"
            | "if"
            | "in"
            | "on"
            | "at"
            | "to"
            | "of"
            | "for"
            | "by"
            | "as"
            | "is"
            | "am"
            | "are"
            | "was"
            | "were"
            | "be"
            | "been"
            | "being"
            | "do"
            | "does"
            | "did"
            | "has"
            | "have"
            | "had"
            | "what"
            | "who"
            | "whom"
            | "where"
            | "when"
            | "why"
            | "how"
            | "which"
            | "that"
            | "this"
            | "these"
            | "those"
            | "with"
            | "from"
            | "into"
            | "about"
            | "can"
            | "could"
            | "will"
            | "would"
            | "should"
            | "tell"
            | "me"
            | "you"
            | "it"
            | "its"
            | "he"
            | "she"
            | "they"
            | "we"
            | "so"
            | "far"
    )
}

fn is_cjk_query_stop(bg: &str) -> bool {
    matches!(
        bg,
        "什么"
            | "怎么"
            | "为什"
            | "哪里"
            | "在哪"
            | "是谁"
            | "请问"
            | "告诉"
            | "一下"
            | "目前"
            | "已经"
            | "没有"
            | "是否"
            | "可以"
            | "能够"
            | "发生"
            | "关于"
            | "这个"
            | "那个"
    )
}

fn escape_like_pattern(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

fn toc_entry_is_visible(
    conn: &Connection,
    anchor: &FenceAnchor,
    entry: &TocEntry,
    is_nonlinear: bool,
    active_chapter_coords: Option<&DocumentCoordinates>,
) -> LumiResult<bool> {
    if !anchor.is_enabled() {
        return Ok(false);
    }
    if is_nonlinear {
        return Ok(anchor
            .ref_footnote_chapters()
            .binary_search(&entry.chapter_index)
            .is_ok());
    }
    if entry.chapter_index < anchor.cursor_chapter() {
        return Ok(true);
    }
    if entry.chapter_index > anchor.cursor_chapter() {
        return Ok(false);
    }
    let phi = anchor.cursor_char_limit();
    if phi == 0 {
        return Ok(false);
    }
    if let Some(b) = entry.block_index {
        let Some(coords) = active_chapter_coords else {
            return Ok(false);
        };
        let Some(&off) = coords.block_offsets.get(b as usize) else {
            return Ok(false);
        };
        if off >= phi {
            return Ok(false);
        }
    }
    if let Some(frag) = extract_href_fragment(entry.href.as_deref()) {
        let off: Option<u32> = conn
            .query_row(
                "SELECT char_offset FROM chapter_fragment_offsets
                 WHERE document_id = ?1 AND revision_id = ?2
                   AND chapter_index = ?3 AND fragment_id = ?4",
                params![
                    anchor.document_id(),
                    anchor.revision_id(),
                    entry.chapter_index,
                    frag
                ],
                |r| r.get(0),
            )
            .optional()?;
        // Unresolvable `#fragment` => hidden (fail-closed per §2.1.2).
        let Some(frag_off) = off else {
            return Ok(false);
        };
        if frag_off >= phi {
            return Ok(false);
        }
    }
    Ok(true)
}

fn extract_href_fragment(href: Option<&str>) -> Option<&str> {
    let raw = href?.trim();
    let (_, frag) = raw.split_once('#')?;
    let trimmed = frag.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn load_chapter_for_revision_on_conn(
    conn: &Connection,
    document_id: &str,
    revision_id: &str,
    chapter_index: u32,
) -> LumiResult<Option<(String, bool, DocumentCoordinates)>> {
    let ch_row: Option<(String, i64)> = conn
        .query_row(
            "SELECT plain_text, is_nonlinear
             FROM document_chapters
             WHERE document_id = ?1 AND revision_id = ?2 AND chapter_index = ?3",
            params![document_id, revision_id, chapter_index],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((plain, nl)) = ch_row {
        let coords = read_chapter_coords_on_conn(conn, document_id, chapter_index)?
            .unwrap_or_else(|| build_coordinates(chapter_index, &plain));
        return Ok(Some((plain, nl != 0, coords)));
    }
    if chapter_index == 0
        && (revision_id.starts_with("promoted:") || revision_id.starts_with("stream:"))
    {
        let doc_plain: Option<String> = conn
            .query_row(
                "SELECT plain_text FROM documents WHERE id = ?1",
                [document_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(plain) = doc_plain {
            let expected_sha = revision_id
                .strip_prefix("promoted:")
                .or_else(|| revision_id.strip_prefix("stream:"))
                .unwrap_or("");
            if chapter_content_sha256(&plain) != expected_sha {
                return Ok(None);
            }
            let coords = read_chapter_coords_on_conn(conn, document_id, 0)?
                .unwrap_or_else(|| build_coordinates(0, &plain));
            return Ok(Some((plain, false, coords)));
        }
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn resolve_highlight_offsets(
    chapter_plain: &str,
    coords: &DocumentCoordinates,
    chapter_char_count: u32,
    sb: u32,
    ss: u32,
    eb: u32,
    es: u32,
    quote: &str,
) -> Option<(u32, u32)> {
    let coord_bounds = sentence_start_offset(coords, chapter_char_count, sb, ss)
        .zip(sentence_end_offset(coords, chapter_char_count, eb, es))
        .filter(|(s, e)| s <= e);
    if !quote.trim().is_empty() {
        if let Some((rsb, rss, reb, res, cs, ce)) =
            reanchor_quote_exclusive(chapter_plain, coords, quote)
        {
            if (rsb, rss, reb, res) == (sb, ss, eb, es) {
                return Some((cs, ce));
            }
            if let Some((coord_s, coord_e)) = coord_bounds {
                return Some((coord_s, coord_e.max(ce)));
            }
            return Some((cs, ce));
        }
    }
    coord_bounds
}

fn sentence_start_offset(
    coords: &DocumentCoordinates,
    char_count: u32,
    block_index: u32,
    sentence_index: u32,
) -> Option<u32> {
    let b = block_index as usize;
    let s = sentence_index as usize;
    let &b_start = coords.block_offsets.get(b)?;
    let b_end = coords
        .block_offsets
        .get(b + 1)
        .copied()
        .unwrap_or(char_count);
    let &s_start = coords.sentence_offsets.get(s)?;
    if s_start >= b_start && s_start < b_end {
        Some(s_start)
    } else {
        None
    }
}

fn sentence_end_offset(
    coords: &DocumentCoordinates,
    char_count: u32,
    block_index: u32,
    sentence_index: u32,
) -> Option<u32> {
    if char_count == 0 {
        return (block_index == 0 && sentence_index == 0).then_some(0);
    }
    let b = block_index as usize;
    let s = sentence_index as usize;
    let &b_start = coords.block_offsets.get(b)?;
    let b_end = coords
        .block_offsets
        .get(b + 1)
        .copied()
        .unwrap_or(char_count);
    let &s_start = coords.sentence_offsets.get(s)?;
    if s_start < b_start || s_start >= b_end {
        return None;
    }
    let end = coords
        .sentence_offsets
        .get(s + 1)
        .copied()
        .map_or(b_end, |next| next.min(b_end));
    Some(end.min(char_count))
}

fn split_chars_at(text: &str, char_limit: usize) -> (String, String) {
    if char_limit == 0 {
        return (String::new(), text.to_string());
    }
    match text.char_indices().nth(char_limit) {
        Some((byte_idx, _)) => (text[..byte_idx].to_string(), text[byte_idx..].to_string()),
        None => (text.to_string(), String::new()),
    }
}

fn worse_citation_state(a: CitationState, b: CitationState) -> CitationState {
    let rank = |s: CitationState| -> u8 {
        match s {
            CitationState::Verified => 0,
            CitationState::Drifted => 1,
            CitationState::Unresolvable => 2,
            CitationState::OutOfFence => 3,
        }
    };
    if rank(b) > rank(a) {
        b
    } else {
        a
    }
}

fn ai_provider_from_row(r: &Row<'_>) -> rusqlite::Result<AiProviderConfig> {
    let kind_str: String = r.get(2)?;
    Ok(AiProviderConfig {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: AiProviderKind::parse(&kind_str),
        endpoint_url: r.get(3)?,
        model: r.get(4)?,
        allow_private_endpoint: r.get::<_, i64>(5)? != 0,
        enabled: r.get::<_, i64>(6)? != 0,
        has_secret: false,
        max_context_chars: r.get(7)?,
        consecutive_failures: r.get::<_, i64>(8)?.max(0) as u32,
        backoff_until: r.get(9)?,
        last_error: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

fn get_ai_provider_on_conn(
    conn: &Connection,
    provider_id: &str,
) -> LumiResult<Option<AiProviderConfig>> {
    conn.query_row(
        &format!("{AI_PROVIDER_SELECT} WHERE p.id = ?1"),
        [provider_id],
        ai_provider_from_row,
    )
    .optional()
    .map_err(Into::into)
}

fn validate_ai_provider_id(id: &str) -> LumiResult<()> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Invalid AI provider ID",
        ));
    }
    Ok(())
}

fn validate_ai_provider_url_syntax(raw: &str) -> LumiResult<Url> {
    if raw.len() > 2048 {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "AI provider endpoint URL exceeds 2048 bytes",
        ));
    }
    let url = Url::parse(raw).map_err(|_| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            "Invalid AI provider endpoint URL",
        )
    })?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(LumiError::new(
            ErrorCode::SsrfBlocked,
            PUBLIC_SSRF_BLOCKED_MESSAGE,
        ));
    }
    if url.fragment().is_some() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "AI provider endpoint URL must not contain a fragment",
        ));
    }
    let host = url.host_str().map(normalize_host_str).ok_or_else(|| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            "AI provider endpoint URL is missing host",
        )
    })?;
    if host.is_empty() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "AI provider endpoint URL host is empty",
        ));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_metadata_ip(ip) {
            return Err(LumiError::new(
                ErrorCode::SsrfBlocked,
                PUBLIC_SSRF_BLOCKED_MESSAGE,
            ));
        }
    }
    Ok(url)
}

fn agent_proposal_from_row(r: &Row<'_>) -> rusqlite::Result<AgentProposal> {
    let kind_raw: String = r.get(1)?;
    let scope_raw: String = r.get(4)?;
    let state_raw: String = r.get(5)?;
    Ok(AgentProposal {
        id: r.get(0)?,
        proposal_kind: AgentProposalKind::parse(&kind_raw),
        payload_json: r.get(2)?,
        fence_fingerprint: r.get(3)?,
        scan_scope: ScanScope::parse(&scope_raw),
        state: AgentProposalState::parse(&state_raw),
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
    })
}

fn daily_digest_from_row(r: &Row<'_>) -> rusqlite::Result<DailyDigestRecord> {
    let stmts_raw: String = r.get(4)?;
    Ok(DailyDigestRecord {
        id: r.get(0)?,
        digest_date: r.get(1)?,
        title: r.get(2)?,
        markdown: r.get(3)?,
        statements: serde_json::from_str(&stmts_raw).unwrap_or_default(),
        unread_stream_count: r.get::<_, i64>(5)?.max(0) as usize,
        fenced_book_count: r.get::<_, i64>(6)?.max(0) as usize,
        due_vocab_count: r.get::<_, i64>(7)?.max(0) as usize,
        generated_at: r.get(8)?,
    })
}

fn read_plugin_record_on_conn(
    conn: &Connection,
    plugin_id: &str,
    now: i64,
) -> LumiResult<Option<PluginRecord>> {
    let row: Option<RawPluginRow> = conn
        .query_row(
            "SELECT m.plugin_id, m.manifest_json, m.manifest_sha256, m.enabled,
                    COALESCE(g.capabilities_json, '[]'), COALESCE(g.enabled, 0), g.expires_at,
                    m.installed_at, m.updated_at
             FROM plugin_manifests m
             LEFT JOIN plugin_grants g ON g.plugin_id = m.plugin_id
             WHERE m.plugin_id = ?1",
            [plugin_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            },
        )
        .optional()?;
    let Some((pid, m_json, m_sha, m_en, g_json, g_en, g_exp, installed_at, updated_at)) = row
    else {
        return Ok(None);
    };
    let manifest: PluginManifestV1 = serde_json::from_str(&m_json)?;
    let grant_active = g_en != 0 && g_exp.is_none_or(|e| e > now);
    let granted_capabilities = if grant_active {
        serde_json::from_str(&g_json).unwrap_or_default()
    } else {
        Vec::new()
    };
    Ok(Some(PluginRecord {
        plugin_id: pid,
        manifest,
        manifest_sha256: m_sha,
        enabled: m_en != 0 && g_en != 0,
        granted_capabilities,
        installed_at,
        updated_at,
    }))
}
