use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use chrono::{NaiveDate, Utc};

use crate::agent::{AiProviderService, FencedStoreView, FencedStreamCandidate};
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    AiProviderConfig, AiProviderKind, CitedStatement, ContextPurpose, DailyDigestRecord,
    GenerateDailyDigestRequest, ReadingContextRequest,
};
use crate::secrets::SecretVault;

use super::summarize::{
    check_completion_authorization, external_provider, parse_cited_output, scan_or_block,
    scan_statements_or_block, uncited_text, verify_statements, CompletionCheck, CITED_INSTRUCTIONS,
};
use super::{
    bounded_context, citation_link, cosine, evidence_bytes, markdown_inline,
    textrank_summary_statements, tfidf_vectors, LOCAL_PROVIDER,
};

const MAX_UNREAD: usize = 20;
const MAX_BOOKS: usize = 10;
const MAX_VOCAB: usize = 30;
const MAX_SPANS: usize = 240;
const MAX_BYTES: usize = 64 * 1024;
const RECENCY_HALF_LIFE_MS: f64 = 36.0 * 60.0 * 60.0 * 1_000.0;

pub async fn generate_daily_digest(
    view: &FencedStoreView<'_>,
    ai: &AiProviderService,
    vault: &SecretVault,
    caller_allows_private: bool,
    req: &GenerateDailyDigestRequest,
) -> LumiResult<DailyDigestRecord> {
    generate_daily_digest_with_check(view, ai, vault, caller_allows_private, req, None).await
}

pub(crate) async fn generate_daily_digest_with_check(
    view: &FencedStoreView<'_>,
    ai: &AiProviderService,
    vault: &SecretVault,
    caller_allows_private: bool,
    req: &GenerateDailyDigestRequest,
    post_await_check: Option<CompletionCheck<'_>>,
) -> LumiResult<DailyDigestRecord> {
    let now = Utc::now();
    let date = date_key(req.digest_date.as_deref(), now.date_naive())?;
    if !req.force {
        if let Some(record) = view.get_daily_digest_by_date(&date)? {
            return Ok(record);
        }
    }
    let provider_id = req.provider_id.as_deref().unwrap_or(LOCAL_PROVIDER);
    let provider = external_provider(view, vault, provider_id)?;
    let mut streams = Vec::new();
    for candidate in view
        .list_unread_stream_candidates(MAX_UNREAD)?
        .into_iter()
        .take(MAX_UNREAD)
    {
        if can_include_document(view, provider.as_ref(), &candidate.document_id)? {
            streams.push(candidate);
        }
    }
    let ranked = rank_stream_items(&streams, now.timestamp_millis());
    let mut seen = BTreeSet::new();
    let mut documents = Vec::new();
    for index in ranked {
        let id = streams[index].document_id.clone();
        if seen.insert(id.clone()) {
            documents.push((id, false));
        }
    }
    for id in view
        .list_active_library_document_ids(MAX_BOOKS)?
        .into_iter()
        .take(MAX_BOOKS)
    {
        if seen.insert(id.clone()) && can_include_document(view, provider.as_ref(), &id)? {
            documents.push((id, true));
        }
    }

    let mut remaining_spans = MAX_SPANS;
    let mut remaining_bytes = MAX_BYTES;
    let mut evidence = Vec::new();
    for (index, (id, is_book)) in documents.iter().enumerate() {
        let docs_left = documents.len() - index;
        let max_spans = (remaining_spans / docs_left).min(24);
        let max_bytes = (remaining_bytes / docs_left).min(8 * 1024);
        let Some(bundle) = bounded_context(
            view,
            ReadingContextRequest {
                document_id: id.clone(),
                purpose: ContextPurpose::DailyDigest,
                query: None,
                max_spans: max_spans as u16,
                max_chars: max_bytes as u32,
                include_footnotes: false,
                max_cursor: None,
            },
            max_bytes,
        )?
        else {
            continue;
        };
        if bundle.spans().is_empty() {
            // In particular, an unopened book contributes neither a prompt nor a heading.
            continue;
        }
        remaining_spans -= bundle.spans().len();
        remaining_bytes -= evidence_bytes(&bundle);
        evidence.push((*is_book, bundle));
    }

    let mut stream_statements = Vec::new();
    let mut book_statements = Vec::new();
    let mut unread_stream_count = 0;
    let mut fenced_book_count = 0;
    for (is_book, bundle) in &evidence {
        let guard = view.build_output_fence_guard(bundle.anchor(), None)?;
        let limit = if *is_book { 3 } else { 2 };
        let statements = if provider.is_none() {
            textrank_summary_statements(view, bundle, limit)?
        } else {
            // Each completion receives a single permitted, immutable fenced bundle.
            check_completion_authorization(post_await_check)?;
            let completion = ai
                .complete_fenced(
                    view,
                    vault,
                    caller_allows_private,
                    provider_id,
                    bundle,
                    CITED_INSTRUCTIONS,
                    &format!(
                        "Select the key points for a daily reading digest, at most {limit} statements."
                    ),
                    None,
                    None,
                )
                .await;
            check_completion_authorization(post_await_check)?;
            let raw = completion?;
            scan_or_block(&guard, &raw)?;
            let mut statements = parse_cited_output(view, bundle, &raw);
            verify_statements(view, bundle, &mut statements)?;
            statements.truncate(limit);
            statements
        };
        scan_statements_or_block(&guard, &statements)?;
        if *is_book {
            fenced_book_count += 1;
            book_statements.extend(statements);
        } else {
            unread_stream_count += 1;
            stream_statements.extend(statements);
        }
    }

    let title = format!("Daily Digest — {date}");
    let mut markdown = format!("# {title}\n");
    write_section(&mut markdown, "Unread stream", &stream_statements);
    write_section(&mut markdown, "Reading in progress", &book_statements);
    let mut vocabulary = view.fenced_due_vocab(Some(now.timestamp_millis()), MAX_VOCAB)?;
    vocabulary.truncate(MAX_VOCAB);
    vocabulary.sort_by(|a, b| a.due_at.cmp(&b.due_at).then_with(|| a.id.cmp(&b.id)));
    let mut statements = stream_statements;
    statements.extend(book_statements);
    let by_position: BTreeMap<_, _> = statements
        .iter()
        .flat_map(|s| &s.anchors)
        .map(|a| {
            (
                (
                    a.document_id.as_str(),
                    a.chapter_index,
                    a.block_index,
                    a.sentence_index,
                ),
                a,
            )
        })
        .collect();
    markdown.push_str("\n## Vocabulary review\n\n");
    if vocabulary.is_empty() {
        markdown.push_str("No items due.\n");
    }
    // Vocabulary stays local, even when evidence summaries use a remote provider.
    for item in &vocabulary {
        let word = markdown_inline(&item.word);
        let key = item.document_id.as_deref().map(|id| {
            (
                id,
                item.chapter_index,
                item.block_index,
                item.sentence_index,
            )
        });
        if let Some(anchor) = key.and_then(|position| by_position.get(&position)) {
            let _ = writeln!(markdown, "- {word} {}", citation_link(anchor));
        } else {
            let _ = writeln!(markdown, "- {word}");
        }
    }
    let record = DailyDigestRecord {
        id: format!("digest_{date}"),
        digest_date: date,
        title,
        markdown,
        statements,
        unread_stream_count,
        fenced_book_count,
        due_vocab_count: vocabulary.len(),
        generated_at: now.timestamp_millis(),
    };
    // Avoid replacing an existing digest if another request finished while we awaited a provider.
    if !req.force {
        if let Some(existing) = view.get_daily_digest_by_date(&record.digest_date)? {
            return Ok(existing);
        }
    }
    check_completion_authorization(post_await_check)?;
    view.upsert_daily_digest(&record)?;
    Ok(record)
}

fn date_key(raw: Option<&str>, today: NaiveDate) -> LumiResult<String> {
    let Some(raw) = raw else {
        return Ok(today.format("%Y-%m-%d").to_string());
    };
    if raw.len() == 10
        && NaiveDate::parse_from_str(raw, "%Y-%m-%d")
            .is_ok_and(|date| date.format("%Y-%m-%d").to_string() == raw)
    {
        Ok(raw.to_owned())
    } else {
        Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Digest date must be YYYY-MM-DD",
        ))
    }
}

fn can_include_document(
    view: &FencedStoreView<'_>,
    provider: Option<&AiProviderConfig>,
    doc_id: &str,
) -> LumiResult<bool> {
    let Some(cloud) = provider.filter(|p| {
        p.kind.requires_egress_grant()
            || (p.kind == AiProviderKind::Ollama && !p.allow_private_endpoint)
    }) else {
        return Ok(true);
    };
    match view.check_egress_allowed(&cloud.id, Some(doc_id), true) {
        Ok(grant) => Ok(grant.is_some()),
        Err(err) if err.code() == ErrorCode::Forbidden => Ok(false),
        Err(err) => Err(err),
    }
}

fn rank_stream_items(items: &[FencedStreamCandidate], now_ms: i64) -> Vec<usize> {
    let metadata: Vec<_> = items
        .iter()
        .map(|item| format!("{} {}", item.title, item.excerpt_summary))
        .collect();
    let vectors = tfidf_vectors(metadata.iter().map(String::as_str), 48);
    let mut interest = BTreeMap::<String, f64>::new();
    for (item, vector) in items.iter().zip(&vectors) {
        if item.is_starred {
            for (term, weight) in vector {
                *interest.entry(term.clone()).or_default() += weight;
            }
        }
    }
    let norm = interest
        .values()
        .map(|value| value * value)
        .sum::<f64>()
        .sqrt();
    if norm > 0.0 {
        for weight in interest.values_mut() {
            *weight /= norm;
        }
    }
    let base: Vec<_> = items
        .iter()
        .zip(&vectors)
        .map(|(item, vector)| {
            let age_ms = now_ms.saturating_sub(item.published_at).max(0) as f64;
            let freshness = (-age_ms / RECENCY_HALF_LIFE_MS).exp2();
            let distinctive = vector.values().copied().fold(0.0_f64, f64::max);
            0.5 * freshness
                + 0.18 * distinctive
                + 0.24 * cosine(vector, &interest)
                + if item.is_starred { 0.08 } else { 0.0 }
        })
        .collect();
    let mut chosen = BTreeMap::<&str, i32>::new();
    let mut remaining: Vec<_> = (0..items.len()).collect();
    let mut ranked = Vec::new();
    while !remaining.is_empty() {
        let score = |i: usize| {
            let repeats = items[i]
                .source_id
                .as_deref()
                .and_then(|id| chosen.get(id))
                .copied()
                .unwrap_or(0);
            base[i] * 0.72_f64.powi(repeats)
        };
        let best = remaining.iter().enumerate().max_by(|(_, &a), (_, &b)| {
            score(a)
                .total_cmp(&score(b))
                .then_with(|| items[a].published_at.cmp(&items[b].published_at))
                .then_with(|| items[b].document_id.cmp(&items[a].document_id))
        });
        let Some((position, _)) = best else {
            break;
        };
        let index = remaining.swap_remove(position);
        if let Some(source) = items[index].source_id.as_deref() {
            *chosen.entry(source).or_default() += 1;
        }
        ranked.push(index);
    }
    ranked
}

fn write_section(out: &mut String, heading: &str, statements: &[CitedStatement]) {
    let _ = writeln!(out, "\n## {heading}\n");
    if statements.is_empty() {
        out.push_str("No in-fence evidence.\n");
    }
    for statement in statements {
        let _ = write!(out, "- {}", markdown_inline(&uncited_text(&statement.text)));
        for anchor in &statement.anchors {
            let _ = write!(out, " {}", citation_link(anchor));
        }
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_keys_are_exact_calendar_dates() {
        let today = NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
        assert_eq!(date_key(None, today).unwrap(), "2024-02-29");
        assert_eq!(date_key(Some("2024-02-29"), today).unwrap(), "2024-02-29");
        for value in ["2025-02-29", "2024-2-9", "2024-02-29T00:00Z", ""] {
            assert_eq!(
                date_key(Some(value), today).unwrap_err().code(),
                ErrorCode::ValidationFailed
            );
        }
    }

    #[test]
    fn equal_candidates_are_diversified_by_source() {
        let item = |id: &str, src: &str| FencedStreamCandidate {
            document_id: id.into(),
            source_id: Some(src.into()),
            source_title: None,
            folder: None,
            title: "Identical article title".into(),
            excerpt_summary: String::new(),
            published_at: 10,
            is_starred: false,
            simhash: None,
        };
        let candidates = [
            item("a", "feed-1"),
            item("b", "feed-1"),
            item("c", "feed-2"),
        ];
        assert_eq!(rank_stream_items(&candidates, 10), vec![0, 2, 1]);
    }
}
