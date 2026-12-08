use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use chrono::Utc;
use regex::Regex;
use uuid::Uuid;

use crate::agent::raw_access::{knowledge_edge_strength, ProposalTargetCas};
use crate::agent::{
    deterministic_knowledge_edge_id, deterministic_knowledge_entity_id, normalize_entity_name,
    FencedContextBundle, FencedStoreView,
};
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::intelligence::tokenize_mixed;
use crate::models::{
    AgentCardsRequest, AgentCardsResponse, AgentProposal, AgentProposalKind, AgentProposalState,
    AgentProposerKind, AgentProvenance, CharacterConceptCard, CitationAnchor, CitationState,
    CitedStatement, CommitBatchResponse, ContextPurpose, DomainCommand, ExtractKnowledgeRequest,
    ExtractKnowledgeResponse, KnowledgeEdge, KnowledgeEntity, KnowledgeEntityKind,
    KnowledgeRelation, MergeKnowledgeEntityRequest, ProposedDomainCommand, ReadingContextRequest,
    ScanScope, SynthesisNote, SynthesisNoteKind,
};
use crate::vocab::initial_fsrs_state;

use super::summarize::{
    check_completion_authorization, matching_highlight_span, scan_or_block, CompletionCheck,
};
use super::{bounded_context, evidence_bytes, markdown_inline, sha256, LOCAL_PROVIDER};

const MAX_DOCS: usize = 50;
const MAX_SPANS: usize = 1_000;
const MAX_BYTES: usize = 256 * 1024;
const MAX_ENTITIES: usize = 2_000;
const MAX_EDGES: usize = 2_000;
const MAX_TERMS_PER_SPAN: usize = 12;
const MAX_EVIDENCE: usize = 8;
const AGENT_ID: &str = "lumi_synthesis";

type EntityKey = (KnowledgeEntityKind, String);
type EdgeKey = (KnowledgeRelation, String, String);

#[derive(Default)]
struct Candidate {
    name: String,
    salient: bool,
}

struct Sample {
    anchor: CitationAnchor,
    excerpt: String,
    terms: BTreeMap<EntityKey, Candidate>,
    highlighted: bool,
}

#[derive(Default)]
struct Mentions {
    names: BTreeMap<String, u32>,
    count: u32,
    highlighted: u32,
    salient: bool,
    summary: String,
    anchors: BTreeSet<CitationAnchor>,
}

impl Mentions {
    fn preferred_name(&self) -> String {
        self.names
            .iter()
            .max_by(|(a, lhs), (b, rhs)| lhs.cmp(rhs).then_with(|| b.cmp(a)))
            .map(|(name, _)| name.clone())
            .unwrap_or_default()
    }
}

#[derive(Default)]
struct PairEvidence {
    count: u32,
    anchors: BTreeSet<CitationAnchor>,
}

type PairMap = BTreeMap<(EntityKey, EntityKey), PairEvidence>;

type EntityRank = Vec<(EntityKey, Mentions)>;

pub fn build_character_concept_cards(
    view: &FencedStoreView<'_>,
    req: &AgentCardsRequest,
) -> LumiResult<AgentCardsResponse> {
    build_character_concept_cards_with_options(view, req, true)
}

pub fn build_character_concept_cards_with_options(
    view: &FencedStoreView<'_>,
    req: &AgentCardsRequest,
    persist_proposals: bool,
) -> LumiResult<AgentCardsResponse> {
    build_character_concept_cards_attributed(
        view,
        req,
        persist_proposals,
        AgentProposerKind::Synthesis,
        "lumi-synthesis",
        None,
    )
}

pub(crate) fn build_character_concept_cards_attributed(
    view: &FencedStoreView<'_>,
    req: &AgentCardsRequest,
    persist_proposals: bool,
    proposer_kind: AgentProposerKind,
    proposer_id: &str,
    before_write: Option<CompletionCheck<'_>>,
) -> LumiResult<AgentCardsResponse> {
    let bundle = view.assemble_reading_context(&ReadingContextRequest {
        document_id: req.document_id.clone(),
        purpose: ContextPurpose::CharacterCards,
        query: None,
        max_spans: 180,
        max_chars: 36 * 1024,
        include_footnotes: req.include_footnotes,
        max_cursor: req.max_cursor.clone(),
    })?;
    let mut response = AgentCardsResponse {
        document_id: req.document_id.clone(),
        manifest: bundle.manifest().clone(),
        cards: Vec::new(),
        proposals_created: 0,
    };
    let limit = usize::from(req.max_cards.unwrap_or(12).min(40));
    if bundle.spans().is_empty() || limit == 0 {
        return Ok(response);
    }

    let guard = view.build_output_fence_guard(bundle.anchor(), None)?;
    let highlights = view.fenced_highlights(&req.document_id, req.max_cursor.as_ref())?;
    let mut samples = samples_from_bundle(view, &bundle);
    for item in highlights {
        if let Some(span) = matching_highlight_span(&bundle, &item) {
            if let Some(sample) = samples.get_mut(&span.span_id) {
                sample.highlighted = true;
                for (key, mut candidate) in candidates(&item.excerpt) {
                    candidate.salient = true;
                    sample
                        .terms
                        .entry(key)
                        .and_modify(|term| term.salient = true)
                        .or_insert(candidate);
                }
            }
        }
    }
    let (entities, pairs) = collect_mentions(samples.into_values().collect());
    let by_key: BTreeMap<_, _> = entities
        .iter()
        .map(|(key, info)| (key, info.preferred_name()))
        .collect();
    let now = Utc::now().timestamp_millis();
    let fingerprint = bundle.anchor().fingerprint();
    for (key, info) in entities.iter().take(limit) {
        let name = by_key[key].clone();
        let mut related = Vec::new();
        for ((lhs, rhs), pair) in &pairs {
            if lhs == key {
                related.push((&by_key[rhs], pair.count));
            } else if rhs == key {
                related.push((&by_key[lhs], pair.count));
            }
        }
        related.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        let card = CharacterConceptCard {
            canonical_name: name.clone(),
            entity_kind: key.0,
            summary: info.summary.clone(),
            mentions: info.count,
            co_occurring_names: related
                .into_iter()
                .map(|(other, _)| other.clone())
                .take(8)
                .collect(),
            anchors: info.anchors.iter().cloned().collect(),
        };
        scan_or_block(
            &guard,
            &format!("{}\n{}", card.canonical_name, card.summary),
        )?;
        if persist_proposals {
            let entity_id = deterministic_knowledge_entity_id(key.0, &key.1);
            let note_kind = if key.0 == KnowledgeEntityKind::Person {
                SynthesisNoteKind::CharacterCard
            } else {
                SynthesisNoteKind::ThesisCard
            };
            let body_md = markdown_inline(&card.summary);
            if proposer_kind == AgentProposerKind::Synthesis {
                let note_key = sha256(format!("{}\0{entity_id}", req.document_id));
                let note = SynthesisNote {
                    id: format!("card_{}", &note_key[..24]),
                    title: name,
                    note_kind,
                    markdown: body_md,
                    entity_ids: vec![entity_id],
                    anchors: card.anchors.clone(),
                    provenance: Some(AgentProvenance {
                        agent_id: AGENT_ID.into(),
                        model_id: LOCAL_PROVIDER.into(),
                        fence_fingerprint: fingerprint.to_owned(),
                        generated_at: now,
                        confirmed_at: None,
                    }),
                    updated_hlc: 0,
                };
                let payload_json = serde_json::to_string(&note)?;
                check_completion_authorization(before_write)?;
                view.insert_agent_proposal(
                    AgentProposalKind::Note,
                    &payload_json,
                    fingerprint,
                    ScanScope::Full,
                )?;
            } else {
                let proposed = ProposedDomainCommand::ProposeSynthesisNote {
                    title: name,
                    note_kind,
                    markdown: body_md,
                    entity_ids: vec![entity_id],
                    anchors: card.anchors.clone(),
                };
                let payload_json = serde_json::to_string(&proposed)?;
                check_completion_authorization(before_write)?;
                view.insert_attributed_agent_proposal(
                    AgentProposalKind::Note,
                    &payload_json,
                    fingerprint,
                    ScanScope::Full,
                    AgentProposalState::NeedsConfirmation,
                    proposer_kind,
                    proposer_id,
                )?;
            }
            response.proposals_created += 1;
        }
        response.cards.push(card);
    }
    Ok(response)
}

pub fn extract_knowledge(
    view: &FencedStoreView<'_>,
    req: &ExtractKnowledgeRequest,
) -> LumiResult<ExtractKnowledgeResponse> {
    let ids = match &req.document_ids {
        Some(ids) => ids.clone(),
        None => view.list_all_synthesis_candidate_doc_ids(MAX_DOCS)?,
    };
    let ids: Vec<_> = ids
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(MAX_DOCS)
        .collect();
    let mut samples = Vec::new();
    let mut evaluated_documents = 0;
    let mut spans_scanned = 0;
    let mut remaining_bytes = MAX_BYTES;
    let mut fingerprints = Vec::new();
    for (index, id) in ids.iter().enumerate() {
        let remaining_docs = ids.len() - index;
        let bytes = remaining_bytes / remaining_docs;
        let spans = (MAX_SPANS - spans_scanned) / remaining_docs;
        let Some(bundle) = bounded_context(
            view,
            ReadingContextRequest {
                document_id: id.clone(),
                purpose: ContextPurpose::EntityExtraction,
                query: None,
                max_spans: spans as u16,
                max_chars: bytes as u32,
                include_footnotes: false,
                max_cursor: None,
            },
            bytes,
        )?
        else {
            continue;
        };
        evaluated_documents += 1;
        spans_scanned += bundle.spans().len();
        remaining_bytes -= evidence_bytes(&bundle);
        fingerprints.push((id, bundle.anchor().fingerprint().to_owned()));
        samples.extend(samples_from_bundle(view, &bundle).into_values());
    }
    let fingerprint = sha256(serde_json::to_vec(&fingerprints)?);
    let (ranked, pairs) = collect_mentions(samples);
    let entities: BTreeMap<_, _> = ranked
        .into_iter()
        .map(|(key, info)| {
            let canonical_name = info.preferred_name();
            let aliases = info
                .names
                .into_keys()
                .filter(|name| name != &canonical_name)
                .collect();
            let entity = KnowledgeEntity {
                id: deterministic_knowledge_entity_id(key.0, &key.1),
                entity_kind: key.0,
                canonical_name,
                name_norm: key.1.clone(),
                aliases,
                description: info.summary,
                updated_hlc: 0,
            };
            (key, entity)
        })
        .collect();
    let mut pairs: Vec<_> = pairs.into_iter().collect();
    pairs.sort_by(|a, b| b.1.count.cmp(&a.1.count).then_with(|| a.0.cmp(&b.0)));
    let mut edges = Vec::new();
    for ((lhs, rhs), pair) in pairs.into_iter().take(MAX_EDGES) {
        let from = &entities[&lhs];
        let to = &entities[&rhs];
        let relation = KnowledgeRelation::CoOccursWith;
        let (relation, from, to) = canonical_edge_key(relation, from.id.clone(), to.id.clone());
        edges.push(KnowledgeEdge {
            id: deterministic_knowledge_edge_id(relation, &from, &to),
            relation,
            from_entity_id: from,
            to_entity_id: to,
            strength_milli: knowledge_edge_strength(pair.anchors.len()),
            evidence: pair.anchors.into_iter().collect(),
            updated_hlc: 0,
        });
    }
    let mut proposals = Vec::new();
    let mut commands = Vec::new();
    let auto_confirm = req.auto_confirm && !entities.is_empty();
    let current_entities: BTreeMap<_, _> = if auto_confirm {
        view.list_knowledge_entities()?
            .into_iter()
            .map(|entity| (entity.id.clone(), entity))
            .collect()
    } else {
        BTreeMap::new()
    };
    let current_edges: BTreeMap<_, _> = if auto_confirm {
        view.list_knowledge_edges()?
            .into_iter()
            .map(|edge| (edge.id.clone(), edge))
            .collect()
    } else {
        BTreeMap::new()
    };
    let entity_count = entities.len();
    let edge_count = edges.len();
    for mut entity in entities.into_values() {
        proposals.push(view.insert_agent_proposal(
            AgentProposalKind::Entity,
            &serde_json::to_string(&entity)?,
            &fingerprint,
            ScanScope::Full,
        )?);
        if auto_confirm {
            if let Some(curated) = current_entities.get(&entity.id) {
                // Explicit auto-confirmation does not replace a curated label or description.
                let mut merged = curated.clone();
                merge_entity_fields(&mut merged, &entity);
                entity = merged;
            }
            commands.push(entity_upsert(entity));
        }
    }
    for mut edge in edges {
        proposals.push(view.insert_agent_proposal(
            AgentProposalKind::Edge,
            &serde_json::to_string(&edge)?,
            &fingerprint,
            ScanScope::Full,
        )?);
        if auto_confirm {
            if let Some(existing) = current_edges.get(&edge.id) {
                merge_edge_fields(&mut edge, existing);
            }
            commands.push(edge_upsert(edge));
        }
    }
    let head_seq = if commands.is_empty() {
        view.head_seq()?
    } else {
        let commit = view.commit_user_commands(&commands)?;
        for proposal in &proposals {
            view.set_agent_proposal_state(&proposal.id, AgentProposalState::Confirmed)?;
        }
        commit.head_seq
    };
    Ok(ExtractKnowledgeResponse {
        evaluated_documents,
        fenced_spans_scanned: spans_scanned,
        proposals_created: proposals.len(),
        committed_entities: if auto_confirm { entity_count } else { 0 },
        committed_edges: if auto_confirm { edge_count } else { 0 },
        head_seq,
    })
}

fn samples_from_bundle(
    view: &FencedStoreView<'_>,
    bundle: &FencedContextBundle,
) -> BTreeMap<String, Sample> {
    bundle
        .spans()
        .iter()
        .map(|span| {
            (
                span.span_id.clone(),
                Sample {
                    anchor: view.make_anchor_from_span(span),
                    excerpt: span.text.trim().chars().take(320).collect(),
                    terms: candidates(&span.text),
                    highlighted: false,
                },
            )
        })
        .collect()
}

fn candidates(value: &str) -> BTreeMap<EntityKey, Candidate> {
    static WORDS: OnceLock<Regex> = OnceLock::new();
    static QUOTES: OnceLock<Regex> = OnceLock::new();
    let words =
        WORDS.get_or_init(|| Regex::new(r"\p{L}[\p{L}\p{M}\p{N}'’-]*").expect("word pattern"));
    let quotes = QUOTES.get_or_init(|| {
        Regex::new(r"《([^》\r\n]{2,36})》|[「『“]([^」』”\r\n]{2,28})[」』”]")
            .expect("quotation pattern")
    });
    let mut terms = BTreeMap::new();
    let mut quoted = Vec::new();
    for cap in quotes.captures_iter(value).take(MAX_TERMS_PER_SPAN) {
        if let Some(matched) = cap.get(0) {
            quoted.push(matched.range());
        }
        let (kind, name) = if let Some(title) = cap.get(1) {
            (KnowledgeEntityKind::Work, title.as_str())
        } else {
            (
                KnowledgeEntityKind::Concept,
                cap.get(2).map_or("", |m| m.as_str()),
            )
        };
        add_candidate(&mut terms, kind, name, true);
    }
    let mut capitals = Vec::<&str>::new();
    let mut last_end = 0;
    for word in words.find_iter(value).take(512) {
        if quoted.iter().any(|range| range.contains(&word.start())) {
            continue;
        }
        let name = word.as_str().trim_matches(['\'', '’', '-']);
        let is_name = name.chars().next().is_some_and(char::is_uppercase)
            && !common_word(name)
            && name.chars().count() >= 2;
        let follows = !capitals.is_empty()
            && value[last_end..word.start()]
                .chars()
                .all(|c| matches!(c, ' ' | '\t'));
        if !is_name || !follows || capitals.len() == 4 {
            emit_proper_name(&mut terms, &mut capitals);
        }
        if is_name {
            capitals.push(name);
        } else if !common_word(name)
            && name.chars().all(|c| c.is_lowercase() || c == '-')
            && name.chars().count() >= 4
            && !tokenize_mixed(name).is_empty()
        {
            let salient = ["ism", "ity", "tion", "ment", "graphy", "polis", "ology"]
                .iter()
                .any(|ending| name.ends_with(ending));
            add_candidate(&mut terms, KnowledgeEntityKind::Concept, name, salient);
        }
        last_end = word.end();
    }
    emit_proper_name(&mut terms, &mut capitals);
    // Mixed-script tokens retain the surface spelling of CJK bigrams. Admit unquoted
    // candidates only after they recur in separate fenced sentences.
    for token in tokenize_mixed(value).into_iter().filter(|token| {
        token.chars().count() == 2
            && token.chars().all(|c| {
                matches!(c, '\u{3400}'..='\u{9fff}' | '\u{3040}'..='\u{30ff}' | '\u{ac00}'..='\u{d7af}')
                    && !"的了是在和与也就都着过はがをにの".contains(c)
            })
    }).take(128) {
        add_candidate(&mut terms, KnowledgeEntityKind::Concept, &token, false);
    }
    // Leave room for proper names and quoted concepts before generic lowercase words.
    let mut ranked: Vec<_> = terms.into_iter().collect();
    ranked.sort_by(|a, b| b.1.salient.cmp(&a.1.salient).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(MAX_TERMS_PER_SPAN);
    ranked.into_iter().collect()
}

fn emit_proper_name(terms: &mut BTreeMap<EntityKey, Candidate>, names: &mut Vec<&str>) {
    if names.is_empty() {
        return;
    }
    let name = names.join(" ");
    let kind = if names.last().is_some_and(|name| {
        matches!(
            *name,
            "University" | "Institute" | "Labs" | "Corporation" | "Company" | "Association"
        )
    }) {
        KnowledgeEntityKind::Org
    } else if names
        .last()
        .is_some_and(|name| matches!(*name, "City" | "River" | "Lake" | "Mountain" | "Island"))
    {
        KnowledgeEntityKind::Place
    } else if names.len() == 1 && name.chars().all(|c| !c.is_alphabetic() || c.is_uppercase()) {
        KnowledgeEntityKind::Term
    } else {
        KnowledgeEntityKind::Person
    };
    let name = name
        .strip_suffix("’s")
        .or_else(|| name.strip_suffix("'s"))
        .unwrap_or(&name);
    add_candidate(terms, kind, name, true);
    names.clear();
}

fn common_word(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "the"
            | "and"
            | "but"
            | "from"
            | "with"
            | "without"
            | "into"
            | "this"
            | "that"
            | "then"
            | "there"
            | "these"
            | "those"
            | "when"
            | "where"
            | "what"
            | "whose"
            | "which"
            | "why"
            | "how"
            | "for"
            | "they"
            | "could"
            | "would"
            | "went"
            | "also"
            | "only"
            | "first"
            | "last"
            | "other"
            | "some"
            | "said"
            | "says"
            | "here"
            | "chapter"
            | "book"
            | "after"
            | "before"
            | "once"
            | "such"
            | "while"
            | "same"
            | "every"
            | "have"
            | "doing"
            | "because"
            | "than"
            | "over"
            | "were"
            | "will"
            | "been"
            | "more"
            | "most"
            | "later"
            | "she"
            | "him"
            | "her"
            | "his"
            | "our"
            | "their"
            | "them"
            | "you"
            | "not"
    )
}

fn add_candidate(
    terms: &mut BTreeMap<EntityKey, Candidate>,
    kind: KnowledgeEntityKind,
    name: &str,
    salient: bool,
) {
    let name = name.trim();
    if name.chars().count() < 2 || name.chars().count() > 80 {
        return;
    }
    let normal = normalize_entity_name(name);
    if !normal.is_empty() {
        terms
            .entry((kind, normal))
            .and_modify(|term| {
                term.salient |= salient;
                if name < term.name.as_str() {
                    term.name = name.to_owned();
                }
            })
            .or_insert_with(|| Candidate {
                name: name.to_owned(),
                salient,
            });
    }
}

fn collect_mentions(mut samples: Vec<Sample>) -> (EntityRank, PairMap) {
    samples.sort_by(|a, b| a.anchor.cmp(&b.anchor));
    let mut mentions = BTreeMap::<EntityKey, Mentions>::new();
    for sample in &samples {
        for (key, term) in &sample.terms {
            let info = mentions.entry(key.clone()).or_default();
            *info.names.entry(term.name.clone()).or_default() += 1;
            info.count += 1;
            info.highlighted += u32::from(sample.highlighted);
            info.salient |= term.salient;
            if info.summary.is_empty() {
                info.summary = sample.excerpt.clone();
            }
            if info.anchors.len() < MAX_EVIDENCE {
                info.anchors.insert(sample.anchor.clone());
            }
        }
    }
    let mut ranked: Vec<_> = mentions
        .into_iter()
        .filter(|(_, info)| info.salient || info.count >= 2)
        .collect();
    ranked.sort_by(|a, b| {
        b.1.count
            .cmp(&a.1.count)
            .then_with(|| b.1.highlighted.cmp(&a.1.highlighted))
            .then_with(|| a.0.cmp(&b.0))
    });
    ranked.truncate(MAX_ENTITIES);
    let selected: BTreeSet<_> = ranked.iter().map(|(key, _)| key).collect();
    let mut pairs = PairMap::new();
    for sample in samples {
        let keys: Vec<_> = sample
            .terms
            .keys()
            .filter(|key| selected.contains(key))
            .take(MAX_TERMS_PER_SPAN)
            .collect();
        for (i, left) in keys.iter().enumerate() {
            for right in &keys[i + 1..] {
                let pair = pairs
                    .entry(((*left).clone(), (*right).clone()))
                    .or_default();
                pair.count += 1;
                if pair.anchors.len() < MAX_EVIDENCE {
                    pair.anchors.insert(sample.anchor.clone());
                }
            }
        }
    }
    (ranked, pairs)
}

pub fn validate_and_compile_proposed_command(
    view: &FencedStoreView<'_>,
    proposal_kind: AgentProposalKind,
    cmd: &ProposedDomainCommand,
    fence_fingerprint: &str,
    proposer_id: &str,
) -> LumiResult<ProposedDomainCommand> {
    validate_proposed_command(
        view,
        proposal_kind,
        cmd,
        fence_fingerprint,
        proposer_id,
        true,
    )
}

fn validate_proposed_command(
    view: &FencedStoreView<'_>,
    proposal_kind: AgentProposalKind,
    cmd: &ProposedDomainCommand,
    fence_fingerprint: &str,
    proposer_id: &str,
    validate_target_version: bool,
) -> LumiResult<ProposedDomainCommand> {
    if fence_fingerprint.trim().is_empty() || proposer_id.trim().is_empty() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Proposal requires non-empty fence_fingerprint and proposer_id",
        ));
    }

    match (proposal_kind, cmd) {
        (
            AgentProposalKind::Entity,
            ProposedDomainCommand::ProposeKnowledgeEntity {
                entity_kind,
                canonical_name,
                aliases,
                description,
                base_updated_hlc,
            },
        ) => {
            let clean_name = canonical_name.trim();
            if clean_name.is_empty()
                || clean_name.chars().count() > 160
                || clean_name.chars().any(char::is_control)
            {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Proposed entity canonical_name must be 1 to 160 printable characters",
                ));
            }
            let name_norm = normalize_entity_name(clean_name);
            if name_norm.is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Proposed entity canonical_name normalizes to empty string",
                ));
            }
            if description.len() > 8_192 {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Proposed entity description exceeds 8192 bytes",
                ));
            }
            let mut clean_aliases = BTreeSet::new();
            for alias in aliases {
                let a = alias.trim();
                if a.is_empty() || a == clean_name {
                    continue;
                }
                if a.chars().count() > 160 || a.chars().any(char::is_control) {
                    return Err(LumiError::new(
                        ErrorCode::ValidationFailed,
                        "Proposed entity alias must be printable and at most 160 characters",
                    ));
                }
                clean_aliases.insert(a.to_owned());
                if clean_aliases.len() > 32 {
                    return Err(LumiError::new(
                        ErrorCode::ValidationFailed,
                        "Proposed entity cannot include more than 32 aliases",
                    ));
                }
            }
            if validate_target_version && base_updated_hlc.is_some() {
                let id = deterministic_knowledge_entity_id(*entity_kind, &name_norm);
                let current = view.knowledge_entity_updated_hlc(&id)?;
                check_optimistic_hlc("Knowledge entity", *base_updated_hlc, current)?;
            }

            Ok(ProposedDomainCommand::ProposeKnowledgeEntity {
                entity_kind: *entity_kind,
                canonical_name: clean_name.to_owned(),
                aliases: clean_aliases.into_iter().collect(),
                description: description.trim().to_owned(),
                base_updated_hlc: *base_updated_hlc,
            })
        }
        (
            AgentProposalKind::Edge,
            ProposedDomainCommand::ProposeKnowledgeEdge {
                relation,
                from_entity_id,
                to_entity_id,
                strength_milli,
                evidence,
                base_updated_hlc,
            },
        ) => {
            let from_raw = from_entity_id.trim();
            let to_raw = to_entity_id.trim();
            if from_raw.is_empty()
                || to_raw.is_empty()
                || from_raw.len() > 128
                || to_raw.len() > 128
                || from_raw == to_raw
            {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Proposed edge requires two distinct non-empty entity IDs",
                ));
            }
            if *strength_milli > 1_000 {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Proposed edge strength_milli must be within 0..=1000",
                ));
            }
            if evidence.len() > 32 {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Proposed edge cannot include more than 32 evidence anchors",
                ));
            }
            let verified_evidence = verify_proposed_anchors(view, evidence)?;
            let (canon_rel, canon_from, canon_to) =
                canonical_edge_key(*relation, from_raw.to_owned(), to_raw.to_owned());
            if validate_target_version && base_updated_hlc.is_some() {
                let id = deterministic_knowledge_edge_id(canon_rel, &canon_from, &canon_to);
                let current = view.knowledge_edge_updated_hlc(&id)?;
                check_optimistic_hlc("Knowledge edge", *base_updated_hlc, current)?;
            }

            Ok(ProposedDomainCommand::ProposeKnowledgeEdge {
                relation: canon_rel,
                from_entity_id: canon_from,
                to_entity_id: canon_to,
                strength_milli: *strength_milli,
                evidence: verified_evidence,
                base_updated_hlc: *base_updated_hlc,
            })
        }
        (
            AgentProposalKind::Note,
            ProposedDomainCommand::ProposeSynthesisNote {
                title,
                note_kind,
                markdown,
                entity_ids,
                anchors,
            },
        ) => {
            let clean_title = title.trim();
            if clean_title.is_empty()
                || clean_title.chars().count() > 200
                || clean_title.chars().any(char::is_control)
            {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Proposed synthesis note title must be 1 to 200 printable characters",
                ));
            }
            let clean_md = markdown.trim();
            if clean_md.is_empty() || clean_md.len() > 65_536 {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Proposed synthesis note markdown must be 1 to 65536 bytes",
                ));
            }
            let mut clean_entities = BTreeSet::new();
            for eid in entity_ids {
                let t = eid.trim();
                if t.is_empty() {
                    continue;
                }
                if t.len() > 128 || t.chars().any(char::is_control) {
                    return Err(LumiError::new(
                        ErrorCode::ValidationFailed,
                        "Proposed synthesis note contains invalid entity_id",
                    ));
                }
                clean_entities.insert(t.to_owned());
                if clean_entities.len() > 64 {
                    return Err(LumiError::new(
                        ErrorCode::ValidationFailed,
                        "Proposed synthesis note cannot reference more than 64 entities",
                    ));
                }
            }
            if anchors.len() > 64 {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Proposed synthesis note cannot include more than 64 citation anchors",
                ));
            }
            let verified_anchors = verify_proposed_anchors(view, anchors)?;

            Ok(ProposedDomainCommand::ProposeSynthesisNote {
                title: clean_title.to_owned(),
                note_kind: *note_kind,
                markdown: clean_md.to_owned(),
                entity_ids: clean_entities.into_iter().collect(),
                anchors: verified_anchors,
            })
        }
        (AgentProposalKind::Annotation, ProposedDomainCommand::ProposeAnnotation { .. }) => {
            view.validate_proposed_annotation(cmd, None)
        }
        (AgentProposalKind::VocabCard, ProposedDomainCommand::ProposeVocabCard { .. }) => {
            view.validate_proposed_vocab_card(cmd, None)
        }
        _ => Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Proposal payload has an incompatible command type",
        )),
    }
}

pub fn confirm_agent_proposal(
    view: &FencedStoreView<'_>,
    proposal_id: &str,
) -> LumiResult<CommitBatchResponse> {
    let proposal = view
        .get_agent_proposal(proposal_id)?
        .ok_or_else(|| LumiError::new(ErrorCode::NotFound, "Agent proposal not found"))?;
    match proposal.state {
        AgentProposalState::Confirmed => {
            return Ok(CommitBatchResponse {
                head_seq: view.head_seq()?,
                applied_events: Vec::new(),
            })
        }
        AgentProposalState::Discarded => {
            return Err(LumiError::new(
                ErrorCode::Conflict,
                "Agent proposal was discarded",
            ))
        }
        AgentProposalState::Draft | AgentProposalState::NeedsConfirmation => {}
    }
    let (command, target_cas) = proposal_command(view, &proposal)?;
    view.confirm_agent_proposal_atomic(proposal_id, &command, target_cas)
}

fn decode_typed_proposed_command(
    proposal_kind: AgentProposalKind,
    payload: serde_json::Value,
) -> LumiResult<ProposedDomainCommand> {
    let cmd: ProposedDomainCommand = serde_json::from_value(payload).map_err(|_| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            "Unsupported or invalid proposed command payload",
        )
    })?;
    let kind_matches = matches!(
        (proposal_kind, &cmd),
        (
            AgentProposalKind::Entity,
            ProposedDomainCommand::ProposeKnowledgeEntity { .. }
        ) | (
            AgentProposalKind::Edge,
            ProposedDomainCommand::ProposeKnowledgeEdge { .. }
        ) | (
            AgentProposalKind::Note,
            ProposedDomainCommand::ProposeSynthesisNote { .. }
        ) | (
            AgentProposalKind::Annotation,
            ProposedDomainCommand::ProposeAnnotation { .. }
        ) | (
            AgentProposalKind::VocabCard,
            ProposedDomainCommand::ProposeVocabCard { .. }
        )
    );
    if !kind_matches {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Proposal payload has an incompatible command type",
        ));
    }
    Ok(cmd)
}

fn proposal_command(
    view: &FencedStoreView<'_>,
    proposal: &AgentProposal,
) -> LumiResult<(DomainCommand, ProposalTargetCas)> {
    let mut payload: serde_json::Value = serde_json::from_str(&proposal.payload_json)?;
    if payload.get("op").is_some() {
        let proposed = decode_typed_proposed_command(proposal.proposal_kind, payload)?;
        // Revalidate the content without rebasing the target version. The pending state and
        // target are checked in the same transaction as the domain write.
        let validated = validate_proposed_command(
            view,
            proposal.proposal_kind,
            &proposed,
            &proposal.fence_fingerprint,
            &proposal.proposer_id,
            false,
        )?;
        let now = Utc::now().timestamp_millis();
        return match validated {
            ProposedDomainCommand::ProposeKnowledgeEntity {
                entity_kind,
                canonical_name,
                aliases,
                description,
                base_updated_hlc,
            } => {
                let name_norm = normalize_entity_name(&canonical_name);
                let id = deterministic_knowledge_entity_id(entity_kind, &name_norm);
                let target_cas = base_updated_hlc.map_or(ProposalTargetCas::None, |expected_hlc| {
                    ProposalTargetCas::Entity {
                        id: id.clone(),
                        expected_hlc,
                    }
                });
                Ok((
                    DomainCommand::UpsertKnowledgeEntity {
                        id,
                        entity_kind,
                        canonical_name,
                        name_norm,
                        aliases,
                        description,
                    },
                    target_cas,
                ))
            }
            ProposedDomainCommand::ProposeKnowledgeEdge {
                relation,
                from_entity_id,
                to_entity_id,
                strength_milli,
                evidence,
                base_updated_hlc,
            } => {
                let (rel, from, to) = canonical_edge_key(relation, from_entity_id, to_entity_id);
                let id = deterministic_knowledge_edge_id(rel, &from, &to);
                let target_cas = base_updated_hlc.map_or(ProposalTargetCas::None, |expected_hlc| {
                    ProposalTargetCas::Edge {
                        id: id.clone(),
                        expected_hlc,
                    }
                });
                Ok((
                    DomainCommand::UpsertKnowledgeEdge {
                        id,
                        relation: rel,
                        from_entity_id: from,
                        to_entity_id: to,
                        strength_milli,
                        evidence,
                    },
                    target_cas,
                ))
            }
            ProposedDomainCommand::ProposeSynthesisNote {
                title,
                note_kind,
                markdown,
                entity_ids,
                anchors,
            } => Ok((
                DomainCommand::SaveSynthesisNote {
                    id: format!("sn_{}", Uuid::now_v7()),
                    title,
                    note_kind,
                    markdown,
                    entity_ids,
                    anchors,
                    provenance: Some(AgentProvenance {
                        agent_id: proposal.proposer_id.clone(),
                        model_id: proposal.proposer_kind.as_str().to_owned(),
                        fence_fingerprint: proposal.fence_fingerprint.clone(),
                        generated_at: proposal.created_at,
                        confirmed_at: Some(now),
                    }),
                },
                ProposalTargetCas::None,
            )),
            cmd @ ProposedDomainCommand::ProposeAnnotation { .. } => {
                let minted_id = format!("ann_{}", Uuid::now_v7());
                let command = view.compile_proposed_annotation_to_domain(cmd, minted_id)?;
                Ok((command, ProposalTargetCas::None))
            }
            cmd @ ProposedDomainCommand::ProposeVocabCard { .. } => {
                let minted_id = format!("vc_{}", Uuid::now_v7());
                let fsrs = initial_fsrs_state(now);
                let command = view.compile_proposed_vocab_to_domain(cmd, minted_id, fsrs)?;
                Ok((command, ProposalTargetCas::None))
            }
        };
    }

    // Legacy M4 proposal payloads (no `"op"` tag): entity/edge/synthesis-note & declarative plugin note.
    let (mut command, target_cas) = if proposal.proposal_kind == AgentProposalKind::Note
        && payload.get("source").and_then(serde_json::Value::as_str) == Some("plugin")
    {
        (
            plugin_note_command(proposal, payload)?,
            ProposalTargetCas::None,
        )
    } else {
        if let Some(record) = payload.as_object_mut() {
            record.entry("updated_hlc").or_insert(0.into());
        }
        match proposal.proposal_kind {
            AgentProposalKind::Entity => {
                let entity: KnowledgeEntity = serde_json::from_value(payload)?;
                let target_cas = if entity.updated_hlc == 0 {
                    ProposalTargetCas::LegacyUnversioned {
                        created_at: proposal.created_at,
                    }
                } else {
                    ProposalTargetCas::Entity {
                        id: entity.id.clone(),
                        expected_hlc: entity.updated_hlc,
                    }
                };
                (entity_upsert(entity), target_cas)
            }
            AgentProposalKind::Edge => {
                let edge: KnowledgeEdge = serde_json::from_value(payload)?;
                let target_cas = if edge.updated_hlc == 0 {
                    ProposalTargetCas::LegacyUnversioned {
                        created_at: proposal.created_at,
                    }
                } else {
                    ProposalTargetCas::Edge {
                        id: edge.id.clone(),
                        expected_hlc: edge.updated_hlc,
                    }
                };
                (edge_upsert(edge), target_cas)
            }
            AgentProposalKind::Note => {
                let mut note: SynthesisNote = serde_json::from_value(payload)?;
                if proposal.proposer_kind != AgentProposerKind::Synthesis {
                    // Never allow non-synthesis legacy note payloads to choose an existing note ID.
                    note.id = format!("sn_{}", Uuid::now_v7());
                }
                (note_upsert(note), ProposalTargetCas::None)
            }
            AgentProposalKind::Annotation | AgentProposalKind::VocabCard => {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Annotation and VocabCard proposals require typed ProposedDomainCommand payload",
                ))
            }
        }
    };

    if let (AgentProposalKind::Note, DomainCommand::SaveSynthesisNote { provenance, .. }) =
        (proposal.proposal_kind, &mut command)
    {
        let provenance = provenance.get_or_insert_with(|| AgentProvenance {
            agent_id: AGENT_ID.into(),
            model_id: LOCAL_PROVIDER.into(),
            fence_fingerprint: proposal.fence_fingerprint.clone(),
            generated_at: proposal.created_at,
            confirmed_at: None,
        });
        provenance.confirmed_at = Some(Utc::now().timestamp_millis());
    }
    Ok((command, target_cas))
}

fn check_optimistic_hlc(
    label: &str,
    expected: Option<i64>,
    current: Option<i64>,
) -> LumiResult<()> {
    let Some(exp) = expected else {
        return Ok(());
    };
    match current {
        Some(cur) if exp > 0 && cur == exp => Ok(()),
        Some(cur) => Err(LumiError::new(
            ErrorCode::Conflict,
            format!("{label} was modified concurrently (expected updated_hlc {exp}, found {cur})"),
        )),
        None if exp == 0 => Ok(()),
        None => Err(LumiError::new(
            ErrorCode::Conflict,
            format!("{label} does not exist for expected updated_hlc {exp}"),
        )),
    }
}

fn verify_proposed_anchors(
    view: &FencedStoreView<'_>,
    anchors: &[CitationAnchor],
) -> LumiResult<Vec<CitationAnchor>> {
    let mut cache = BTreeMap::new();
    let mut out = BTreeSet::new();
    for cit in anchors {
        let doc_id = cit.document_id.trim();
        if doc_id.is_empty() || cit.char_start > cit.char_end {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Citation anchor requires non-empty document_id and char_start <= char_end",
            ));
        }
        if !cache.contains_key(doc_id) {
            let resolved = view.resolve_anchor(doc_id, None).map_err(|_| {
                LumiError::new(
                    ErrorCode::SpoilerFenceViolation,
                    "Citation anchor is outside the current spoiler fence or could not be verified",
                )
            })?;
            cache.insert(doc_id.to_owned(), resolved);
        }
        let fence = &cache[doc_id];
        let mut stmts = vec![CitedStatement {
            text: cit.quote_prefix.clone(),
            anchors: vec![cit.clone()],
            state: CitationState::Unresolvable,
        }];
        view.verify_citations(fence, true, &mut stmts)?;
        let Some(verified) = stmts
            .into_iter()
            .next()
            .filter(|s| s.state == CitationState::Verified)
            .and_then(|s| s.anchors.into_iter().next())
        else {
            return Err(LumiError::new(
                ErrorCode::SpoilerFenceViolation,
                "Citation anchor is outside the current spoiler fence or could not be verified",
            ));
        };
        out.insert(verified);
    }
    Ok(out.into_iter().collect())
}

fn plugin_note_command(
    proposal: &AgentProposal,
    payload: serde_json::Value,
) -> LumiResult<DomainCommand> {
    #[derive(serde::Deserialize)]
    struct PluginDraft {
        plugin_id: String,
        contribution_id: Option<String>,
        body: String,
    }
    let draft: PluginDraft = serde_json::from_value(payload)?;
    let title = draft
        .contribution_id
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&draft.plugin_id);
    Ok(DomainCommand::SaveSynthesisNote {
        id: format!("plugin_note_{}", &sha256(&proposal.id)[..24]),
        title: title.to_owned(),
        note_kind: SynthesisNoteKind::Synthesis,
        markdown: draft.body,
        entity_ids: Vec::new(),
        anchors: Vec::new(),
        provenance: Some(AgentProvenance {
            agent_id: draft.plugin_id,
            model_id: "declarative".into(),
            fence_fingerprint: proposal.fence_fingerprint.clone(),
            generated_at: proposal.created_at,
            confirmed_at: None,
        }),
    })
}

pub fn discard_agent_proposal(view: &FencedStoreView<'_>, proposal_id: &str) -> LumiResult<bool> {
    view.discard_agent_proposal_cas(proposal_id)
}

pub fn merge_knowledge_entity(
    view: &FencedStoreView<'_>,
    req: &MergeKnowledgeEntityRequest,
) -> LumiResult<CommitBatchResponse> {
    let canonical = req.new_canonical_name.trim();
    let normal = normalize_entity_name(canonical);
    if normal.is_empty() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Entity name must not be empty",
        ));
    }
    let entities = view.list_knowledge_entities()?;
    let old = entities
        .iter()
        .find(|entity| entity.id == req.old_entity_id)
        .ok_or_else(|| LumiError::new(ErrorCode::NotFound, "Knowledge entity not found"))?;
    let new_id = deterministic_knowledge_entity_id(old.entity_kind, &normal);
    let mut merged = KnowledgeEntity {
        id: new_id.clone(),
        entity_kind: old.entity_kind,
        canonical_name: canonical.to_owned(),
        name_norm: normal,
        aliases: req.extra_aliases.clone().unwrap_or_default(),
        description: String::new(),
        updated_hlc: 0,
    };
    if let Some(target) = entities.iter().find(|entity| entity.id == new_id) {
        merge_entity_fields(&mut merged, target);
    }
    merge_entity_fields(&mut merged, old);
    let mut commands = vec![entity_upsert(merged)];
    if old.id == new_id {
        return view.commit_user_commands(&commands);
    }

    let mut replacements = BTreeMap::<EdgeKey, KnowledgeEdge>::new();
    let mut outgoing_deletes = Vec::new();
    let mut survivors = BTreeMap::new();
    for edge in view.list_knowledge_edges()? {
        let (from, to) = (&edge.from_entity_id, &edge.to_entity_id);
        if from != &old.id && to != &old.id {
            survivors.insert((edge.relation, from.clone(), to.clone()), edge);
            continue;
        }
        let (relation, from, to) = canonical_edge_key(
            edge.relation,
            if from == &old.id {
                new_id.clone()
            } else {
                from.clone()
            },
            if to == &old.id {
                new_id.clone()
            } else {
                to.clone()
            },
        );
        outgoing_deletes.push(DomainCommand::DeleteKnowledgeEdge {
            id: edge.id.clone(),
            relation: edge.relation,
            from_entity_id: edge.from_entity_id.clone(),
            to_entity_id: edge.to_entity_id.clone(),
        });
        if from != to {
            let mut moved = edge;
            moved.id = deterministic_knowledge_edge_id(relation, &from, &to);
            moved.from_entity_id = from.clone();
            moved.to_entity_id = to.clone();
            replacements
                .entry((relation, from, to))
                .and_modify(|existing| merge_edge_fields(existing, &moved))
                .or_insert(moved);
        }
    }
    for (key, mut edge) in replacements {
        if let Some(existing) = survivors.get(&key) {
            merge_edge_fields(&mut edge, existing);
        }
        commands.push(edge_upsert(edge));
    }
    commands.extend(outgoing_deletes);
    for mut note in view.list_synthesis_notes()? {
        if note.entity_ids.contains(&old.id) {
            let mut seen = BTreeSet::new();
            for id in &mut note.entity_ids {
                if id == &old.id {
                    id.clone_from(&new_id);
                }
            }
            note.entity_ids.retain(|id| seen.insert(id.clone()));
            commands.push(note_upsert(note));
        }
    }
    commands.push(DomainCommand::DeleteKnowledgeEntity { id: old.id.clone() });
    view.commit_user_commands(&commands)
}

fn canonical_edge_key(relation: KnowledgeRelation, mut from: String, mut to: String) -> EdgeKey {
    if relation.is_symmetric() && from > to {
        std::mem::swap(&mut from, &mut to);
    }
    (relation, from, to)
}

fn merge_entity_fields(target: &mut KnowledgeEntity, source: &KnowledgeEntity) {
    target.aliases.push(source.canonical_name.clone());
    target.aliases.extend(source.aliases.iter().cloned());
    target.aliases = std::mem::take(&mut target.aliases)
        .into_iter()
        .map(|alias| alias.trim().to_owned())
        .filter(|alias| !alias.is_empty() && alias != &target.canonical_name)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if target.description.trim().is_empty() {
        target.description.clone_from(&source.description);
    }
}

fn merge_edge_fields(target: &mut KnowledgeEdge, source: &KnowledgeEdge) {
    target.strength_milli = target.strength_milli.max(source.strength_milli);
    let mut evidence: BTreeSet<_> = std::mem::take(&mut target.evidence).into_iter().collect();
    evidence.extend(source.evidence.iter().cloned());
    target.evidence = evidence.into_iter().collect();
}

fn entity_upsert(entity: KnowledgeEntity) -> DomainCommand {
    DomainCommand::UpsertKnowledgeEntity {
        id: entity.id,
        entity_kind: entity.entity_kind,
        canonical_name: entity.canonical_name,
        name_norm: entity.name_norm,
        aliases: entity.aliases,
        description: entity.description,
    }
}

fn edge_upsert(edge: KnowledgeEdge) -> DomainCommand {
    DomainCommand::UpsertKnowledgeEdge {
        id: edge.id,
        relation: edge.relation,
        from_entity_id: edge.from_entity_id,
        to_entity_id: edge.to_entity_id,
        strength_milli: edge.strength_milli,
        evidence: edge.evidence,
    }
}

fn note_upsert(note: SynthesisNote) -> DomainCommand {
    DomainCommand::SaveSynthesisNote {
        id: note.id,
        title: note.title,
        note_kind: note.note_kind,
        markdown: note.markdown,
        entity_ids: note.entity_ids,
        anchors: note.anchors,
        provenance: note.provenance,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_names_and_quoted_concepts_without_case_folding_the_display_name() {
        let terms = candidates("Alice and Sherlock Holmes read 《自然哲学》. 这是「量子纠缠」。");
        for (kind, name) in [
            (KnowledgeEntityKind::Person, "Alice"),
            (KnowledgeEntityKind::Person, "Sherlock Holmes"),
            (KnowledgeEntityKind::Work, "自然哲学"),
            (KnowledgeEntityKind::Concept, "量子纠缠"),
        ] {
            assert_eq!(terms[&(kind, normalize_entity_name(name))].name, name);
        }
    }

    #[test]
    fn confirmation_payload_cannot_dispatch_an_unrelated_operation() {
        for raw in [
            r#"{"op":"delete_knowledge_entity","id":"entity"}"#,
            r#"{"op":"set_document_state","document_id":"doc-1","is_read":true}"#,
            r#"{"op":"save_synthesis_note","id":"user_note","title":"hijack","note_kind":"synthesis","markdown":"x"}"#,
            r#"{"op":"save_annotation","id":"user_ann","document_id":"doc-1","chapter_index":0}"#,
        ] {
            let payload: serde_json::Value = serde_json::from_str(raw).unwrap();
            assert_eq!(
                decode_typed_proposed_command(AgentProposalKind::Note, payload)
                    .unwrap_err()
                    .code(),
                ErrorCode::ValidationFailed,
                "must reject raw domain op: {raw}"
            );
        }
    }
}
