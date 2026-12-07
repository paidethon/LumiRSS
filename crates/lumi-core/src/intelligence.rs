//! On-device story intelligence: mixed-script tokens, SimHash, cross-source clustering,
//! and an anti-bubble reranker.
//!
//! Every function is pure and deterministic. Token hashes use FNV-1a followed by SplitMix64
//! (never `std::collections::hash_map::DefaultHasher`, which is salted per process). Maps and
//! sets are `BTreeMap` / `BTreeSet`, and every returned score is finite.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use crate::models::{StoryClusterSummary, StoryDuplicateItem};

const MAX_TOKEN_SCAN_CHARS: usize = 32_768;
const BODY_SIMHASH_TOKENS: usize = 400;
const TITLE_SIMHASH_WEIGHT: i32 = 3;
const BODY_SIMHASH_WEIGHT: i32 = 1;
const STORY_WINDOW_MS: u64 = 72 * 3_600 * 1_000;
const HAMMING_MATCH_MAX: u32 = 12;
const TITLE_OR_LEAD_JACCARD_MIN: f64 = 0.28;
const TITLE_JACCARD_MIN: f64 = 0.55;
const LEAD_TOKEN_CAP: usize = 40;
const TFIDF_TERMS_PER_DOC: usize = 64;
const NOVELTY_TOP_TERMS: usize = 10;
const RECENCY_HALF_LIFE_MS: f64 = 36.0 * 3_600.0 * 1_000.0;
const SOURCE_DIVERSITY_BASE: f64 = 0.72;
const DEPTH_CHAR_MIN: usize = 40;
const DEPTH_CHAR_MAX: usize = 12_000;
const SCORE_ROUND_SCALE: f64 = 1_000_000.0;

const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// One document the clustering and reranking passes can score without touching SQLite.
#[derive(Debug, Clone)]
pub struct RankableDocument {
    pub id: String,
    pub source_id: Option<String>,
    pub source_title: Option<String>,
    pub canonical_url: Option<String>,
    pub title: String,
    pub summary: String,
    pub plain_text: String,
    pub published_at: i64,
    pub is_read: bool,
    pub is_starred: bool,
    pub simhash: Option<u64>,
}

/// A cluster lead in the caller's original order, plus any other-source copies folded into it.
#[derive(Debug, Clone)]
pub struct ClusteredDocumentEntry {
    pub lead_id: String,
    pub cluster: Option<StoryClusterSummary>,
}

/// Hybrid CJK character bigrams and a lightweight Latin stemmer.
///
/// Contiguous CJK runs (CJK Unified, Extension A, Hiragana, Katakana, Hangul syllables) emit
/// overlapping bigrams. A run of one character is kept so short CJK terms still index.
/// Contiguous ASCII/Latin alphanumeric runs are lowercased, then dropped when they are a
/// pure number shorter than 2 characters or a common English stopword, then stemmed.
/// Scanning stops after the first 32_768 scalar values.
pub fn tokenize_mixed(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().take(MAX_TOKEN_SCAN_CHARS).collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if is_cjk(ch) {
            let start = index;
            index += 1;
            while index < chars.len() && is_cjk(chars[index]) {
                index += 1;
            }
            push_cjk_bigrams(&chars[start..index], &mut tokens);
        } else if is_latin_alnum(ch) {
            let start = index;
            index += 1;
            while index < chars.len() && is_latin_alnum(chars[index]) {
                index += 1;
            }
            push_latin_token(&chars[start..index], &mut tokens);
        } else {
            index += 1;
        }
    }
    tokens
}

/// 64-bit SimHash. Title tokens have weight 3. The first 400 body tokens have weight 1.
pub fn compute_document_simhash(title: &str, plain_text: &str) -> u64 {
    let mut accumulator = [0i32; 64];
    for token in tokenize_mixed(title) {
        accumulate_simhash(&mut accumulator, &token, TITLE_SIMHASH_WEIGHT);
    }
    for token in tokenize_mixed(plain_text)
        .into_iter()
        .take(BODY_SIMHASH_TOKENS)
    {
        accumulate_simhash(&mut accumulator, &token, BODY_SIMHASH_WEIGHT);
    }
    let mut hash = 0u64;
    for (bit, weight) in accumulator.iter().enumerate() {
        if *weight > 0 {
            hash |= 1u64 << bit;
        }
    }
    hash
}

/// Population count of the bitwise difference.
pub fn hamming_distance_u64(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// Fold same-event reports from other sources into the first matching document.
///
/// A later document joins the lead when the sources differ (both missing source ids still
/// differ when the document ids differ), `published_at` is within 72 hours of the lead, and
/// either `(hamming <= 12 AND title-or-lead Jaccard >= 0.28)` or title Jaccard is at least 0.55.
/// Duplicates are ordered by `published_at` descending, then `document_id` ascending, and are
/// removed from the top-level list. Same-source items never collapse.
pub fn cluster_cross_source_stories(docs: &[RankableDocument]) -> Vec<ClusteredDocumentEntry> {
    let prepared: Vec<PreparedDoc<'_>> = docs.iter().map(PreparedDoc::from_document).collect();
    let mut consumed = vec![false; prepared.len()];
    let mut entries = Vec::new();

    for lead_index in 0..prepared.len() {
        if consumed[lead_index] {
            continue;
        }
        consumed[lead_index] = true;
        let lead = &prepared[lead_index];
        let mut duplicates = Vec::new();

        for other_index in (lead_index + 1)..prepared.len() {
            if consumed[other_index] {
                continue;
            }
            let other = &prepared[other_index];
            if !different_sources(lead.doc, other.doc) {
                continue;
            }
            if !within_story_window(lead.doc.published_at, other.doc.published_at) {
                continue;
            }
            if !stories_match(lead, other) {
                continue;
            }
            consumed[other_index] = true;
            duplicates.push(duplicate_item(other.doc));
        }

        duplicates.sort_by(|left, right| {
            right
                .published_at
                .cmp(&left.published_at)
                .then_with(|| left.document_id.cmp(&right.document_id))
        });

        let cluster = if duplicates.is_empty() {
            None
        } else {
            let duplicate_count = duplicates.len();
            Some(StoryClusterSummary {
                cluster_id: format!("cluster_{}", lead.doc.id),
                duplicate_count,
                duplicates,
            })
        };

        entries.push(ClusteredDocumentEntry {
            lead_id: lead.doc.id.clone(),
            cluster,
        });
    }

    entries
}

/// Deterministic anti-bubble rerank. Returns `(document_id, score)` best-first.
///
/// Corpus IDF is `ln((N + 1) / (df + 1)) + 1` over `docs`. Each document becomes an L2-normalized
/// TF-IDF vector of its top 64 terms. The interest centroid is the mean of `starred_corpus`, or
/// of starred rows inside `docs` when that corpus is empty.
///
/// The unit blend is `0.22 * cosine + 0.33 * novelty + 0.25 * source_volume_decay + 0.20 * recency`
/// when a centroid exists. With no starred items, the 0.22 interest weight is split evenly onto
/// novelty and source-volume decay. Long-form depth — `(chars.clamp(40, 12_000) / 1200).ln_1p()`
/// capped at 2.2 — multiplies that blend so essays outrank one-line stubs. A greedy pass then
/// multiplies a candidate by `0.72 ^ already_emitted_from_same_source`.
///
/// Scores are finite and rounded into `[0.0, 100.0]`. Ties break by score descending,
/// `published_at` descending, then id descending.
pub fn rerank_anti_bubble(
    docs: &[RankableDocument],
    starred_corpus: &[RankableDocument],
    now_ms: i64,
) -> Vec<(String, f64)> {
    if docs.is_empty() {
        return Vec::new();
    }

    let doc_tokens: Vec<Vec<String>> = docs.iter().map(document_tokens).collect();
    let idf = corpus_idf(&doc_tokens);
    let default_idf = ((docs.len() as f64) + 1.0).ln() + 1.0;
    let vectors: Vec<BTreeMap<String, f64>> = doc_tokens
        .iter()
        .map(|tokens| tfidf_vector(tokens, &idf, default_idf))
        .collect();
    let centroid = interest_centroid(docs, starred_corpus, &idf, default_idf);
    let has_centroid = !centroid.is_empty();

    let mut source_counts: BTreeMap<String, usize> = BTreeMap::new();
    let source_keys: Vec<String> = docs.iter().map(source_bucket).collect();
    for key in &source_keys {
        *source_counts.entry(key.clone()).or_insert(0) += 1;
    }

    let base_scores: Vec<f64> = docs
        .iter()
        .enumerate()
        .map(|(index, doc)| {
            let source_count = source_counts.get(&source_keys[index]).copied().unwrap_or(1);
            let cosine = if has_centroid {
                cosine_similarity(&vectors[index], &centroid)
            } else {
                0.0
            };
            let blend = alignment_blend(
                cosine,
                novelty_score(&vectors[index]),
                source_volume_decay(source_count),
                recency_decay(doc.published_at, now_ms),
                has_centroid,
            );
            finite_score(blend * depth_score(&doc.plain_text))
        })
        .collect();

    let mut remaining: Vec<usize> = (0..docs.len()).collect();
    let mut emitted: BTreeMap<String, u32> = BTreeMap::new();
    let mut ranked = Vec::with_capacity(docs.len());

    while !remaining.is_empty() {
        let mut best_pos = 0usize;
        let mut best_adjusted = adjusted_score(
            base_scores[remaining[0]],
            emitted
                .get(&source_keys[remaining[0]])
                .copied()
                .unwrap_or(0),
        );
        for pos in 1..remaining.len() {
            let candidate = remaining[pos];
            let adjusted = adjusted_score(
                base_scores[candidate],
                emitted.get(&source_keys[candidate]).copied().unwrap_or(0),
            );
            if prefer_candidate(
                adjusted,
                &docs[candidate],
                best_adjusted,
                &docs[remaining[best_pos]],
            ) {
                best_pos = pos;
                best_adjusted = adjusted;
            }
        }

        let chosen = remaining.swap_remove(best_pos);
        let key = source_keys[chosen].clone();
        let already = emitted.get(&key).copied().unwrap_or(0);
        let score = finite_score(adjusted_score(base_scores[chosen], already));
        *emitted.entry(key).or_insert(0) = already.saturating_add(1);
        ranked.push((docs[chosen].id.clone(), score));
    }

    ranked
}

struct PreparedDoc<'a> {
    doc: &'a RankableDocument,
    simhash: u64,
    title_terms: BTreeSet<String>,
    lead_terms: BTreeSet<String>,
}

impl<'a> PreparedDoc<'a> {
    fn from_document(doc: &'a RankableDocument) -> Self {
        let title_terms = tokenize_mixed(&doc.title).into_iter().collect();
        Self {
            doc,
            simhash: doc.simhash.unwrap_or_else(|| computed_simhash(doc)),
            title_terms,
            lead_terms: title_or_lead_terms(doc),
        }
    }
}

fn computed_simhash(doc: &RankableDocument) -> u64 {
    if doc.plain_text.is_empty() {
        compute_document_simhash(&doc.title, &doc.summary)
    } else {
        compute_document_simhash(&doc.title, &doc.plain_text)
    }
}

fn title_or_lead_terms(doc: &RankableDocument) -> BTreeSet<String> {
    let mut terms: BTreeSet<String> = tokenize_mixed(&doc.title).into_iter().collect();
    if !extend_lead_terms(&mut terms, &doc.summary) {
        extend_lead_terms(&mut terms, &doc.plain_text);
    }
    terms
}

fn extend_lead_terms(terms: &mut BTreeSet<String>, text: &str) -> bool {
    let mut added = false;
    for token in tokenize_mixed(text).into_iter().take(LEAD_TOKEN_CAP) {
        terms.insert(token);
        added = true;
    }
    added
}

fn different_sources(left: &RankableDocument, right: &RankableDocument) -> bool {
    match (&left.source_id, &right.source_id) {
        (Some(left_source), Some(right_source)) => left_source != right_source,
        (None, None) => left.id != right.id,
        _ => true,
    }
}

fn within_story_window(left: i64, right: i64) -> bool {
    left.abs_diff(right) <= STORY_WINDOW_MS
}

fn stories_match(left: &PreparedDoc<'_>, right: &PreparedDoc<'_>) -> bool {
    let hamming = hamming_distance_u64(left.simhash, right.simhash);
    let title_jaccard = jaccard(&left.title_terms, &right.title_terms);
    let lead_jaccard = jaccard(&left.lead_terms, &right.lead_terms);
    (hamming <= HAMMING_MATCH_MAX && lead_jaccard >= TITLE_OR_LEAD_JACCARD_MIN)
        || title_jaccard >= TITLE_JACCARD_MIN
}

fn jaccard(left: &BTreeSet<String>, right: &BTreeSet<String>) -> f64 {
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let intersection = left.intersection(right).count() as f64;
    let union = left.union(right).count() as f64;
    if union == 0.0 {
        return 0.0;
    }
    let score = intersection / union;
    if score.is_finite() {
        score
    } else {
        0.0
    }
}

fn duplicate_item(doc: &RankableDocument) -> StoryDuplicateItem {
    StoryDuplicateItem {
        document_id: doc.id.clone(),
        source_id: doc.source_id.clone(),
        source_title: doc.source_title.clone(),
        title: doc.title.clone(),
        canonical_url: doc.canonical_url.clone(),
        published_at: doc.published_at,
    }
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch,
        '\u{4E00}'..='\u{9FFF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{AC00}'..='\u{D7AF}'
    )
}

fn is_latin_alnum(ch: char) -> bool {
    if ch.is_ascii_alphanumeric() {
        return true;
    }
    matches!(
        ch,
        '\u{00C0}'..='\u{00D6}'
            | '\u{00D8}'..='\u{00F6}'
            | '\u{00F8}'..='\u{00FF}'
            | '\u{0100}'..='\u{017F}'
            | '\u{0180}'..='\u{024F}'
            | '\u{1E00}'..='\u{1EFF}'
    )
}

fn push_cjk_bigrams(run: &[char], tokens: &mut Vec<String>) {
    if run.len() == 1 {
        tokens.push(run[0].to_string());
        return;
    }
    for pair in run.windows(2) {
        let mut bigram = String::new();
        bigram.push(pair[0]);
        bigram.push(pair[1]);
        tokens.push(bigram);
    }
}

fn push_latin_token(run: &[char], tokens: &mut Vec<String>) {
    let lower: String = run.iter().collect::<String>().to_lowercase();
    if is_short_numeric(&lower) || is_stopword(&lower) {
        return;
    }
    tokens.push(stem_latin(&lower));
}

fn is_short_numeric(token: &str) -> bool {
    let mut digits = 0usize;
    for ch in token.chars() {
        if !ch.is_ascii_digit() {
            return false;
        }
        digits += 1;
        if digits >= 2 {
            return false;
        }
    }
    digits == 1
}

fn is_stopword(token: &str) -> bool {
    matches!(
        token,
        "the"
            | "and"
            | "for"
            | "with"
            | "that"
            | "this"
            | "from"
            | "are"
            | "was"
            | "were"
            | "have"
            | "has"
            | "had"
            | "not"
            | "but"
            | "you"
            | "all"
            | "can"
            | "her"
            | "his"
            | "its"
            | "our"
            | "out"
            | "who"
            | "will"
            | "into"
            | "about"
            | "after"
            | "over"
    )
}

/// Longest-suffix-first. A suffix is removed only when the remaining stem is at least 3 characters;
/// otherwise a shorter suffix is tried.
fn stem_latin(token: &str) -> String {
    const SUFFIXES: &[&str] = &[
        "ments", "tion", "ment", "ness", "ing", "ly", "ed", "es", "s",
    ];
    for suffix in SUFFIXES {
        if let Some(stem) = token.strip_suffix(suffix) {
            if stem.chars().count() >= 3 {
                return stem.to_string();
            }
        }
    }
    token.to_string()
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut mixed = value;
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    mixed ^ (mixed >> 31)
}

fn token_hash(token: &str) -> u64 {
    splitmix64(fnv1a64(token.as_bytes()))
}

fn accumulate_simhash(accumulator: &mut [i32; 64], token: &str, weight: i32) {
    let hash = token_hash(token);
    for (bit, slot) in accumulator.iter_mut().enumerate() {
        if ((hash >> bit) & 1) == 1 {
            *slot += weight;
        } else {
            *slot -= weight;
        }
    }
}

fn document_tokens(doc: &RankableDocument) -> Vec<String> {
    let mut tokens = tokenize_mixed(&doc.title);
    tokens.extend(tokenize_mixed(&doc.summary));
    tokens.extend(tokenize_mixed(&doc.plain_text));
    tokens
}

fn corpus_idf(doc_tokens: &[Vec<String>]) -> BTreeMap<String, f64> {
    let n = doc_tokens.len() as f64;
    let mut document_frequency: BTreeMap<String, usize> = BTreeMap::new();
    for tokens in doc_tokens {
        let unique: BTreeSet<&str> = tokens.iter().map(String::as_str).collect();
        for term in unique {
            *document_frequency.entry(term.to_string()).or_insert(0) += 1;
        }
    }

    let mut idf = BTreeMap::new();
    for (term, df) in document_frequency {
        let value = ((n + 1.0) / (df as f64 + 1.0)).ln() + 1.0;
        if value.is_finite() && value > 0.0 {
            idf.insert(term, value);
        }
    }
    idf
}

fn tfidf_vector(
    tokens: &[String],
    idf: &BTreeMap<String, f64>,
    default_idf: f64,
) -> BTreeMap<String, f64> {
    if tokens.is_empty() {
        return BTreeMap::new();
    }
    let mut counts: BTreeMap<String, u32> = BTreeMap::new();
    for token in tokens {
        let count = counts.entry(token.clone()).or_insert(0);
        *count = count.saturating_add(1);
    }

    let mut raw = BTreeMap::new();
    for (term, count) in counts {
        let tf = 1.0 + (count as f64).ln();
        let idf_weight = idf.get(&term).copied().unwrap_or(default_idf);
        let weight = tf * idf_weight;
        if weight.is_finite() && weight > 0.0 {
            raw.insert(term, weight);
        }
    }
    let mut top = top_k_terms(raw, TFIDF_TERMS_PER_DOC);
    l2_normalize(&mut top);
    top
}

fn top_k_terms(weights: BTreeMap<String, f64>, limit: usize) -> BTreeMap<String, f64> {
    let mut ranked: Vec<(String, f64)> = weights.into_iter().collect();
    ranked.sort_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| left.0.cmp(&right.0))
    });
    ranked.truncate(limit);
    ranked.into_iter().collect()
}

fn l2_normalize(weights: &mut BTreeMap<String, f64>) {
    let norm_sq: f64 = weights.values().map(|weight| weight * weight).sum();
    if !norm_sq.is_finite() || norm_sq <= 0.0 {
        weights.clear();
        return;
    }
    let norm = norm_sq.sqrt();
    if !norm.is_finite() || norm <= 0.0 {
        weights.clear();
        return;
    }
    for weight in weights.values_mut() {
        *weight /= norm;
        if !weight.is_finite() || *weight < 0.0 {
            *weight = 0.0;
        }
    }
}

fn interest_centroid(
    docs: &[RankableDocument],
    starred_corpus: &[RankableDocument],
    idf: &BTreeMap<String, f64>,
    default_idf: f64,
) -> BTreeMap<String, f64> {
    let starred: Vec<&RankableDocument> = if starred_corpus.is_empty() {
        docs.iter().filter(|doc| doc.is_starred).collect()
    } else {
        starred_corpus.iter().collect()
    };
    if starred.is_empty() {
        return BTreeMap::new();
    }

    let mut accum: BTreeMap<String, f64> = BTreeMap::new();
    let mut used = 0usize;
    for doc in starred {
        let vector = tfidf_vector(&document_tokens(doc), idf, default_idf);
        if vector.is_empty() {
            continue;
        }
        used += 1;
        for (term, weight) in vector {
            *accum.entry(term).or_insert(0.0) += weight;
        }
    }
    if used == 0 {
        return BTreeMap::new();
    }
    let scale = used as f64;
    for weight in accum.values_mut() {
        *weight /= scale;
    }
    l2_normalize(&mut accum);
    accum
}

fn cosine_similarity(left: &BTreeMap<String, f64>, right: &BTreeMap<String, f64>) -> f64 {
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0;
    let mut left_sq = 0.0;
    for (term, left_weight) in left {
        left_sq += left_weight * left_weight;
        if let Some(right_weight) = right.get(term) {
            dot += left_weight * right_weight;
        }
    }
    let right_sq: f64 = right.values().map(|weight| weight * weight).sum();
    let denom = left_sq.sqrt() * right_sq.sqrt();
    if !dot.is_finite() || !denom.is_finite() || denom <= 0.0 {
        return 0.0;
    }
    let cosine = dot / denom;
    if cosine.is_finite() {
        cosine.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn novelty_score(vector: &BTreeMap<String, f64>) -> f64 {
    if vector.is_empty() {
        return 0.0;
    }
    let mut weights: Vec<f64> = vector.values().copied().collect();
    weights.sort_by(|left, right| right.total_cmp(left));
    let sum: f64 = weights.into_iter().take(NOVELTY_TOP_TERMS).sum();
    let score = sum / (NOVELTY_TOP_TERMS as f64);
    if score.is_finite() {
        score.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn source_volume_decay(source_count_in_window: usize) -> f64 {
    let decay = 1.0 / (1.0 + (source_count_in_window as f64).ln_1p());
    if decay.is_finite() {
        decay.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn depth_score(plain_text: &str) -> f64 {
    let chars = plain_text
        .chars()
        .count()
        .clamp(DEPTH_CHAR_MIN, DEPTH_CHAR_MAX);
    let depth = ((chars as f64) / 1200.0).ln_1p().min(2.2);
    if depth.is_finite() {
        depth.max(0.0)
    } else {
        0.0
    }
}

fn recency_decay(published_at: i64, now_ms: i64) -> f64 {
    let age_ms = if published_at >= now_ms {
        0u64
    } else {
        now_ms.abs_diff(published_at)
    };
    let exponent = -std::f64::consts::LN_2 * (age_ms as f64) / RECENCY_HALF_LIFE_MS;
    let decay = exponent.exp();
    if decay.is_finite() {
        decay.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn alignment_blend(
    cosine: f64,
    novelty: f64,
    source_decay: f64,
    recency: f64,
    has_centroid: bool,
) -> f64 {
    let cosine = unit_interval(cosine);
    let novelty = unit_interval(novelty);
    let source_decay = unit_interval(source_decay);
    let recency = unit_interval(recency);
    let blend = if has_centroid {
        0.22 * cosine + 0.33 * novelty + 0.25 * source_decay + 0.20 * recency
    } else {
        let shared = 0.22 / 2.0;
        (0.33 + shared) * novelty + (0.25 + shared) * source_decay + 0.20 * recency
    };
    if blend.is_finite() {
        blend.max(0.0)
    } else {
        0.0
    }
}

fn unit_interval(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn source_bucket(doc: &RankableDocument) -> String {
    match &doc.source_id {
        Some(source_id) => format!("source:{source_id}"),
        None => format!("doc:{}", doc.id),
    }
}

fn adjusted_score(base: f64, already_emitted: u32) -> f64 {
    let exponent = i32::try_from(already_emitted).unwrap_or(i32::MAX);
    let factor = SOURCE_DIVERSITY_BASE.powi(exponent);
    if !factor.is_finite() {
        return 0.0;
    }
    let score = base * factor;
    if score.is_finite() {
        score
    } else {
        0.0
    }
}

fn prefer_candidate(
    adjusted: f64,
    doc: &RankableDocument,
    best_adjusted: f64,
    best: &RankableDocument,
) -> bool {
    match adjusted.total_cmp(&best_adjusted) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => match doc.published_at.cmp(&best.published_at) {
            Ordering::Greater => true,
            Ordering::Less => false,
            Ordering::Equal => doc.id > best.id,
        },
    }
}

fn finite_score(score: f64) -> f64 {
    if !score.is_finite() || score <= 0.0 {
        return 0.0;
    }
    let clamped = score.min(100.0);
    let rounded = (clamped * SCORE_ROUND_SCALE).round() / SCORE_ROUND_SCALE;
    if rounded.is_finite() && rounded > 0.0 {
        rounded.min(100.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_700_000_000_000;
    const WINDOW_MS: i64 = 72 * 3_600 * 1_000;

    fn doc(
        id: &str,
        source: Option<&str>,
        title: &str,
        summary: &str,
        plain_text: &str,
        published_at: i64,
    ) -> RankableDocument {
        RankableDocument {
            id: id.to_string(),
            source_id: source.map(str::to_string),
            source_title: source.map(str::to_string),
            canonical_url: None,
            title: title.to_string(),
            summary: summary.to_string(),
            plain_text: plain_text.to_string(),
            published_at,
            is_read: false,
            is_starred: false,
            simhash: None,
        }
    }

    fn repeat_to(seed: &str, chars: usize) -> String {
        let mut text = String::new();
        while text.chars().count() < chars {
            text.push_str(seed);
            text.push(' ');
        }
        text
    }

    fn assert_scores_sane(ranked: &[(String, f64)]) {
        for (_, score) in ranked {
            assert!(score.is_finite());
            assert!(*score >= 0.0 && *score <= 100.0);
        }
        for pair in ranked.windows(2) {
            assert!(pair[0].1 >= pair[1].1);
        }
    }

    #[test]
    fn tokenize_cjk_bigrams_and_isolated_characters() {
        assert_eq!(
            tokenize_mixed("人工智能"),
            vec!["人工".to_string(), "工智".to_string(), "智能".to_string()]
        );
        assert_eq!(tokenize_mixed("猫"), vec!["猫".to_string()]);
        assert_eq!(tokenize_mixed("かな"), vec!["かな".to_string()]);
        assert_eq!(tokenize_mixed("カナ"), vec!["カナ".to_string()]);
        assert_eq!(tokenize_mixed("한글"), vec!["한글".to_string()]);
        assert_eq!(tokenize_mixed("あ"), vec!["あ".to_string()]);
        assert_eq!(tokenize_mixed("㐀"), vec!["㐀".to_string()]);
        assert_eq!(
            tokenize_mixed("人工，智能"),
            vec!["人工".to_string(), "智能".to_string()]
        );
        assert_eq!(
            tokenize_mixed("AI革命"),
            vec!["ai".to_string(), "革命".to_string()]
        );
        assert_eq!(
            tokenize_mixed("A中B"),
            vec!["a".to_string(), "中".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn tokenize_stems_latin_and_drops_stopwords_and_short_numbers() {
        assert_eq!(
            tokenize_mixed("The running horses were walking quickly"),
            vec![
                "runn".to_string(),
                "hors".to_string(),
                "walk".to_string(),
                "quick".to_string()
            ]
        );
        assert_eq!(tokenize_mixed("INFORMATION"), vec!["informa".to_string()]);
        assert_eq!(tokenize_mixed("governments"), vec!["govern".to_string()]);
        assert_eq!(tokenize_mixed("government"), vec!["govern".to_string()]);
        assert_eq!(tokenize_mixed("happiness"), vec!["happi".to_string()]);
        assert_eq!(tokenize_mixed("having"), vec!["hav".to_string()]);
        assert_eq!(tokenize_mixed("boxes"), vec!["box".to_string()]);
        assert_eq!(tokenize_mixed("cats"), vec!["cat".to_string()]);
        assert!(tokenize_mixed("the and for").is_empty());
        assert_eq!(
            tokenize_mixed("don't"),
            vec!["don".to_string(), "t".to_string()]
        );
        assert!(tokenize_mixed("7").is_empty());
        assert_eq!(tokenize_mixed("42"), vec!["42".to_string()]);
        assert_eq!(tokenize_mixed("a1"), vec!["a1".to_string()]);
        assert!(tokenize_mixed("... !!!").is_empty());
        assert!(tokenize_mixed("").is_empty());
        assert_eq!(tokenize_mixed("ies"), vec!["ies".to_string()]);
        assert_eq!(tokenize_mixed("action"), vec!["action".to_string()]);
    }

    #[test]
    fn tokenize_stops_after_32768_chars() {
        let mut text = "甲".repeat(32_768);
        text.push('尾');
        let tokens = tokenize_mixed(&text);
        assert_eq!(tokens.len(), 32_767);
        assert!(tokens.iter().all(|token| token == "甲甲"));
    }

    #[test]
    fn simhash_is_stable_and_hamming_is_popcount() {
        assert_eq!(hamming_distance_u64(0, 0), 0);
        assert_eq!(hamming_distance_u64(0, 1), 1);
        assert_eq!(hamming_distance_u64(0, u64::MAX), 64);

        let title = "Federal Reserve holds rates";
        let body = "Markets watched the announcement closely. ".repeat(20);
        let first = compute_document_simhash(title, &body);
        for _ in 0..5u32 {
            assert_eq!(first, compute_document_simhash(title, &body));
        }
        assert_eq!(
            compute_document_simhash("人工智能", "美联储维持利率"),
            compute_document_simhash("人工智能", "美联储维持利率")
        );
        assert_ne!(
            compute_document_simhash("alpha", ""),
            compute_document_simhash("beta", "")
        );
        assert_eq!(compute_document_simhash("the and for", ""), 0);

        let left = compute_document_simhash("alpha", "luminance");
        let right = compute_document_simhash("beta", "river valley");
        assert_eq!(
            hamming_distance_u64(left, right),
            (left ^ right).count_ones()
        );
        assert_eq!(
            hamming_distance_u64(left, right),
            hamming_distance_u64(right, left)
        );
        assert_eq!(hamming_distance_u64(left, left), 0);
    }

    #[test]
    fn cluster_matches_english_wire_copy_and_cjk_headline() {
        let english_a = doc(
            "en-a",
            Some("paper"),
            "Federal Reserve holds interest rates steady",
            "",
            "Rates stayed unchanged.",
            T0,
        );
        let english_b = doc(
            "en-b",
            Some("broadcast"),
            "Federal Reserve holds interest rates steady today",
            "",
            "A different writeup of the decision.",
            T0 + 60_000,
        );
        let cjk_a = doc(
            "cjk-a",
            Some("asahi"),
            "日本央行维持利率不变",
            "",
            "正文甲",
            T0,
        );
        let cjk_b = doc(
            "cjk-b",
            Some("nhk"),
            "日本央行维持利率不变",
            "",
            "正文乙",
            T0 + 120_000,
        );

        let clustered = cluster_cross_source_stories(&[english_a, cjk_a, english_b, cjk_b]);
        assert_eq!(clustered.len(), 2);
        assert_eq!(clustered[0].lead_id, "en-a");
        assert_eq!(clustered[1].lead_id, "cjk-a");

        let english = clustered[0].cluster.as_ref().expect("english cluster");
        assert_eq!(english.cluster_id, "cluster_en-a");
        assert_eq!(english.duplicate_count, 1);
        assert_eq!(english.duplicates[0].document_id, "en-b");
        assert_eq!(
            english.duplicates[0].source_id.as_deref(),
            Some("broadcast")
        );

        let cjk = clustered[1].cluster.as_ref().expect("cjk cluster");
        assert_eq!(cjk.cluster_id, "cluster_cjk-a");
        assert_eq!(cjk.duplicates[0].document_id, "cjk-b");
        assert_eq!(cjk.duplicate_count, cjk.duplicates.len());
    }

    #[test]
    fn cluster_paraphrase_uses_simhash_when_titles_diverge() {
        let body = "luminance ".repeat(80);
        let left_hash = compute_document_simhash("Alpha", &body);
        let right_hash = compute_document_simhash("Beta", &body);
        assert!(hamming_distance_u64(left_hash, right_hash) <= 12);

        let left = doc("lead", Some("src-a"), "Alpha", "", &body, T0);
        let right = doc("copy", Some("src-b"), "Beta", "", &body, T0 + 1_000);
        let unrelated = doc(
            "other",
            Some("src-c"),
            "Bakery wins annual pie contest",
            "",
            "flour sugar crust",
            T0,
        );

        let clustered = cluster_cross_source_stories(&[left, right, unrelated]);
        assert_eq!(
            clustered
                .iter()
                .map(|entry| entry.lead_id.as_str())
                .collect::<Vec<_>>(),
            vec!["lead", "other"]
        );
        let cluster = clustered[0].cluster.as_ref().expect("paraphrase cluster");
        assert_eq!(cluster.duplicates[0].document_id, "copy");
        assert!(clustered[1].cluster.is_none());
    }

    #[test]
    fn cluster_paraphrase_cjk_bigram_story() {
        let body = "人工智能 ".repeat(40);
        let left_hash = compute_document_simhash("甲", &body);
        let right_hash = compute_document_simhash("乙", &body);
        assert!(hamming_distance_u64(left_hash, right_hash) <= 12);

        let left = doc("cjk-lead", Some("src-a"), "甲", "", &body, T0);
        let right = doc("cjk-copy", Some("src-b"), "乙", "", &body, T0);
        let clustered = cluster_cross_source_stories(&[left, right]);
        assert_eq!(clustered.len(), 1);
        assert_eq!(clustered[0].lead_id, "cjk-lead");
        let cluster = clustered[0].cluster.as_ref().expect("cjk paraphrase");
        assert_eq!(cluster.cluster_id, "cluster_cjk-lead");
        assert_eq!(cluster.duplicates[0].document_id, "cjk-copy");
    }

    #[test]
    fn cluster_does_not_collapse_same_source_or_unrelated_or_stale_copies() {
        let wire_title = "Federal Reserve holds interest rates steady";
        let same_a = doc(
            "same-a",
            Some("wire"),
            wire_title,
            "",
            "Same desk copy.",
            T0,
        );
        let same_b = doc(
            "same-b",
            Some("wire"),
            wire_title,
            "",
            "Same desk copy.",
            T0 + 1_000,
        );
        let unrelated = doc(
            "pie",
            Some("local"),
            "Bakery wins annual pie contest",
            "",
            "The downtown bakery sold out of apple pie.",
            T0,
        );
        // Later than every same-story row by more than 72h, so it cannot join either wire copy.
        let stale = doc(
            "stale",
            Some("other-wire"),
            wire_title,
            "",
            "Same desk copy.",
            T0 + 1_000 + WINDOW_MS + 1,
        );

        let clustered = cluster_cross_source_stories(&[same_a, same_b, unrelated, stale]);
        let leads: Vec<&str> = clustered
            .iter()
            .map(|entry| entry.lead_id.as_str())
            .collect();
        assert_eq!(leads, vec!["same-a", "same-b", "pie", "stale"]);
        assert!(clustered.iter().all(|entry| entry.cluster.is_none()));

        let edge = doc(
            "edge",
            Some("fresh-wire"),
            wire_title,
            "",
            "Same desk copy.",
            T0 + WINDOW_MS,
        );
        let anchored = cluster_cross_source_stories(&[
            doc("lead", Some("wire"), wire_title, "", "Same desk copy.", T0),
            edge,
        ]);
        assert_eq!(anchored.len(), 1);
        assert_eq!(
            anchored[0].cluster.as_ref().unwrap().duplicates[0].document_id,
            "edge"
        );
    }

    #[test]
    fn cluster_keeps_first_lead_and_sorts_duplicates() {
        let title = "Federal Reserve holds interest rates steady";
        let mut lead = doc("lead", Some("desk"), title, "", "Copy.", T0);
        lead.canonical_url = Some("https://desk.example/lead".to_string());
        let mut late_a = doc("a-late", Some("alpha"), title, "", "Copy.", T0 + 5_000);
        late_a.source_title = Some("Alpha Paper".to_string());
        late_a.canonical_url = Some("https://alpha.example/story".to_string());
        let late_b = doc("b-late", Some("beta"), title, "", "Copy.", T0 + 5_000);
        let early = doc("c-early", Some("gamma"), title, "", "Copy.", T0 + 1_000);
        let solo = doc(
            "solo",
            Some("notes"),
            "Quiet field notebook",
            "",
            "Unrelated essay.",
            T0,
        );

        let clustered = cluster_cross_source_stories(&[solo, lead, late_b, early, late_a]);
        assert_eq!(clustered[0].lead_id, "solo");
        assert!(clustered[0].cluster.is_none());
        assert_eq!(clustered[1].lead_id, "lead");
        let cluster = clustered[1].cluster.as_ref().unwrap();
        assert_eq!(cluster.cluster_id, "cluster_lead");
        assert_eq!(cluster.duplicate_count, 3);
        assert_eq!(
            cluster
                .duplicates
                .iter()
                .map(|item| item.document_id.as_str())
                .collect::<Vec<_>>(),
            vec!["a-late", "b-late", "c-early"]
        );
        assert_eq!(
            cluster.duplicates[0].source_title.as_deref(),
            Some("Alpha Paper")
        );
        assert_eq!(
            cluster.duplicates[0].canonical_url.as_deref(),
            Some("https://alpha.example/story")
        );
        assert!(clustered.iter().all(|entry| entry.lead_id != "a-late"));
    }

    #[test]
    fn cluster_unsourced_docs_and_supplied_simhash_gate() {
        let title = "Federal Reserve holds interest rates steady";
        let unsourced = cluster_cross_source_stories(&[
            doc("left", None, title, "", "Copy.", T0),
            doc("right", None, title, "", "Copy.", T0),
            doc("left", None, title, "", "Copy.", T0),
        ]);
        assert_eq!(unsourced.len(), 2);
        assert_eq!(unsourced[0].lead_id, "left");
        assert_eq!(
            unsourced[0].cluster.as_ref().unwrap().duplicates[0].document_id,
            "right"
        );
        assert_eq!(unsourced[1].lead_id, "left");
        assert!(unsourced[1].cluster.is_none());

        let summary = "shared market briefing covers shipping rates today across ports";
        let mut near = doc(
            "near",
            Some("a"),
            "Alpha",
            summary,
            "totally different body one",
            T0,
        );
        let mut far = doc(
            "far",
            Some("b"),
            "Beta",
            summary,
            "unrelated body two about pottery",
            T0,
        );
        near.simhash = Some(7);
        far.simhash = Some(7);
        let matched = cluster_cross_source_stories(&[near.clone(), far.clone()]);
        assert_eq!(matched.len(), 1);

        far.simhash = Some(u64::MAX);
        near.simhash = Some(0);
        let blocked = cluster_cross_source_stories(&[near, far]);
        assert_eq!(blocked.len(), 2);
        assert!(blocked.iter().all(|entry| entry.cluster.is_none()));
    }

    #[test]
    fn cluster_empty_input() {
        assert!(cluster_cross_source_stories(&[]).is_empty());
    }

    #[test]
    fn rerank_puts_quiet_longform_ahead_of_noisy_stubs() {
        let now = T0;
        let essay_body = repeat_to(
            "Local historians traced the quiet river valley through archival letters, soil samples, and oral accounts of harvest festivals.",
            8_000,
        );
        let mut essay = doc(
            "quiet-essay",
            Some("field-notes"),
            "River valley notebook",
            "",
            &essay_body,
            now - 3_600_000,
        );
        essay.is_read = true;

        let mut docs = vec![essay];
        for index in 0..50u32 {
            docs.push(doc(
                &format!("stub-{index:02}"),
                Some("spam-wire"),
                "Noise",
                "",
                "x",
                now,
            ));
        }

        let ranked = rerank_anti_bubble(&docs, &[], now);
        assert_eq!(ranked.len(), docs.len());
        assert_eq!(ranked[0].0, "quiet-essay");
        let top_score = ranked[0].1;
        assert!(ranked
            .iter()
            .skip(1)
            .all(|(id, score)| id.starts_with("stub-") && *score < top_score));
        assert_scores_sane(&ranked);

        let again = rerank_anti_bubble(&docs, &[], now);
        assert_eq!(ranked, again);
    }

    #[test]
    fn rerank_applies_per_source_diversity_penalty_and_tie_breaks() {
        let body = repeat_to("luminance field observation", 1_500);
        let docs = vec![
            doc("a", Some("feed"), "Note", "", &body, T0),
            doc("b", Some("feed"), "Note", "", &body, T0),
            doc("c", Some("feed"), "Note", "", &body, T0),
        ];
        let ranked = rerank_anti_bubble(&docs, &[], T0);
        assert_eq!(
            ranked.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            vec!["c", "b", "a"]
        );
        assert_scores_sane(&ranked);
        for (step, (_, score)) in ranked.iter().enumerate() {
            let expected = ranked[0].1 * 0.72_f64.powi(step as i32);
            assert!((score - expected).abs() < 1e-4);
        }

        // Both timestamps are in the future, so recency clamps to 1 and the scores tie.
        // published_at DESC then outranks the lexicographically greater id.
        let tie_docs = vec![
            doc("z-old", Some("left"), "Note", "", &body, T0 + 1_000),
            doc("a-new", Some("right"), "Note", "", &body, T0 + 5_000),
        ];
        let tied = rerank_anti_bubble(&tie_docs, &[], T0);
        assert_eq!(tied[0].0, "a-new");
        assert_eq!(tied[0].1, tied[1].1);
    }

    #[test]
    fn rerank_recency_and_starred_interest_move_scores() {
        let now = T0;
        let half_life = 36 * 3_600 * 1_000;
        let body = repeat_to("shared neutral vocabulary about harbors", 1_800);
        let fresh = doc("fresh", Some("s1"), "Harbor", "", &body, now);
        let stale = doc("stale", Some("s2"), "Harbor", "", &body, now - half_life);
        let recency = rerank_anti_bubble(&[stale, fresh], &[], now);
        assert_eq!(recency[0].0, "fresh");
        assert!(recency[0].1 > recency[1].1);

        let rust = repeat_to("rustlang borrow checker ownership", 2_400);
        let bread = repeat_to("sourdough fermentation starter hydration", 2_400);
        let starred = doc(
            "starred-rust",
            Some("saved"),
            "Rustlang",
            "",
            &rust,
            now - 10_000,
        );
        let similar = doc("similar", Some("quiet-a"), "Rustlang", "", &rust, now);
        let other = doc("other", Some("quiet-b"), "Bread", "", &bread, now);
        let aligned = rerank_anti_bubble(&[other.clone(), similar.clone()], &[starred], now);
        assert_eq!(aligned[0].0, "similar");
        assert!(aligned[0].1 > aligned[1].1);

        let mut liked = doc("liked", Some("s1"), "Rustlang", "", &rust, now);
        liked.is_starred = true;
        let fallback = rerank_anti_bubble(&[other, similar, liked], &[], now);
        assert_eq!(fallback.last().unwrap().0, "other");
        assert!(fallback.iter().any(|(id, _)| id == "similar"));
        assert_scores_sane(&fallback);

        let future = doc("future", Some("s9"), "Harbor", "", &body, now + 86_400_000);
        let present = doc("present", Some("s8"), "Harbor", "", &body, now);
        let future_ranked = rerank_anti_bubble(&[future, present], &[], now);
        assert_scores_sane(&future_ranked);
        assert!(future_ranked.iter().all(|(_, score)| score.is_finite()));
    }

    #[test]
    fn rerank_empty_input() {
        assert!(rerank_anti_bubble(&[], &[], T0).is_empty());
    }
}
