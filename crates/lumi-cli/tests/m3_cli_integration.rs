//! Black-box M3 integration tests driving the real `lumi` binary as a subprocess.
//!
//! Every assertion goes through `std::process::Command` + `env!("CARGO_BIN_EXE_lumi")`, so the
//! child process exercises the same `lumi-core` SQLite schema, `documents_fts` trigram index over
//! materialized chapters, CAS blob store, offline dictionary, FSRS-5 scheduler, E2EE status
//! projection, and deterministic `rebuild_projections()` parity that production relies on.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use lumi_core::coordinates::block_sha256;
use lumi_core::coordinates::block_text;
use lumi_core::coordinates::chapter_content_sha256;
use lumi_core::models::CommitBatchResponse;
use lumi_core::models::DictionaryLookupResponse;
use lumi_core::models::DocumentChapterSummary;
use lumi_core::models::DocumentChapterView;
use lumi_core::models::DocumentKind;
use lumi_core::models::E2eeBackendKind;
use lumi_core::models::E2eeStatusSnapshot;
use lumi_core::models::ImportDictionaryResponse;
use lumi_core::models::ImportLibraryFileResponse;
use lumi_core::models::LibraryDocumentMeta;
use lumi_core::models::RebuildReport;
use lumi_core::models::ReviewVocabCardResponse;
use lumi_core::models::SearchHit;
use lumi_core::models::TranslateBlocksResponse;
use lumi_core::models::VocabCard;
use lumi_core::models::VocabCardState;
use lumi_core::models::VocabReviewRating;
use lumi_core::models::VocabStatsSnapshot;

macro_rules! parse_json {
    ($stdout:expr, $ty:ty) => {{
        let raw: &str = $stdout;
        serde_json::from_str::<$ty>(raw.trim()).unwrap_or_else(|err| {
            panic!("invalid {} JSON: {err}\n{raw}", stringify!($ty));
        })
    }};
}

/// First chapter body marker.
const CHAPTER_ONE_MARKER: &str = "sequential consistency";
/// Second chapter body marker: the FTS5 trigram `MATCH` branch must reach it.
const CHAPTER_TWO_MARKER: &str = "monomorphism";
/// Guaranteed-absent term (>= 3 chars so the trigram `MATCH` branch is taken).
const ABSENT_MARKER: &str = "zzzznotpresent";
/// `UserStore::open` seeds exactly one onboarding document (`doc_welcome_m0`).
const SEEDED_DOCUMENTS: usize = 1;

fn sample_markdown_book() -> &'static str {
    "# Chapter One\n\
     \n\
     Event sourcing keeps the sequential consistency story honest.\n\
     \n\
     A projection is rebuilt by replaying every stored event in order.\n\
     \n\
     # Chapter Two\n\
     \n\
     A monomorphism preserves distinctness across every morphism.\n\
     \n\
     Every monomorphism is injective in the category of sets.\n"
}

#[test]
fn bookshelf_import_chapters_chapter_fts_and_translation_pipeline() {
    let dir = tempfile::tempdir().unwrap_or_else(|err| panic!("tempdir: {err}"));
    let db_path = dir.path().join("lumi.sqlite");
    let book_path = dir.path().join("m3-handbook.md");
    let book = sample_markdown_book();
    fs::write(&book_path, book).unwrap_or_else(|err| panic!("write book: {err}"));

    let imported = import_book(&book_path, &db_path);
    let document_id = imported.document.id.clone();

    // 1. Multi-chapter Markdown import lands in SQLite plus the sibling `blobs/` CAS store.
    assert_eq!(imported.chapters_count, 2);
    assert_eq!(imported.meta.total_chapters, 2);
    assert_eq!(imported.meta.linear_chapters, 2);
    assert_eq!(imported.document.kind, DocumentKind::LibraryItem);
    assert!(imported.head_seq > 0);
    let attached_chapters = imported.document.chapters.as_ref().map_or(0, Vec::len);
    assert_eq!(attached_chapters, imported.chapters_count as usize);

    let blob_sha256 = imported.blob_sha256.clone().expect("blob_sha256 echoed");
    assert_eq!(blob_sha256.len(), 64);
    let is_lowercase_hex = blob_sha256.bytes().all(|b| b.is_ascii_hexdigit());
    assert!(is_lowercase_hex && !blob_sha256.contains(char::is_uppercase));
    assert_eq!(
        imported.meta.blob_sha256.as_deref(),
        Some(blob_sha256.as_str())
    );

    let blob_path = dir.path().join("blobs").join(&blob_sha256[..2]);
    let blob_path = blob_path.join(&blob_sha256);
    assert!(
        blob_path.is_file(),
        "missing CAS blob {}",
        blob_path.display()
    );
    let stored = fs::read(&blob_path).unwrap_or_else(|err| panic!("read blob: {err}"));
    assert_eq!(stored, book.as_bytes());

    // 2. Chapter summaries plus one full `DocumentChapterView` with valid coordinates.
    let (meta, summaries) = list_chapters(&db_path, &document_id);
    assert_eq!(meta.total_chapters, 2);
    assert_eq!(meta.linear_chapters, 2);
    assert_eq!(summaries.len(), 2);
    assert_eq!(summaries[0].chapter_index, 0);
    assert_eq!(summaries[0].title, "Chapter One");
    assert_eq!(summaries[1].chapter_index, 1);
    assert_eq!(summaries[1].title, "Chapter Two");
    for summary in &summaries {
        assert!(!summary.is_nonlinear);
        assert!(summary.block_count >= 3);
        assert!(summary.sentence_count >= 3);
        assert_eq!(summary.content_sha256.len(), 64);
    }

    let chapter = fetch_chapter(&db_path, &document_id, 1);
    assert_eq!(chapter.document_id, document_id);
    assert_eq!(chapter.chapter_index, 1);
    assert_eq!(chapter.title, "Chapter Two");
    assert!(!chapter.is_nonlinear);
    assert!(chapter.source_href.is_none());
    assert!(chapter.plain_text.contains(CHAPTER_TWO_MARKER));
    assert!(!chapter.plain_text.contains(CHAPTER_ONE_MARKER));
    assert!(chapter.content_html.contains(CHAPTER_TWO_MARKER));
    assert!(!chapter.content_html.contains("<script"));
    let expected_sha = chapter_content_sha256(&chapter.plain_text);
    assert_eq!(chapter.content_sha256, expected_sha);
    assert_eq!(chapter.content_sha256, summaries[1].content_sha256);

    let coords = &chapter.coordinates;
    assert_eq!(coords.chapter_index, 1);
    assert_eq!(coords.block_offsets.len(), 3);
    assert_eq!(coords.block_offsets[0], 0);
    let mut previous_offset = 0u32;
    let mut first_block = true;
    for offset in &coords.block_offsets {
        assert!(first_block || *offset > previous_offset);
        previous_offset = *offset;
        first_block = false;
    }
    assert!(coords.sentence_offsets.len() >= 3);
    let heading_block = block_text(&chapter.plain_text, coords, 0);
    assert_eq!(heading_block.as_deref(), Some("Chapter Two"));
    let body_block = block_text(&chapter.plain_text, coords, 1).expect("block 1");
    assert!(body_block.contains(CHAPTER_TWO_MARKER));

    let chapter_one = fetch_chapter(&db_path, &document_id, 0);
    assert_eq!(chapter_one.title, "Chapter One");
    assert!(chapter_one.plain_text.contains(CHAPTER_ONE_MARKER));
    assert_eq!(chapter_one.content_sha256, summaries[0].content_sha256);

    // 3. Non-zero chapter FTS5 coverage: a chapter-2-only term must find the book.
    let chapter_two_hits = search(&db_path, CHAPTER_TWO_MARKER);
    assert!(chapter_two_hits
        .iter()
        .any(|hit| hit.document_id == document_id));
    let chapter_one_hits = search(&db_path, CHAPTER_ONE_MARKER);
    assert!(chapter_one_hits
        .iter()
        .any(|hit| hit.document_id == document_id));
    assert!(search(&db_path, ABSENT_MARKER).is_empty());

    // 4. Non-destructive paragraph translation over the chapter-2 coordinates.
    let first = translate_blocks(&db_path, &document_id, 1, "0", "zh-CN");
    assert_eq!(first.document_id, document_id);
    assert_eq!(first.chapter_index, 1);
    assert_eq!(first.content_sha256, chapter.content_sha256);
    assert_eq!(first.items.len(), 1);
    let first_item = &first.items[0];
    assert_eq!(first_item.chapter_index, 1);
    assert_eq!(first_item.block_index, 0);
    assert_eq!(first_item.source_text, "Chapter Two");
    assert_eq!(
        first_item.block_sha256,
        block_sha256(&first_item.source_text)
    );
    assert_eq!(first_item.target_lang, "zh-cn");
    assert_eq!(first_item.provider_id, "local_neural");
    assert!(!first_item.cached);
    assert_ne!(first_item.translated_text, first_item.source_text);
    assert!(first_item.translated_text.contains("离线译文"));

    let combined = translate_blocks(&db_path, &document_id, 1, "0,1", "zh-CN");
    assert_eq!(combined.items.len(), 2);
    assert_eq!(combined.items[0].block_index, 0);
    assert!(combined.items[0].cached);
    assert_eq!(combined.items[1].block_index, 1);
    assert!(!combined.items[1].cached);
    let second = &combined.items[1];
    assert_eq!(second.block_sha256, block_sha256(&second.source_text));
    assert!(second.source_text.contains(CHAPTER_TWO_MARKER));

    let after_translation = fetch_chapter(&db_path, &document_id, 1);
    assert_eq!(after_translation, chapter);
}

#[test]
fn dictionary_lookup_resolves_lemma_and_imports_html_stripped_tsv() {
    let dir = tempfile::tempdir().unwrap_or_else(|err| panic!("tempdir: {err}"));
    let db_path = dir.path().join("lumi.sqlite");

    // Offline builtin corpus: the plural surface form resolves to the singular lemma.
    let lookup = dictionary_lookup(&db_path, "projections");
    assert_eq!(lookup.query, "projections");
    assert_eq!(lookup.normalized_query, "projections");
    let exact = lookup.exact.expect("builtin entry for projections");
    assert_eq!(exact.lemma, "projection");
    assert_eq!(exact.word, "projection");
    assert_eq!(exact.phonetic.as_deref(), Some("/prəˈdʒekʃən/"));
    assert_eq!(exact.pos.as_deref(), Some("n."));
    assert_eq!(exact.translation.as_deref(), Some("投影"));
    assert!(!exact.definition.contains('<'));

    // Custom TSV corpus carrying hostile HTML that must be stripped at import time.
    let tsv_path = dir.path().join("custom-corpus.tsv");
    fs::write(&tsv_path, sample_tsv()).unwrap_or_else(|err| panic!("write tsv: {err}"));
    let imported = import_tsv(&tsv_path, &db_path);
    assert_eq!(imported.imported_entries, 2);
    assert_eq!(imported.total_entries, 2);

    let transclusion = dictionary_lookup(&db_path, "Transclusion");
    let exact = transclusion.exact.expect("imported entry");
    assert_eq!(exact.lemma, "transclusion");
    assert_eq!(exact.definition, "n. inclusion of content by reference");
    assert_eq!(exact.translation.as_deref(), Some("嵌入"));
    assert_eq!(exact.phonetic.as_deref(), Some("/trænsˈkluːʒən/"));

    let glossematics = dictionary_lookup(&db_path, "glossematics");
    let exact = glossematics.exact.expect("imported script payload entry");
    assert_eq!(exact.definition, "study of glossemes");
    assert!(!exact.definition.contains('<'));
    assert!(!exact.definition.contains("alert"));
    assert_eq!(exact.translation.as_deref(), Some("语符学"));

    let prefix = dictionary_lookup(&db_path, "gloss");
    assert!(prefix.exact.is_none());
    assert!(prefix.suggestions.iter().any(|e| e.lemma == "glossematics"));
}

fn sample_tsv() -> &'static str {
    "word\tphonetic\tdefinition\ttranslation\n\
     transclusion\t/trænsˈkluːʒən/\t<b>n.</b> inclusion of content by reference\t嵌入\n\
     glossematics\t/ˌɡlɒsɪˈmætɪks/\t<script>alert(1)</script>study of glossemes\t语符学\n"
}

#[test]
fn vocab_fsrs_lifecycle_e2ee_status_and_rebuild_parity() {
    let dir = tempfile::tempdir().unwrap_or_else(|err| panic!("tempdir: {err}"));
    let db_path = dir.path().join("lumi.sqlite");
    let book_path = dir.path().join("m3-handbook.md");
    let book = sample_markdown_book();
    fs::write(&book_path, book).unwrap_or_else(|err| panic!("write book: {err}"));
    let imported = import_book(&book_path, &db_path);
    let document_id = imported.document.id.clone();

    // 7a. A fresh reading database reports an unconfigured, locked E2EE vault.
    let status = e2ee_status(&db_path);
    assert!(!status.enabled);
    assert!(!status.initialized);
    assert!(!status.unlocked);
    assert!(!status.has_credentials);
    assert!(!status.allow_private_endpoint);
    assert_eq!(status.backend, E2eeBackendKind::WebDav);
    assert_eq!(status.wrap_generation, 0);
    assert_eq!(status.peers_known, 0);
    assert_eq!(status.blobs_synced, 0);
    assert_eq!(status.last_pushed_local_seq, 0);
    assert!(status.vault_id.is_none());
    assert!(status.endpoint_url.is_none());
    assert!(status.last_synced_at.is_none());
    assert!(status.last_error.is_none());

    // 6. Full FSRS-5 lifecycle: add -> list -> review -> stats.
    let added = vocab_add(&db_path, &document_id);
    assert!(added.head_seq > imported.head_seq);
    assert_eq!(added.applied_events.len(), 1);

    let cards = vocab_cards(&db_path);
    assert_eq!(cards.len(), 1);
    let card = &cards[0];
    assert_eq!(card.word, "resilience");
    assert_eq!(card.normalized_lemma, "resilience");
    assert_eq!(card.definition, "Capacity to recover");
    assert_eq!(card.context_sentence, "resilience");
    assert_eq!(card.document_id.as_deref(), Some(document_id.as_str()));
    assert_eq!(card.chapter_index, 1);
    assert_eq!(card.block_index, 1);
    assert_eq!(card.sentence_index, 1);
    assert_eq!(card.fsrs.reps, 0);
    assert_eq!(card.fsrs.lapses, 0);
    assert_eq!(card.fsrs.state, VocabCardState::New);
    assert!(card.fsrs.last_reviewed_at.is_none());
    let card_id = card.id.clone();
    assert!(card_id.starts_with("vc_"));

    let reviewed = vocab_review(&db_path, &card_id);
    assert_eq!(reviewed.review.card_id, card_id);
    assert_eq!(reviewed.review.rating, VocabReviewRating::Good);
    assert!(reviewed.review.stability > 0.0);
    assert!(reviewed.review.scheduled_days > 0.0);
    assert_eq!(reviewed.review.next_due_at, reviewed.card.fsrs.due_at);
    assert_eq!(reviewed.card.id, card_id);
    assert_eq!(reviewed.card.fsrs.reps, 1);
    assert_eq!(reviewed.card.fsrs.lapses, 0);
    assert_eq!(reviewed.card.fsrs.state, VocabCardState::Review);
    assert!(reviewed.card.fsrs.stability > 0.0);
    assert!(reviewed.card.fsrs.difficulty > 0.0);
    assert!(reviewed.card.fsrs.due_at > reviewed.review.reviewed_at);
    let last_reviewed = reviewed.review.reviewed_at;
    assert_eq!(reviewed.card.fsrs.last_reviewed_at, Some(last_reviewed));
    assert!(reviewed.head_seq > added.head_seq);

    let stats = vocab_stats(&db_path);
    assert_eq!(stats.total_cards, 1);
    assert_eq!(stats.total_reviews, 1);
    assert_eq!(stats.review_count, 1);
    assert_eq!(stats.new_count, 0);
    assert_eq!(stats.learning_count, 0);
    assert_eq!(stats.relearning_count, 0);
    assert_eq!(stats.due_now, 0);

    // 7b. Deterministic rebuild parity across every M3 projection.
    let chapters_before = list_chapters(&db_path, &document_id);
    let chapter_before = fetch_chapter(&db_path, &document_id, 1);
    let cards_before = vocab_cards(&db_path);
    let stats_before = read_stats(&db_path);
    assert_eq!(json_usize(&stats_before, "documents"), SEEDED_DOCUMENTS + 1);
    assert_eq!(json_usize(&stats_before, "library_books"), 1);
    assert_eq!(json_usize(&stats_before, "vocab_cards"), 1);
    let head_before = json_i64(&stats_before, "head_seq");

    let report = rebuild(&db_path);
    assert_eq!(report.replayed_events, head_before);
    assert_eq!(report.documents_count, SEEDED_DOCUMENTS + 1);

    let stats_after = read_stats(&db_path);
    assert_eq!(stats_after, stats_before);
    assert_eq!(json_usize(&stats_after, "library_books"), 1);
    assert_eq!(json_usize(&stats_after, "vocab_cards"), 1);
    assert_eq!(json_i64(&stats_after, "head_seq"), head_before);

    let chapters_after = list_chapters(&db_path, &document_id);
    assert_eq!(chapters_after, chapters_before);
    let chapter_after = fetch_chapter(&db_path, &document_id, 1);
    assert_eq!(chapter_after, chapter_before);
    assert!(chapter_after.plain_text.contains(CHAPTER_TWO_MARKER));

    let cards_after = vocab_cards(&db_path);
    assert_eq!(cards_after, cards_before);
    let stats_after_vocab = vocab_stats(&db_path);
    assert_eq!(stats_after_vocab.total_cards, stats.total_cards);
    assert_eq!(stats_after_vocab.total_reviews, stats.total_reviews);
    assert_eq!(stats_after_vocab.review_count, stats.review_count);
    assert_eq!(stats_after_vocab.new_count, stats.new_count);
    assert_eq!(stats_after_vocab.due_now, stats.due_now);
    assert_eq!(stats_after_vocab.learning_count, stats.learning_count);
    assert_eq!(stats_after_vocab.relearning_count, stats.relearning_count);

    // The chapter FTS index is rebuilt too, not just the relational projections.
    let hits = search(&db_path, CHAPTER_TWO_MARKER);
    assert!(hits.iter().any(|hit| hit.document_id == document_id));
    assert!(search(&db_path, ABSENT_MARKER).is_empty());

    // E2EE config is operational state, not an event-sourced projection: it stays put.
    let status_after = e2ee_status(&db_path);
    assert_eq!(status_after.enabled, status.enabled);
    assert_eq!(status_after.initialized, status.initialized);
    assert_eq!(status_after.unlocked, status.unlocked);
    assert_eq!(status_after.backend, status.backend);
    assert_eq!(status_after.wrap_generation, status.wrap_generation);
    assert_eq!(status_after.peers_known, status.peers_known);
    assert_eq!(status_after.blobs_synced, status.blobs_synced);
    assert_eq!(status_after.vault_id, status.vault_id);
    assert_eq!(status_after.last_synced_at, status.last_synced_at);
}

fn cli(parts: &[&str], db: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = parts.iter().map(|part| OsString::from(*part)).collect();
    args.push(OsString::from("--db"));
    args.push(db.as_os_str().to_os_string());
    args
}

fn import_book(book_path: &Path, db: &Path) -> ImportLibraryFileResponse {
    let stdout = run_ok(&[
        OsString::from("library"),
        OsString::from("import"),
        book_path.as_os_str().to_os_string(),
        OsString::from("--db"),
        db.as_os_str().to_os_string(),
    ]);
    parse_json!(&stdout, ImportLibraryFileResponse)
}

fn import_tsv(tsv_path: &Path, db: &Path) -> ImportDictionaryResponse {
    let stdout = run_ok(&[
        OsString::from("dictionary"),
        OsString::from("import"),
        tsv_path.as_os_str().to_os_string(),
        OsString::from("--db"),
        db.as_os_str().to_os_string(),
        OsString::from("--format"),
        OsString::from("tsv"),
    ]);
    parse_json!(&stdout, ImportDictionaryResponse)
}

fn list_chapters(
    db: &Path,
    document_id: &str,
) -> (LibraryDocumentMeta, Vec<DocumentChapterSummary>) {
    let stdout = run_ok(&cli(&["library", "chapters", document_id], db));
    let listing: serde_json::Value = serde_json::from_str(stdout.trim()).expect("chapters JSON");
    let listed_id = listing
        .get("document_id")
        .and_then(serde_json::Value::as_str);
    assert_eq!(listed_id, Some(document_id));
    let meta_value = listing.get("meta").cloned().expect("meta");
    let meta = serde_json::from_value::<LibraryDocumentMeta>(meta_value).expect("meta DTO");
    let raw = listing
        .get("chapters")
        .and_then(serde_json::Value::as_array);
    let raw_chapters = raw.expect("chapters array");
    let chapters = raw_chapters
        .iter()
        .map(|value| serde_json::from_value::<DocumentChapterSummary>(value.clone()))
        .collect::<Result<Vec<_>, _>>()
        .expect("chapter summary DTOs");
    (meta, chapters)
}

fn fetch_chapter(db: &Path, document_id: &str, chapter_index: u32) -> DocumentChapterView {
    let chapter_arg = chapter_index.to_string();
    let parts = [
        "library",
        "chapters",
        document_id,
        "--chapter",
        &chapter_arg,
    ];
    let args = cli(&parts, db);
    parse_json!(&run_ok(&args), DocumentChapterView)
}

fn search(db: &Path, query: &str) -> Vec<SearchHit> {
    parse_json!(&run_ok(&cli(&["search", query], db)), Vec<SearchHit>)
}

fn translate_blocks(
    db: &Path,
    document_id: &str,
    chapter_index: u32,
    blocks: &str,
    target_lang: &str,
) -> TranslateBlocksResponse {
    let chapter_arg = chapter_index.to_string();
    let parts = [
        "translate",
        document_id,
        "--chapter-index",
        &chapter_arg,
        "--blocks",
        blocks,
        "--target-lang",
        target_lang,
    ];
    let args = cli(&parts, db);
    parse_json!(&run_ok(&args), TranslateBlocksResponse)
}

fn dictionary_lookup(db: &Path, query: &str) -> DictionaryLookupResponse {
    let stdout = run_ok(&cli(&["dictionary", "lookup", query], db));
    parse_json!(&stdout, DictionaryLookupResponse)
}

fn vocab_add(db: &Path, document_id: &str) -> CommitBatchResponse {
    let parts = ["vocab", "add", "resilience", "Capacity to recover"];
    let mut args = cli(&parts, db);
    args.push(OsString::from("--document-id"));
    args.push(OsString::from(document_id));
    args.push(OsString::from("--chapter-index"));
    args.push(OsString::from("1"));
    args.push(OsString::from("--block-index"));
    args.push(OsString::from("1"));
    args.push(OsString::from("--sentence-index"));
    args.push(OsString::from("1"));
    parse_json!(&run_ok(&args), CommitBatchResponse)
}

fn vocab_review(db: &Path, card_id: &str) -> ReviewVocabCardResponse {
    let parts = ["vocab", "review", card_id, "--rating", "good"];
    parse_json!(&run_ok(&cli(&parts, db)), ReviewVocabCardResponse)
}

fn vocab_cards(db: &Path) -> Vec<VocabCard> {
    parse_json!(&run_ok(&cli(&["vocab", "list"], db)), Vec<VocabCard>)
}

fn vocab_stats(db: &Path) -> VocabStatsSnapshot {
    let stdout = run_ok(&cli(&["vocab", "stats"], db));
    parse_json!(&stdout, VocabStatsSnapshot)
}

fn e2ee_status(db: &Path) -> E2eeStatusSnapshot {
    let stdout = run_ok(&cli(&["e2ee", "status"], db));
    parse_json!(&stdout, E2eeStatusSnapshot)
}

fn rebuild(db: &Path) -> RebuildReport {
    parse_json!(&run_ok(&cli(&["rebuild"], db)), RebuildReport)
}

fn read_stats(db: &Path) -> serde_json::Value {
    let stdout = run_ok(&cli(&["stats"], db));
    serde_json::from_str(stdout.trim()).expect("stats JSON")
}

fn json_usize(value: &serde_json::Value, key: &str) -> usize {
    let raw = value.get(key).and_then(serde_json::Value::as_u64);
    let found = raw.unwrap_or_else(|| panic!("stats.{key} missing from {value}"));
    usize::try_from(found).unwrap_or_else(|_| panic!("stats.{key} does not fit usize"))
}

fn json_i64(value: &serde_json::Value, key: &str) -> i64 {
    value
        .get(key)
        .and_then(serde_json::Value::as_i64)
        .unwrap_or_else(|| panic!("stats.{key} missing from {value}"))
}

fn run_ok<S: AsRef<OsStr>>(args: &[S]) -> String {
    let output = run_lumi(args);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "lumi failed with status {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );
    stdout
}

fn run_lumi<S: AsRef<OsStr>>(args: &[S]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lumi"))
        .args(args)
        .current_dir(std::env::temp_dir())
        .output()
        .unwrap_or_else(|err| panic!("failed to spawn lumi: {err}"))
}
