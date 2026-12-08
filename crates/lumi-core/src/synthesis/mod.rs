//! Local reading assistance, knowledge synthesis, and portable exports.

mod cluster;
mod digest;
mod export;
pub mod extract;
pub mod summarize;

pub use cluster::{cluster_topics, get_knowledge_graph};
pub use digest::generate_daily_digest;
pub use export::{export_to_directory, render_export_bundle, render_export_zip};
pub use extract::{
    build_character_concept_cards, build_character_concept_cards_with_options,
    confirm_agent_proposal, discard_agent_proposal, extract_knowledge, merge_knowledge_entity,
    validate_and_compile_proposed_command,
};
pub use summarize::{
    ask_reading_agent, ask_reading_agent_with_options, summarize_document,
    textrank_summary_statements,
};

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use crate::agent::{FencedContextBundle, FencedStoreView};
use crate::error::LumiResult;
use crate::intelligence::tokenize_mixed;
use crate::models::{CitationAnchor, ReadingContextRequest};

const LOCAL_PROVIDER: &str = "local_deterministic";

type TermVector = BTreeMap<String, f64>;

fn sha256(value: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(value.as_ref()))
}

/// Normalize sparse, smoothed log-TF-IDF vectors, with deterministic term and tie ordering.
fn tfidf_vectors<'a>(
    texts: impl IntoIterator<Item = &'a str>,
    max_terms: usize,
) -> Vec<TermVector> {
    let mut counts = BTreeMap::<String, usize>::new();
    let rows: Vec<_> = texts
        .into_iter()
        .map(|text| {
            let mut tf = BTreeMap::<String, u32>::new();
            for term in tokenize_mixed(text) {
                *tf.entry(term).or_default() += 1;
            }
            for term in tf.keys() {
                *counts.entry(term.clone()).or_default() += 1;
            }
            tf
        })
        .collect();
    let n = rows.len() as f64;
    rows.into_iter()
        .map(|row| {
            let mut weights: Vec<_> = row
                .into_iter()
                .map(|(term, tf)| {
                    let idf = ((n + 1.0) / (counts[&term] as f64 + 1.0)).ln() + 1.0;
                    (term, (1.0 + f64::from(tf).ln()) * idf)
                })
                .collect();
            weights.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            weights.truncate(max_terms);
            let norm = weights.iter().map(|(_, w)| w * w).sum::<f64>().sqrt();
            weights
                .into_iter()
                .map(|(term, w)| (term, w / norm))
                .collect()
        })
        .collect()
}

fn cosine(left: &TermVector, right: &TermVector) -> f64 {
    left.iter()
        .filter_map(|(term, w)| right.get(term).map(|r| w * r))
        .sum::<f64>()
        .clamp(0.0, 1.0)
}

/// Context requests count characters. Bound the retained UTF-8 evidence budget independently,
/// never truncating an individual span (which would invalidate its citation).
fn bounded_context(
    view: &FencedStoreView<'_>,
    mut request: ReadingContextRequest,
    byte_limit: usize,
) -> LumiResult<Option<FencedContextBundle>> {
    if request.max_spans == 0 || byte_limit == 0 {
        return Ok(None);
    }
    request.max_chars = request
        .max_chars
        .min(u32::try_from(byte_limit).unwrap_or(u32::MAX));
    loop {
        let bundle = view.assemble_reading_context(&request)?;
        if evidence_bytes(&bundle) <= byte_limit
            && bundle.spans().len() <= usize::from(request.max_spans)
        {
            return Ok(Some(bundle));
        }
        request.max_chars /= 2;
        if request.max_chars == 0 {
            return Ok(None);
        }
    }
}

fn evidence_bytes(bundle: &FencedContextBundle) -> usize {
    bundle.spans().iter().map(|span| span.text.len()).sum()
}

fn markdown_inline(value: &str) -> String {
    let mut escaped = String::new();
    for ch in value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
    {
        match ch {
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '&' => escaped.push_str("&amp;"),
            '\\' | '[' | ']' | '*' | '_' | '`' | '|' | '~' | '#' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            ch if !ch.is_control() => escaped.push(ch),
            _ => {}
        }
    }
    escaped
}

fn url_segment(value: &str) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn citation_uri(anchor: &CitationAnchor) -> String {
    let doc_id = url_segment(&anchor.document_id);
    let (c, b, s) = (
        anchor.chapter_index,
        anchor.block_index,
        anchor.sentence_index,
    );
    format!("lumi://doc/{doc_id}?c={c}&b={b}&s={s}")
}

fn citation_link(anchor: &CitationAnchor) -> String {
    let doc_id = url_segment(&anchor.document_id);
    let (c, b, s) = (
        anchor.chapter_index,
        anchor.block_index,
        anchor.sentence_index,
    );
    let uri = citation_uri(anchor);
    format!("[{doc_id}#{c}:{b}:{s}]({uri})")
}
