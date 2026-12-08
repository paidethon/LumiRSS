//! Offline deterministic `TF-IDF + TextRank` reading engine and buffered spoiler-safe reading
//! agent operations (`summarize_document`, `ask_document`, `extract_character_concept_cards`).
//!
//! Operates strictly through `&FencedStoreView<'_>` with zero raw storage imports.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use crate::agent::citation::{
    deterministic_knowledge_entity_id, extract_inline_citations, normalize_entity_name,
    quote_sha256_and_prefix,
};
use crate::agent::guard::{
    cjk_window_fully_common, is_cjk_char, is_cjk_particle, is_common_cjk_word,
    is_common_english_word,
};
use crate::agent::provider::{AiProviderService, LOCAL_AI_PROVIDER_ID};
use crate::agent::raw_access::FencedStoreView;
use crate::agent::FencedContextBundle;
use crate::db::now_ms;
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::intelligence::tokenize_mixed;
use crate::models::{
    AgentAskRequest, AgentAskResponse, AgentCardsRequest, AgentCardsResponse, AgentProposalKind,
    AgentSummaryRequest, AgentSummaryResponse, CharacterConceptCard, CitationAnchor, CitationState,
    CitedStatement, ContextPurpose, FencedSpan, KnowledgeEntityKind, ReadingContextRequest,
};
use crate::secrets::SecretVault;

const TEXTRANK_DAMPING: f64 = 0.85;
const TEXTRANK_ITERATIONS: usize = 16;
const TEXTRANK_MAX_NODES: usize = 160;
const NO_VISIBLE_CONTEXT_MSG: &str = "No visible content is currently inside your spoiler fence. Open a chapter and set your reading position first.";
const NO_MATCH_REFUSAL_MSG: &str = "Based on your reading progress so far, no matching passage was found inside the current spoiler fence.";

/// Generates a spoiler-fenced extractive (offline TextRank+TF-IDF) or remote-provider summary.
pub async fn summarize_document(
    view: &FencedStoreView<'_>,
    provider_service: &AiProviderService,
    vault: &SecretVault,
    caller_allows_private: bool,
    req: &AgentSummaryRequest,
) -> LumiResult<AgentSummaryResponse> {
    let target = req.target_sentences.unwrap_or(5).clamp(1, 20) as usize;
    let provider_id = req
        .provider_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(LOCAL_AI_PROVIDER_ID)
        .to_string();

    let bundle = view.assemble_reading_context(&ReadingContextRequest {
        document_id: req.document_id.clone(),
        purpose: ContextPurpose::InstantSummary,
        query: None,
        max_spans: 200,
        max_chars: 32_768,
        include_footnotes: req.include_footnotes,
        max_cursor: req.max_cursor.clone(),
    })?;

    if !bundle.anchor().is_enabled() || bundle.spans().is_empty() {
        return Ok(AgentSummaryResponse {
            document_id: bundle.anchor().document_id().to_string(),
            manifest: bundle.manifest().clone(),
            statements: Vec::new(),
            provider_id,
            generated_at: now_ms(),
        });
    }

    let mut statements = if provider_id == LOCAL_AI_PROVIDER_ID {
        let ranked_indices = deterministic_rank_spans_textrank(bundle.spans(), target);
        ranked_indices
            .into_iter()
            .filter_map(|idx| bundle.spans().get(idx))
            .map(|span| CitedStatement {
                text: span.text.clone(),
                anchors: vec![view.make_anchor_from_span(span)],
                state: CitationState::Verified,
            })
            .collect()
    } else {
        let prompt = format!(
            "Summarize the supplied reading excerpts in up to {target} concise bullet points. Cite each point using [doc_id#c:b:s]."
        );
        let raw_answer = provider_service
            .complete_fenced(
                view,
                vault,
                caller_allows_private,
                &provider_id,
                &bundle,
                "Produce concise, factual, grounded summary bullets with citations.",
                &prompt,
                None,
            )
            .await?;
        parse_cited_statements_from_response(&raw_answer, &bundle, view)
    };

    let combined_text = statements
        .iter()
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let guard = view.build_output_fence_guard(bundle.anchor(), None)?;
    if !guard.scan(&combined_text).clean {
        return Err(LumiError::new(
            ErrorCode::SpoilerFenceViolation,
            "Generated summary was blocked by the spoiler fence",
        ));
    }

    view.verify_citations(bundle.anchor(), req.include_footnotes, &mut statements)?;
    if statements
        .iter()
        .any(|s| s.state == CitationState::OutOfFence)
    {
        return Err(LumiError::new(
            ErrorCode::SpoilerFenceViolation,
            "Generated summary cited content outside the spoiler fence",
        ));
    }

    Ok(AgentSummaryResponse {
        document_id: bundle.anchor().document_id().to_string(),
        manifest: bundle.manifest().clone(),
        statements,
        provider_id,
        generated_at: now_ms(),
    })
}

/// Answers a user reading question strictly within the spoiler fence, buffering & scanning the
/// complete response BEFORE persisting to `agent_messages` or returning any bytes.
pub async fn ask_document(
    view: &FencedStoreView<'_>,
    provider_service: &AiProviderService,
    vault: &SecretVault,
    caller_allows_private: bool,
    req: &AgentAskRequest,
) -> LumiResult<AgentAskResponse> {
    let question = req.question.trim();
    if question.is_empty() || question.chars().count() > 4_096 {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Question must be between 1 and 4096 characters",
        ));
    }

    let provider_id = req
        .provider_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(LOCAL_AI_PROVIDER_ID)
        .to_string();

    let mut bundle = view.assemble_reading_context(&ReadingContextRequest {
        document_id: req.document_id.clone(),
        purpose: ContextPurpose::SpoilerSafeChat,
        query: Some(question.to_string()),
        max_spans: 24,
        max_chars: 16_384,
        include_footnotes: req.include_footnotes,
        max_cursor: req.max_cursor.clone(),
    })?;

    // If the user explicitly asked for a high-level summary/recap and keyword search found nothing,
    // load sequential in-fence spans (still strictly gated by FENCED_SCAN_SQL `?6 = 1`).
    if bundle.anchor().is_enabled()
        && bundle.spans().is_empty()
        && looks_like_summary_intent(question)
    {
        bundle = view.assemble_reading_context(&ReadingContextRequest {
            document_id: req.document_id.clone(),
            purpose: ContextPurpose::SpoilerSafeChat,
            query: None,
            max_spans: 80,
            max_chars: 16_384,
            include_footnotes: req.include_footnotes,
            max_cursor: req.max_cursor.clone(),
        })?;
    }

    let matched_spans = bundle.spans().len();
    let model_id = view
        .get_ai_provider(vault, &provider_id)?
        .and_then(|p| p.model);

    let (answer_text, mut statements) = if !bundle.anchor().is_enabled() {
        (NO_VISIBLE_CONTEXT_MSG.to_string(), Vec::new())
    } else if bundle.spans().is_empty() {
        (NO_MATCH_REFUSAL_MSG.to_string(), Vec::new())
    } else if provider_id == LOCAL_AI_PROVIDER_ID {
        deterministic_answer_from_bundle(&bundle, question)
    } else {
        let raw_answer = provider_service
            .complete_fenced(
                view,
                vault,
                caller_allows_private,
                &provider_id,
                &bundle,
                "Answer concisely using only the provided <source> blocks. Cite sources as [doc_id#c:b:s].",
                question,
                req.thread_id.as_deref(),
            )
            .await?;
        let parsed = parse_cited_statements_from_response(&raw_answer, &bundle, view);
        (raw_answer, parsed)
    };

    // Mandatory buffered OutputFenceGuard + citation check BEFORE persistence or return.
    let guard = view.build_output_fence_guard(bundle.anchor(), Some(question))?;
    if !guard.scan(&answer_text).clean {
        return Err(LumiError::new(
            ErrorCode::SpoilerFenceViolation,
            "Assistant response was blocked by the spoiler fence",
        ));
    }
    if !statements.is_empty() {
        view.verify_citations(bundle.anchor(), req.include_footnotes, &mut statements)?;
        if statements
            .iter()
            .any(|s| s.state == CitationState::OutOfFence)
        {
            return Err(LumiError::new(
                ErrorCode::SpoilerFenceViolation,
                "Assistant response cited content outside the spoiler fence",
            ));
        }
    }

    let thread_title: String = question.chars().take(64).collect();
    let (thread, answer) = view.save_agent_turn(
        req.thread_id.as_deref(),
        Some(bundle.anchor().document_id()),
        &thread_title,
        ContextPurpose::SpoilerSafeChat,
        bundle.anchor().fingerprint(),
        Some(&provider_id),
        model_id.as_deref(),
        question,
        &answer_text,
        &statements,
    )?;

    Ok(AgentAskResponse {
        thread,
        answer,
        manifest: bundle.manifest().clone(),
        matched_spans,
    })
}

/// Extracts spoiler-safe character & concept cards strictly from in-fence spans and stages
/// corresponding `NeedsConfirmation` `AgentProposal` records (never auto-committing domain events).
pub fn extract_character_concept_cards(
    view: &FencedStoreView<'_>,
    req: &AgentCardsRequest,
) -> LumiResult<AgentCardsResponse> {
    let max_cards = req.max_cards.unwrap_or(10).clamp(1, 30) as usize;
    let bundle = view.assemble_reading_context(&ReadingContextRequest {
        document_id: req.document_id.clone(),
        purpose: ContextPurpose::CharacterCards,
        query: None,
        max_spans: 400,
        max_chars: 65_536,
        include_footnotes: req.include_footnotes,
        max_cursor: req.max_cursor.clone(),
    })?;

    if !bundle.anchor().is_enabled() || bundle.spans().is_empty() {
        return Ok(AgentCardsResponse {
            document_id: bundle.anchor().document_id().to_string(),
            manifest: bundle.manifest().clone(),
            cards: Vec::new(),
            proposals_created: 0,
        });
    }

    struct EntityAcc {
        display: String,
        kind: KnowledgeEntityKind,
        mentions: u32,
        span_indices: Vec<usize>,
    }

    let mut acc: BTreeMap<String, EntityAcc> = BTreeMap::new();
    let mut span_entities: Vec<BTreeSet<String>> = vec![BTreeSet::new(); bundle.spans().len()];

    for (idx, span) in bundle.spans().iter().enumerate() {
        for (display, kind) in extract_span_entity_candidates(&span.text) {
            let norm = normalize_entity_name(&display);
            if norm.is_empty() {
                continue;
            }
            span_entities[idx].insert(norm.clone());
            acc.entry(norm)
                .and_modify(|entry| {
                    entry.mentions = entry.mentions.saturating_add(1);
                    if entry.span_indices.last().copied() != Some(idx) {
                        entry.span_indices.push(idx);
                    }
                })
                .or_insert_with(|| EntityAcc {
                    display,
                    kind,
                    mentions: 1,
                    span_indices: vec![idx],
                });
        }
    }

    let mut ranked: Vec<(String, EntityAcc)> = acc.into_iter().collect();
    ranked.sort_by(|(ka, a), (kb, b)| {
        b.mentions
            .cmp(&a.mentions)
            .then_with(|| a.span_indices.first().cmp(&b.span_indices.first()))
            .then_with(|| ka.cmp(kb))
    });
    ranked.truncate(max_cards);

    let name_by_norm: BTreeMap<String, String> = ranked
        .iter()
        .map(|(k, v)| (k.clone(), v.display.clone()))
        .collect();

    let guard = view.build_output_fence_guard(bundle.anchor(), None)?;
    let mut cards = Vec::with_capacity(ranked.len());
    let mut scan_scope = crate::models::ScanScope::Full;

    for (norm, entry) in &ranked {
        let mut co_counts: BTreeMap<String, u32> = BTreeMap::new();
        for &sidx in &entry.span_indices {
            for other in &span_entities[sidx] {
                if other != norm {
                    if let Some(other_display) = name_by_norm.get(other) {
                        *co_counts.entry(other_display.clone()).or_insert(0) += 1;
                    }
                }
            }
        }
        let mut co_vec: Vec<(String, u32)> = co_counts.into_iter().collect();
        co_vec.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let co_occurring_names: Vec<String> = co_vec.into_iter().take(5).map(|(n, _)| n).collect();

        let anchors: Vec<CitationAnchor> = entry
            .span_indices
            .iter()
            .take(3)
            .filter_map(|&sidx| bundle.spans().get(sidx))
            .map(|sp| view.make_anchor_from_span(sp))
            .collect();
        let summary = entry
            .span_indices
            .first()
            .and_then(|&sidx| bundle.spans().get(sidx))
            .map(|sp| sp.text.clone())
            .unwrap_or_default();

        let res = guard.scan(&format!("{}\n{}", entry.display, summary));
        scan_scope = res.scope;
        if !res.clean {
            return Err(LumiError::new(
                ErrorCode::SpoilerFenceViolation,
                "Extracted card failed spoiler-fence verification",
            ));
        }

        cards.push(CharacterConceptCard {
            canonical_name: entry.display.clone(),
            entity_kind: entry.kind,
            summary,
            mentions: entry.mentions,
            co_occurring_names,
            anchors,
        });
    }

    let mut proposals_created = 0usize;
    for card in &cards {
        let norm = normalize_entity_name(&card.canonical_name);
        let entity_id = deterministic_knowledge_entity_id(card.entity_kind, &norm);
        let payload = json!({
            "op": "upsert_knowledge_entity",
            "id": entity_id,
            "entity_kind": card.entity_kind,
            "canonical_name": card.canonical_name,
            "name_norm": norm,
            "aliases": [],
            "description": card.summary,
        });
        let payload_json = serde_json::to_string(&payload)?;
        let _ = view.insert_agent_proposal(
            AgentProposalKind::Entity,
            &payload_json,
            bundle.anchor().fingerprint(),
            scan_scope,
        )?;
        proposals_created += 1;
    }

    Ok(AgentCardsResponse {
        document_id: bundle.anchor().document_id().to_string(),
        manifest: bundle.manifest().clone(),
        cards,
        proposals_created,
    })
}

/// Deterministic `TF-IDF + TextRank` span selector. Returns indices sorted in reading order.
pub(crate) fn deterministic_rank_spans_textrank(spans: &[FencedSpan], limit: usize) -> Vec<usize> {
    if spans.is_empty() || limit == 0 {
        return Vec::new();
    }
    if spans.len() <= limit {
        return (0..spans.len()).collect();
    }

    // Evenly subsample when span count exceeds TEXTRANK_MAX_NODES so complexity stays bounded.
    let node_indices: Vec<usize> = if spans.len() <= TEXTRANK_MAX_NODES {
        (0..spans.len()).collect()
    } else {
        (0..TEXTRANK_MAX_NODES)
            .map(|i| i * spans.len() / TEXTRANK_MAX_NODES)
            .collect()
    };
    let n = node_indices.len();

    let token_lists: Vec<Vec<String>> = node_indices
        .iter()
        .map(|&idx| tokenize_mixed(&spans[idx].text))
        .collect();
    let idf = compute_idf(&token_lists);
    let vectors: Vec<BTreeMap<String, f64>> = token_lists
        .iter()
        .map(|toks| build_tfidf_unit_vec(toks, &idf))
        .collect();

    // Build symmetric cosine similarity adjacency matrix.
    let mut adj: Vec<Vec<(usize, f64)>> = vec![Vec::new(); n];
    let mut weight_sum = vec![0.0f64; n];
    for i in 0..n {
        for j in (i + 1)..n {
            let sim = cosine_sim(&vectors[i], &vectors[j]);
            if sim > 0.02 {
                adj[i].push((j, sim));
                adj[j].push((i, sim));
                weight_sum[i] += sim;
                weight_sum[j] += sim;
            }
        }
    }

    let init = 1.0 / (n as f64);
    let mut scores = vec![init; n];
    let mut next = vec![0.0f64; n];
    for _ in 0..TEXTRANK_ITERATIONS {
        for (i, slot) in next.iter_mut().enumerate() {
            let mut sum = 0.0f64;
            for &(j, w) in &adj[i] {
                if weight_sum[j] > 0.0 {
                    sum += (w / weight_sum[j]) * scores[j];
                }
            }
            *slot = (1.0 - TEXTRANK_DAMPING) / (n as f64) + TEXTRANK_DAMPING * sum;
        }
        scores.copy_from_slice(&next);
    }

    // Blend with mild TF-IDF richness & lead-position bias so short stubs don't dominate.
    let mut scored: Vec<(usize, f64)> = (0..n)
        .map(|i| {
            let orig_idx = node_indices[i];
            let richness = (vectors[i].len().min(20) as f64) / 20.0;
            let lead_bonus = if orig_idx < 3 { 0.05 } else { 0.0 };
            let total = scores[i] + 0.15 * richness / (n as f64).max(1.0) + lead_bonus;
            (orig_idx, if total.is_finite() { total } else { 0.0 })
        })
        .collect();

    scored.sort_by(|&(ia, sa), &(ib, sb)| {
        sb.total_cmp(&sa).then_with(|| {
            let a = &spans[ia];
            let b = &spans[ib];
            (a.chapter_index, a.block_index, a.sentence_index).cmp(&(
                b.chapter_index,
                b.block_index,
                b.sentence_index,
            ))
        })
    });

    let mut picked: Vec<usize> = scored.into_iter().take(limit).map(|(idx, _)| idx).collect();
    picked.sort_by_key(|&idx| {
        let s = &spans[idx];
        (s.chapter_index, s.block_index, s.sentence_index, idx)
    });
    picked
}

/// Deterministic offline answer synthesis strictly from `bundle.spans()`.
pub(crate) fn deterministic_answer_from_bundle(
    bundle: &FencedContextBundle,
    question: &str,
) -> (String, Vec<CitedStatement>) {
    if !bundle.anchor().is_enabled() {
        return (NO_VISIBLE_CONTEXT_MSG.to_string(), Vec::new());
    }
    let spans = bundle.spans();
    if spans.is_empty() {
        return (NO_MATCH_REFUSAL_MSG.to_string(), Vec::new());
    }

    if looks_like_summary_intent(question) {
        let picked = deterministic_rank_spans_textrank(spans, 5);
        return format_spans_as_answer(spans, &picked);
    }

    let q_tokens = tokenize_mixed(question);
    let q_lower = question.trim().to_lowercase();
    let span_tokens: Vec<Vec<String>> = spans.iter().map(|s| tokenize_mixed(&s.text)).collect();
    let idf = compute_idf(&span_tokens);
    let q_vec = build_tfidf_unit_vec(&q_tokens, &idf);

    let mut scored: Vec<(usize, f64)> = spans
        .iter()
        .enumerate()
        .map(|(idx, sp)| {
            let s_vec = build_tfidf_unit_vec(&span_tokens[idx], &idf);
            let mut score = cosine_sim(&q_vec, &s_vec);
            let s_lower = sp.text.to_lowercase();
            if !q_lower.is_empty() && s_lower.contains(&q_lower) {
                score += 2.0;
            }
            if sp.score.is_finite() && sp.score > 0.0 && score == 0.0 && q_tokens.is_empty() {
                score = sp.score * 0.1;
            }
            (idx, score)
        })
        .collect();

    scored.sort_by(|&(ia, sa), &(ib, sb)| {
        sb.total_cmp(&sa).then_with(|| {
            let a = &spans[ia];
            let b = &spans[ib];
            (a.chapter_index, a.block_index, a.sentence_index).cmp(&(
                b.chapter_index,
                b.block_index,
                b.sentence_index,
            ))
        })
    });

    let top: Vec<usize> = scored
        .into_iter()
        .filter(|&(_, s)| s > 0.0)
        .take(5)
        .map(|(i, _)| i)
        .collect();

    if top.is_empty() {
        return (NO_MATCH_REFUSAL_MSG.to_string(), Vec::new());
    }

    format_spans_as_answer(spans, &top)
}

fn format_spans_as_answer(
    spans: &[FencedSpan],
    indices: &[usize],
) -> (String, Vec<CitedStatement>) {
    let mut lines = Vec::with_capacity(indices.len());
    let mut statements = Vec::with_capacity(indices.len());
    for &idx in indices {
        let sp = &spans[idx];
        let (quote_sha256, quote_prefix) = quote_sha256_and_prefix(&sp.text);
        let anchor = CitationAnchor {
            document_id: sp.document_id.clone(),
            revision_id: sp.revision_id.clone(),
            chapter_index: sp.chapter_index,
            block_index: sp.block_index,
            sentence_index: sp.sentence_index,
            char_start: sp.char_start,
            char_end: sp.char_end,
            quote_sha256,
            quote_prefix,
        };
        lines.push(format!("- {} {}", sp.text, anchor.bracket_tag()));
        statements.push(CitedStatement {
            text: sp.text.clone(),
            anchors: vec![anchor],
            state: CitationState::Verified,
        });
    }
    (lines.join("\n"), statements)
}

fn parse_cited_statements_from_response(
    raw_answer: &str,
    bundle: &FencedContextBundle,
    view: &FencedStoreView<'_>,
) -> Vec<CitedStatement> {
    let spans = bundle.spans();
    let fence = bundle.anchor();
    let span_by_coord: BTreeMap<(&str, u32, u32, u32), &FencedSpan> = spans
        .iter()
        .map(|sp| {
            (
                (
                    sp.document_id.as_str(),
                    sp.chapter_index,
                    sp.block_index,
                    sp.sentence_index,
                ),
                sp,
            )
        })
        .collect();

    let mut out = Vec::new();
    for raw_line in raw_answer.lines() {
        let line = raw_line.trim().trim_start_matches(['-', '*', '•']).trim();
        if line.is_empty() {
            continue;
        }
        let inline = extract_inline_citations(line);
        let mut anchors = Vec::new();
        for (doc_id, c, b, s) in inline {
            if let Some(sp) = span_by_coord.get(&(doc_id.as_str(), c, b, s)) {
                anchors.push(view.make_anchor_from_span(sp));
            } else {
                // Keep unverified anchor so `verify_citations` flags OutOfFence vs Unresolvable.
                let beyond_cursor = (c, b, s)
                    > (
                        fence.cursor_chapter(),
                        fence.cursor_block(),
                        fence.cursor_sentence(),
                    );
                anchors.push(CitationAnchor {
                    document_id: doc_id,
                    revision_id: fence.revision_id().to_string(),
                    chapter_index: c,
                    block_index: b,
                    sentence_index: s,
                    char_start: 0,
                    char_end: if beyond_cursor { u32::MAX } else { 0 },
                    quote_sha256: String::new(),
                    quote_prefix: String::new(),
                });
            }
        }
        let state = if anchors.is_empty() {
            CitationState::Unresolvable
        } else {
            CitationState::Verified
        };
        out.push(CitedStatement {
            text: line.to_string(),
            anchors,
            state,
        });
    }
    out
}

fn looks_like_summary_intent(question: &str) -> bool {
    let lc = question.to_lowercase();
    lc.contains("summarize")
        || lc.contains("summary")
        || lc.contains("recap")
        || lc.contains("overview")
        || lc.contains("what happened so far")
        || lc.contains("key points")
        || question.contains("总结")
        || question.contains("摘要")
        || question.contains("概括")
        || question.contains("回顾")
        || question.contains("讲了什么")
}

fn compute_idf(docs: &[Vec<String>]) -> BTreeMap<String, f64> {
    let n = docs.len() as f64;
    let mut df: BTreeMap<String, usize> = BTreeMap::new();
    for toks in docs {
        let unique: BTreeSet<&str> = toks.iter().map(String::as_str).collect();
        for t in unique {
            *df.entry(t.to_string()).or_insert(0) += 1;
        }
    }
    df.into_iter()
        .map(|(t, c)| (t, ((n + 1.0) / ((c as f64) + 1.0)).ln() + 1.0))
        .collect()
}

fn build_tfidf_unit_vec(tokens: &[String], idf: &BTreeMap<String, f64>) -> BTreeMap<String, f64> {
    if tokens.is_empty() {
        return BTreeMap::new();
    }
    let mut tf: BTreeMap<&str, usize> = BTreeMap::new();
    for tok in tokens {
        *tf.entry(tok.as_str()).or_insert(0) += 1;
    }
    let mut vec = BTreeMap::new();
    let mut norm_sq = 0.0f64;
    for (tok, count) in tf {
        let w = (1.0 + (count as f64).ln()) * idf.get(tok).copied().unwrap_or(1.0);
        norm_sq += w * w;
        vec.insert(tok.to_string(), w);
    }
    let norm = norm_sq.sqrt();
    if norm > 0.0 && norm.is_finite() {
        for val in vec.values_mut() {
            *val /= norm;
        }
    }
    vec
}

fn cosine_sim(a: &BTreeMap<String, f64>, b: &BTreeMap<String, f64>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let mut dot = 0.0f64;
    for (k, &v) in small {
        if let Some(&u) = large.get(k) {
            dot += v * u;
        }
    }
    if dot.is_finite() {
        dot
    } else {
        0.0
    }
}

fn extract_span_entity_candidates(text: &str) -> Vec<(String, KnowledgeEntityKind)> {
    let mut out = Vec::new();
    // 1. Latin TitleCase runs (1..=3 words) skipping common English words.
    let mut cur_phrase: Vec<String> = Vec::new();
    let mut at_start = true;
    let mut word = String::new();

    let flush_phrase = |phrase: &mut Vec<String>, dest: &mut Vec<(String, KnowledgeEntityKind)>| {
        if !phrase.is_empty() {
            let joined = phrase.join(" ");
            let kind = if phrase.len() >= 2 {
                KnowledgeEntityKind::Person
            } else {
                KnowledgeEntityKind::Concept
            };
            dest.push((joined, kind));
            phrase.clear();
        }
    };

    for ch in text.chars() {
        if ch.is_ascii_alphabetic() || ch == '\'' {
            word.push(ch);
        } else {
            if !word.is_empty() {
                let clean = word.trim_matches('\'');
                let clean = clean.strip_suffix("'s").unwrap_or(clean);
                let is_cap = clean.chars().count() >= 3
                    && clean.chars().next().is_some_and(char::is_uppercase)
                    && !is_common_english_word(&clean.to_ascii_lowercase());
                if is_cap && (!at_start || cur_phrase.is_empty()) {
                    cur_phrase.push(clean.to_string());
                    if cur_phrase.len() >= 3 {
                        flush_phrase(&mut cur_phrase, &mut out);
                    }
                } else {
                    flush_phrase(&mut cur_phrase, &mut out);
                }
                word.clear();
                at_start = false;
            }
            if ch != ' ' {
                flush_phrase(&mut cur_phrase, &mut out);
            }
            if matches!(ch, '.' | '!' | '?' | '。' | '！' | '？' | '\n') {
                at_start = true;
            }
        }
    }
    if !word.is_empty() {
        let clean = word.trim_matches('\'');
        let clean = clean.strip_suffix("'s").unwrap_or(clean);
        if clean.chars().count() >= 3
            && clean.chars().next().is_some_and(char::is_uppercase)
            && !is_common_english_word(&clean.to_ascii_lowercase())
        {
            cur_phrase.push(clean.to_string());
        }
    }
    flush_phrase(&mut cur_phrase, &mut out);

    // 2. CJK guillemets/quotes (`《…》` -> Work, `「…」` -> Concept)
    let chars: Vec<char> = text.chars().collect();
    for &(open, close, kind) in &[
        ('《', '》', KnowledgeEntityKind::Work),
        ('「', '」', KnowledgeEntityKind::Concept),
        ('『', '』', KnowledgeEntityKind::Concept),
    ] {
        let mut i = 0usize;
        while i < chars.len() {
            if chars[i] == open {
                if let Some(rel) = chars[i + 1..].iter().position(|&c| c == close) {
                    if (2..=12).contains(&rel) {
                        let inner: String = chars[i + 1..i + 1 + rel].iter().collect();
                        let trimmed = inner.trim();
                        if !trimmed.is_empty() && !is_common_cjk_word(trimmed) {
                            out.push((trimmed.to_string(), kind));
                        }
                    }
                    i = i + 1 + rel + 1;
                    continue;
                }
            }
            i += 1;
        }
    }

    // 3. Delimiter/particle-bounded CJK proper-noun candidates (2..=4 chars).
    let mut run: Vec<char> = Vec::new();
    for ch in text.chars() {
        if is_cjk_char(ch) && !is_cjk_particle(ch) {
            run.push(ch);
        } else {
            if (2..=4).contains(&run.len()) && !cjk_window_fully_common(&run) {
                let s: String = run.iter().collect();
                if !is_common_cjk_word(&s) {
                    out.push((s, KnowledgeEntityKind::Concept));
                }
            }
            run.clear();
        }
    }
    if (2..=4).contains(&run.len()) && !cjk_window_fully_common(&run) {
        let s: String = run.iter().collect();
        if !is_common_cjk_word(&s) {
            out.push((s, KnowledgeEntityKind::Concept));
        }
    }

    out
}
