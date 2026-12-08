#![forbid(unsafe_code)]

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use lumi_core::coordinates::{block_sha256, chapter_content_sha256};
use lumi_core::dictionary::{
    import_dictionary_corpus, lookup_word, strip_html_to_plain_definition,
};
use lumi_core::models::{
    DocumentChapterView, DocumentKind, DomainCommand, DomainEvent, EventActor,
    ImportDictionaryRequest, LibraryFormat, ReviewVocabCardRequest, TranslateBlocksRequest,
    TranslateBlocksResponse, TranslationProviderKind, UpsertTranslationProviderRequest, VocabCard,
    VocabCardState, VocabReviewRating,
};
use lumi_core::net::SsrfGuard;
use lumi_core::secrets::SecretVault;
use lumi_core::translation::TranslationService;
use lumi_core::vocab::{
    build_upsert_vocab_command, commit_vocab_review, deterministic_vocab_card_id, get_vocab_card,
    get_vocab_stats, initial_fsrs_state, list_vocab_cards, schedule_fsrs5_review,
    UpsertVocabCardInput,
};
use lumi_core::{ErrorCode, LumiError, LumiResult, UserStore};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::{tempdir, TempDir};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::time::timeout;
use url::Url;
use uuid::{Uuid, Variant};

const NOW: i64 = 1_700_000_000_000;
const ARTICLE_ID: &str = "m3-article";
const ARTICLE_PARAGRAPHS: [&str; 2] = ["Reading progress is local. 🐱", "Documents and books."];
const BOOK_ID: &str = "m3-book";
const BOOK_PARAGRAPHS: [[&str; 2]; 2] = [
    ["数据库。", "词典。"],
    ["数据隐私。", "机器学习和阅读进度。"],
];
const LOCAL_ID: &str = "local_neural";
const REMOTE_ID: &str = "m3-openai";
const FAKE_API_KEY: &str = "m3-test-key-never-forward-or-log";

fn paragraph_html([first, second]: [&str; 2]) -> String {
    format!("<p><strong>{first}</strong></p><p>{second}</p>")
}

fn article_command() -> DomainCommand {
    DomainCommand::IngestDocument {
        id: ARTICLE_ID.into(),
        source_id: None,
        kind: DocumentKind::StreamItem,
        canonical_url: Some("https://example.com/m3-article".into()),
        title: "Coordinate-based reading".into(),
        author: None,
        summary: String::new(),
        content_html: paragraph_html(ARTICLE_PARAGRAPHS),
        plain_text: ARTICLE_PARAGRAPHS.join("\n\n"),
        published_at: NOW,
        published_at_estimated: None,
        attachments: None,
        thread_parent_id: None,
    }
}

fn seed_book(store: &UserStore) {
    let revision_id = "first-edition";
    let mut commands = vec![DomainCommand::ImportLibraryDocument {
        document_id: BOOK_ID.into(),
        source_id: None,
        format: LibraryFormat::Epub,
        title: "Offline reading handbook".into(),
        author: None,
        summary: String::new(),
        published_at: NOW,
        blob_sha256: None,
        blob_mime: None,
        blob_bytes: None,
        total_chapters: 2,
        linear_chapters: 2,
        toc: Vec::new(),
        language: Some("zh".into()),
        isbn: None,
        publisher: None,
        revision_id: revision_id.into(),
    }];
    for (chapter_index, paragraphs) in (0..).zip(BOOK_PARAGRAPHS) {
        let text = paragraphs.join("\n\n");
        commands.push(DomainCommand::AttachLibraryChapter {
            document_id: BOOK_ID.into(),
            revision_id: revision_id.into(),
            chapter_index,
            part_index: 0,
            total_parts: 1,
            title: format!("Chapter {}", chapter_index + 1),
            content_html_part: paragraph_html(paragraphs),
            is_nonlinear: false,
            source_href: None,
            chapter_key: None,
            expected_chapter_sha256: Some(chapter_content_sha256(&text)),
            expected_char_count: Some(u32::try_from(text.chars().count()).unwrap()),
            plain_text_part: text,
        });
    }
    store.commit_events(EventActor::User, &commands).unwrap();
}

struct TranslationFixture {
    store: Arc<UserStore>,
    vault: Arc<SecretVault>,
    service: TranslationService,
    _dir: TempDir,
}

impl TranslationFixture {
    fn new() -> Self {
        let dir = tempdir().unwrap();
        let store = Arc::new(UserStore::open_empty(dir.path().join("lumi.sqlite")).unwrap());
        store
            .commit_events(EventActor::User, &[article_command()])
            .unwrap();
        Self {
            store,
            vault: Arc::new(SecretVault::new(dir.path().join("secrets.json"))),
            service: TranslationService::default(),
            _dir: dir,
        }
    }

    async fn translate(
        &self,
        request: &TranslateBlocksRequest,
        caller_allows_private: bool,
    ) -> LumiResult<TranslateBlocksResponse> {
        self.service
            .translate_blocks(
                Arc::clone(&self.store),
                Arc::clone(&self.vault),
                caller_allows_private,
                request.clone(),
            )
            .await
    }
}

fn reader_projection(store: &UserStore) -> (Value, [DocumentChapterView; 2]) {
    let workspace = store.snapshot().unwrap();
    assert_eq!(workspace.documents.len(), 2);
    assert_eq!(workspace.annotations.len(), 2);
    for document in &workspace.documents {
        assert!(document.coordinates.is_some());
        assert!(!document.state.is_read, "{} was marked read", document.id);
    }
    let chapters = [0, 1].map(|index| store.get_document_chapter(BOOK_ID, index).unwrap().unwrap());
    (serde_json::to_value(workspace).unwrap(), chapters)
}

fn assert_cached_copy(first: &TranslateBlocksResponse, cached: &TranslateBlocksResponse) {
    assert_eq!(cached.document_id, first.document_id);
    assert_eq!(cached.chapter_index, first.chapter_index);
    assert_eq!(cached.content_sha256, first.content_sha256);
    assert_eq!(cached.items.len(), first.items.len());
    for (prior, item) in first.items.iter().zip(&cached.items) {
        assert!(item.cached, "block {} missed the cache", item.block_index);
        assert_eq!(item.chapter_index, prior.chapter_index);
        assert_eq!(item.block_index, prior.block_index);
        assert_eq!(item.block_sha256, prior.block_sha256);
        assert_eq!(item.source_text, prior.source_text);
        assert_eq!(item.translated_text, prior.translated_text);
        assert_eq!(item.target_lang, prior.target_lang);
        assert_eq!(item.provider_id, prior.provider_id);
    }
}

#[tokio::test]
async fn offline_translation_is_non_destructive_and_reuses_only_unchanged_blocks() {
    let fixture = TranslationFixture::new();
    seed_book(&fixture.store);
    let annotations = [
        (ARTICLE_ID, 0, 0, 0, "Reading progress is local."),
        (BOOK_ID, 1, 1, 1, BOOK_PARAGRAPHS[1][1]),
    ]
    .map(|(document_id, chapter_index, block, sentence, quote)| {
        DomainCommand::SaveAnnotation {
            id: format!("note-{document_id}"),
            document_id: document_id.into(),
            chapter_index,
            start_block: block,
            start_sentence: sentence,
            end_block: block,
            end_sentence: sentence,
            quote_text: quote.into(),
            note_text: "Keep the original anchor".into(),
            color: "amber".into(),
            revision_id: None,
        }
    });
    fixture
        .store
        .commit_events(EventActor::User, &annotations)
        .unwrap();
    let before = reader_projection(&fixture.store);
    let cases = [
        (
            ARTICLE_ID,
            0,
            "zh",
            ARTICLE_PARAGRAPHS,
            ["阅读进度 是 本地. 🐱", "文档 和 书."],
        ),
        (
            BOOK_ID,
            0,
            "en",
            BOOK_PARAGRAPHS[0],
            ["database.", "dictionary."],
        ),
        (
            BOOK_ID,
            1,
            "en",
            BOOK_PARAGRAPHS[1],
            ["data privacy.", "machine learning and reading progress."],
        ),
    ];
    let mut translations = Vec::new();
    for (document_id, chapter_index, target, paragraphs, expected) in cases {
        let request = TranslateBlocksRequest {
            document_id: document_id.into(),
            chapter_index,
            block_indices: vec![0, 1],
            target_lang: target.into(),
            provider_id: Some(LOCAL_ID.into()),
        };
        let first = fixture.translate(&request, false).await.unwrap();
        assert_eq!(first.document_id, document_id);
        assert_eq!(first.chapter_index, chapter_index);
        assert_eq!(
            first.content_sha256,
            chapter_content_sha256(&paragraphs.join("\n\n"))
        );
        assert_eq!(first.items.len(), paragraphs.len());
        for (index, item) in first.items.iter().enumerate() {
            assert!(!item.cached);
            assert_eq!(item.chapter_index, chapter_index);
            assert_eq!(item.block_index as usize, index);
            assert_eq!(item.provider_id, LOCAL_ID);
            assert_eq!(item.target_lang, target);
            assert_eq!(item.source_text, paragraphs[index]);
            assert_eq!(item.block_sha256, block_sha256(paragraphs[index]));
            assert_eq!(
                item.translated_text,
                format!("[离线译文 · {target}] {}", expected[index])
            );
        }
        assert_cached_copy(&first, &fixture.translate(&request, false).await.unwrap());
        translations.push((request, first));
    }
    assert_eq!(reader_projection(&fixture.store), before);

    let cache_count = || -> i64 {
        fixture
            .store
            .with_connection(|conn| {
                conn.query_row("SELECT COUNT(*) FROM translation_blocks", [], |row| {
                    row.get(0)
                })
                .map_err(Into::into)
            })
            .unwrap()
    };
    assert_eq!(cache_count(), 6);
    fixture.store.rebuild_projections().unwrap();
    assert_eq!(
        cache_count(),
        6,
        "replay discarded operational translations"
    );
    assert_eq!(reader_projection(&fixture.store), before);
    for (request, first) in &translations {
        assert_cached_copy(first, &fixture.translate(request, false).await.unwrap());
    }

    let (request, original) = &translations[0];
    let revised_paragraphs = [ARTICLE_PARAGRAPHS[0], "New paragraphs."];
    let revised_text = revised_paragraphs.join("\n\n");
    fixture
        .store
        .commit_events(
            EventActor::User,
            &[DomainCommand::AttachExtractedContent {
                document_id: ARTICLE_ID.into(),
                title: None,
                author: None,
                summary: None,
                content_html: paragraph_html(revised_paragraphs),
                plain_text: revised_text.clone(),
                extractor_version: 1,
            }],
        )
        .unwrap();
    let after_edit = reader_projection(&fixture.store);
    let revised = fixture.translate(request, false).await.unwrap();
    assert_ne!(revised.content_sha256, original.content_sha256);
    assert_eq!(
        revised.content_sha256,
        chapter_content_sha256(&revised_text)
    );
    let [unchanged, changed] = revised.items.as_slice() else {
        panic!("expected both article blocks after extraction");
    };
    assert_eq!(unchanged.block_index, 0);
    assert!(unchanged.cached);
    assert_eq!(unchanged.block_sha256, original.items[0].block_sha256);
    assert_eq!(unchanged.translated_text, original.items[0].translated_text);
    assert_eq!(changed.block_index, 1);
    assert!(!changed.cached);
    assert_eq!(changed.source_text, revised_paragraphs[1]);
    assert_eq!(changed.block_sha256, block_sha256(revised_paragraphs[1]));
    assert_ne!(changed.block_sha256, original.items[1].block_sha256);
    assert_eq!(changed.translated_text, "[离线译文 · zh] 新 段落.");
    assert_ne!(changed.translated_text, original.items[1].translated_text);
    assert_cached_copy(&revised, &fixture.translate(request, false).await.unwrap());
    assert_eq!(reader_projection(&fixture.store), after_edit);
}

fn openai_settings(endpoint: &str) -> UpsertTranslationProviderRequest {
    UpsertTranslationProviderRequest {
        id: Some(REMOTE_ID.into()),
        name: "Mock OpenAI-compatible provider".into(),
        kind: TranslationProviderKind::OpenAiCompatible,
        endpoint_url: Some(endpoint.into()),
        model: Some("mock-model".into()),
        api_key: Some(FAKE_API_KEY.into()),
        allow_private_endpoint: true,
        enabled: true,
    }
}

#[test]
fn remote_provider_settings_enforce_admin_and_ssrf_boundaries() {
    let fixture = TranslationFixture::new();
    let loopback = "http://127.0.0.1:11434/api/chat";
    let metadata = "http://169.254.169.254/latest/meta-data";
    let mut settings = openai_settings(loopback);
    let upsert = |request: &UpsertTranslationProviderRequest, caller_allows_private| {
        fixture.service.upsert_provider(
            &fixture.store,
            &fixture.vault,
            caller_allows_private,
            request,
        )
    };

    assert_eq!(
        upsert(&settings, false).unwrap_err().code(),
        ErrorCode::Forbidden
    );
    settings.kind = TranslationProviderKind::Ollama;
    assert_eq!(
        upsert(&settings, false).unwrap_err().code(),
        ErrorCode::Forbidden
    );
    settings.allow_private_endpoint = false;
    assert_eq!(
        upsert(&settings, false).unwrap_err().code(),
        ErrorCode::Forbidden
    );

    settings.kind = TranslationProviderKind::OpenAiCompatible;
    let guard = SsrfGuard::default();
    for endpoint in [loopback, metadata, "https://127.0.0.1:11434/api/chat"] {
        assert_eq!(
            guard.validate_url_syntax(endpoint).unwrap_err().code(),
            ErrorCode::SsrfBlocked
        );
        settings.endpoint_url = Some(endpoint.into());
        assert_eq!(
            upsert(&settings, false).unwrap_err().code(),
            ErrorCode::SsrfBlocked
        );
    }
    settings.endpoint_url = Some(metadata.into());
    settings.allow_private_endpoint = true;
    assert_eq!(
        upsert(&settings, true).unwrap_err().code(),
        ErrorCode::SsrfBlocked
    );
    assert!(!fixture.vault.path().exists());
    assert_eq!(
        fixture
            .service
            .list_providers(&fixture.store, &fixture.vault)
            .unwrap()
            .len(),
        1,
        "rejected settings must not persist a remote provider"
    );
}

fn header<'a>(request_head: &'a str, name: &str) -> Option<&'a str> {
    request_head
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .find_map(|(key, value)| key.eq_ignore_ascii_case(name).then(|| value.trim()))
}

async fn serve_mock_response(listener: &TcpListener, reply: &str) -> (String, Vec<u8>) {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut head = String::new();
    let body = {
        let mut reader = BufReader::new(&mut stream);
        loop {
            let start = head.len();
            assert!(reader.read_line(&mut head).await.unwrap() > 0);
            assert!(head.len() < 16 * 1024);
            if &head[start..] == "\r\n" {
                break;
            }
        }
        let size = header(&head, "content-length").unwrap().parse().unwrap();
        assert!(size < 16 * 1024);
        let mut body = vec![0; size];
        reader.read_exact(&mut body).await.unwrap();
        body
    };
    stream.write_all(reply.as_bytes()).await.unwrap();
    (head, body)
}

async fn mock_exchange(
    fixture: &TranslationFixture,
    request: &TranslateBlocksRequest,
    listener: &TcpListener,
    status: &str,
    extra_headers: &str,
    body: &str,
) -> (LumiResult<TranslateBlocksResponse>, (String, Vec<u8>)) {
    let reply = format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\n\
         {extra_headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    timeout(Duration::from_secs(10), async {
        tokio::join!(
            fixture.translate(request, true),
            serve_mock_response(listener, &reply)
        )
    })
    .await
    .expect("mock provider exchange did not complete")
}

fn assert_http_failure(fixture: &TranslationFixture, error: &LumiError, status: u16) {
    let expected = format!("Provider returned HTTP {status}");
    assert_eq!(error.code(), ErrorCode::FetchFailed);
    assert_eq!(error.to_string(), expected);
    assert_eq!(error.to_payload().message, expected);
    assert!(!format!("{error:?}").contains(FAKE_API_KEY));
    let provider = fixture
        .service
        .list_providers(&fixture.store, &fixture.vault)
        .unwrap()
        .into_iter()
        .find(|provider| provider.id == REMOTE_ID)
        .unwrap();
    assert_eq!(provider.consecutive_failures, 1);
    assert_eq!(provider.last_error.as_deref(), Some(expected.as_str()));
    assert!(provider.has_secret);
    let job_error: String = fixture
        .store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT last_error FROM translation_jobs WHERE provider_id = ?1 AND state = 'failed'",
                [REMOTE_ID],
                |row| row.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(job_error, expected);
}

#[tokio::test]
async fn byok_encrypts_keys_blocks_redirects_and_keeps_secrets_origin_bound() {
    let fixture = TranslationFixture::new();
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let next_origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let original_url = format!(
        "http://{}/v1/chat/completions",
        origin.local_addr().unwrap()
    );
    let next_url = format!(
        "http://{}/v1/chat/completions",
        next_origin.local_addr().unwrap()
    );
    let mut settings = openai_settings(&original_url);
    let upsert = |request: &UpsertTranslationProviderRequest| {
        fixture
            .service
            .upsert_provider(&fixture.store, &fixture.vault, true, request)
            .unwrap()
    };
    let provider = upsert(&settings);
    assert!(provider.has_secret);
    assert!(!serde_json::to_string(&provider)
        .unwrap()
        .contains(FAKE_API_KEY));
    // Check the persisted origin slot directly so merely ignoring a stale key is not enough.
    let original_origin = Url::parse(&original_url)
        .unwrap()
        .origin()
        .ascii_serialization();
    let digest = Sha256::digest(original_origin.as_bytes());
    let original_vault_slot = format!(
        "translation.provider.{REMOTE_ID}.origin.{}",
        hex::encode(&digest[..8])
    );
    assert!(fixture.vault.has_key(&original_vault_slot).unwrap());

    let raw = fs::read(fixture.vault.path()).unwrap();
    assert!(!raw
        .windows(FAKE_API_KEY.len())
        .any(|part| part == FAKE_API_KEY.as_bytes()));
    let envelope: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(envelope["version"].as_u64(), Some(2));
    let decode = |field: &str| STANDARD.decode(envelope[field].as_str().unwrap()).unwrap();
    assert_eq!(decode("salt_b64").len(), 32);
    assert_eq!(decode("nonce_b64").len(), 24, "XChaCha20 nonce length");
    assert!(decode("ciphertext_b64").len() > 16);
    assert!(fixture.vault.is_encrypted_v2().unwrap());

    let request = TranslateBlocksRequest {
        document_id: ARTICLE_ID.into(),
        chapter_index: 0,
        block_indices: vec![0],
        target_lang: "zh".into(),
        provider_id: Some(provider.id),
    };
    let completion = r#"{"choices":[{"message":{"content":"测试译文"}}]}"#;
    let (success, (head, body)) =
        mock_exchange(&fixture, &request, &origin, "200 OK", "", completion).await;
    let success = success.unwrap();
    assert_eq!(success.items.len(), 1);
    assert_eq!(success.items[0].translated_text, "测试译文");
    assert!(!success.items[0].cached);
    let bearer = format!("Bearer {FAKE_API_KEY}");
    assert!(head.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
    assert_eq!(header(&head, "authorization"), Some(bearer.as_str()));
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["model"].as_str(), Some("mock-model"));
    assert_eq!(
        body.pointer("/messages/1/content").and_then(Value::as_str),
        Some(ARTICLE_PARAGRAPHS[0])
    );

    // A non-admin cannot use the provider even when the requested block is cached.
    assert_eq!(
        fixture.translate(&request, false).await.unwrap_err().code(),
        ErrorCode::Forbidden
    );

    settings.api_key = None;
    // Change paths on the same origin so the secret is retained but cache/backoff is reset.
    settings.endpoint_url = Some(format!("{original_url}/redirect"));
    assert!(upsert(&settings).has_secret);
    let location = format!("Location: {next_url}/unexpected-redirect\r\n");
    let exchange = mock_exchange(&fixture, &request, &origin, "302 Found", &location, "");
    let (redirect, (head, _)) = tokio::select! {
        biased;
        incoming = next_origin.accept() => panic!("302 contacted a second origin: {incoming:?}"),
        result = exchange => result,
    };
    assert_eq!(header(&head, "authorization"), Some(bearer.as_str()));
    assert_http_failure(&fixture, &redirect.unwrap_err(), 302);

    settings.endpoint_url = Some(format!("{original_url}/error"));
    assert!(upsert(&settings).has_secret);
    let echoed_secret = json!({
        "error": { "message": format!("upstream debug dump: {FAKE_API_KEY}") }
    })
    .to_string();
    let (failure, (head, _)) = mock_exchange(
        &fixture,
        &request,
        &origin,
        "500 Internal Server Error",
        "",
        &echoed_secret,
    )
    .await;
    assert_eq!(header(&head, "authorization"), Some(bearer.as_str()));
    assert_http_failure(&fixture, &failure.unwrap_err(), 500);

    settings.endpoint_url = Some(next_url);
    assert!(!upsert(&settings).has_secret);
    assert!(!fixture.vault.has_key(&original_vault_slot).unwrap());
    let (success, (head, body)) =
        mock_exchange(&fixture, &request, &next_origin, "200 OK", "", completion).await;
    let success = success.unwrap();
    assert_eq!(success.items.len(), 1);
    assert_eq!(success.items[0].translated_text, "测试译文");
    assert!(!success.items[0].cached);
    assert!(head.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
    assert!(header(&head, "authorization").is_none());
    assert!(!head.contains(FAKE_API_KEY));
    assert!(!body
        .windows(FAKE_API_KEY.len())
        .any(|part| part == FAKE_API_KEY.as_bytes()));

    settings.endpoint_url = Some(original_url);
    assert!(
        !upsert(&settings).has_secret,
        "returning to the original origin revived its key"
    );
}

#[test]
fn offline_dictionary_sanitizes_corpora_and_preserves_ordered_lemma_lookup_after_replay() {
    let dir = tempdir().unwrap();
    let store = UserStore::open_empty(dir.path().join("lumi.sqlite")).unwrap();
    store
        .commit_events(EventActor::User, &[article_command()])
        .unwrap();
    for (word, lemma) in [
        (" “PROJECTIONS!” ", "projection"),
        ("appended", "append"),
        ("deterministic", "deterministic"),
    ] {
        let entry = lookup_word(&store, word, 10).unwrap().exact.unwrap();
        assert_eq!(entry.lemma, lemma);
        assert!(!entry.definition.is_empty());
        assert!(entry.translation.is_some_and(|text| !text.is_empty()));
    }

    let raw = "<script>alert(1)</script><b>noun</b><br>line2";
    let plain = "noun\nline2";
    assert_eq!(strip_html_to_plain_definition(raw), plain);
    let tsv = format!("word\tdefinition\nprojectionist\t{raw}\nProjection\t{raw}\n");
    let csv = format!(
        "word,definition,translation\r\n\
         projector,\"{raw}, with \"\"quoted\"\" text\",<b>投影机</b>\r\n"
    );
    let json_corpus = json!({"entries": [{
        "word": "<i>projectile</i>",
        "lemma": "ignored-corpus-lemma",
        "phonetic": "<b>/test/</b>",
        "definition": raw,
        "translation": "<style>p{}</style><b>射弹</b>"
    }]})
    .to_string();
    for (format, content, imported, total) in [
        ("tsv", tsv, 2, 2),
        ("csv", csv, 1, 3),
        ("json", json_corpus, 1, 4),
    ] {
        let response = import_dictionary_corpus(
            &store,
            &ImportDictionaryRequest {
                format: format.into(),
                content,
            },
        )
        .unwrap();
        assert_eq!(response.imported_entries, imported);
        assert_eq!(response.total_entries, total);
    }
    let lookup = lookup_word(&store, "PROJ", 20).unwrap();
    assert!(lookup.exact.is_none());
    let entries = lookup.suggestions;
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.lemma.as_str())
            .collect::<Vec<_>>(),
        ["projectile", "projection", "projectionist", "projector"],
    );
    assert_eq!(entries[0].word, "projectile");
    assert_eq!(entries[0].definition, plain);
    assert_eq!(entries[0].phonetic.as_deref(), Some("/test/"));
    assert_eq!(entries[0].translation.as_deref(), Some("射弹"));
    assert_eq!(
        entries[1].word, "Projection",
        "import should shadow the built-in entry"
    );
    assert_eq!(entries[1].definition, plain);
    assert_eq!(entries[2].definition, plain);
    assert_eq!(entries[3].definition, "noun\nline2, with \"quoted\" text");
    assert_eq!(entries[3].translation.as_deref(), Some("投影机"));
    assert_eq!(
        lookup_word(&store, "proj", 2)
            .unwrap()
            .suggestions
            .as_slice(),
        &entries[..2]
    );
    assert_eq!(
        lookup_word(&store, "Projections", 10)
            .unwrap()
            .exact
            .as_ref(),
        Some(&entries[1])
    );

    assert_eq!(store.rebuild_projections().unwrap().replayed_events, 1);
    assert_eq!(
        lookup_word(&store, "proj", 20).unwrap().suggestions,
        entries
    );
    assert_eq!(
        lookup_word(&store, "projectors", 10)
            .unwrap()
            .exact
            .as_ref(),
        Some(&entries[3])
    );
}

#[test]
fn vocab_identity_normalizes_raw_surface_forms_to_a_namespaced_uuid_v8() {
    let id = deterministic_vocab_card_id("resilience", "en");
    let uuid = Uuid::parse_str(id.strip_prefix("vc_").unwrap()).unwrap();
    assert_eq!(uuid.get_version_num(), 8);
    assert_eq!(uuid.get_variant(), Variant::RFC4122);
    assert_ne!(id, deterministic_vocab_card_id("resilience", "fr"));
    assert_eq!(deterministic_vocab_card_id("Resilience!", "EN"), id);
}

fn assert_anchor(card: &VocabCard, input: &UpsertVocabCardInput<'_>) {
    assert_eq!(card.document_id.as_deref(), input.document_id);
    assert_eq!(card.chapter_index, input.chapter_index);
    assert_eq!(card.block_index, input.block_index);
    assert_eq!(card.sentence_index, input.sentence_index);
    assert_eq!(card.context_sentence, input.context_sentence);
}

#[test]
fn fsrs_ratings_are_ordered_across_learning_review_and_relearning_without_moving_the_anchor() {
    use VocabCardState::{Learning, New, Relearning, Review};
    use VocabReviewRating::{Again, Easy, Good, Hard};

    let dir = tempdir().unwrap();
    let store = UserStore::open_empty(dir.path().join("lumi.sqlite")).unwrap();
    seed_book(&store);
    let input = UpsertVocabCardInput {
        word: "阅读进度",
        lang: "zh",
        phonetic: None,
        definition: "A reader's place in a document.",
        translation: Some("reading progress"),
        document_id: Some(BOOK_ID),
        chapter_index: 1,
        block_index: 1,
        sentence_index: 1,
        context_sentence: BOOK_PARAGRAPHS[1][1],
        source_title: Some("Offline reading handbook"),
        now_ms: NOW,
    };
    store
        .commit_events(EventActor::User, &[build_upsert_vocab_command(&input)])
        .unwrap();
    let id = deterministic_vocab_card_id(input.word, input.lang);
    let mut card = get_vocab_card(&store, &id).unwrap().unwrap();
    assert_eq!(card.fsrs.state, New);
    assert_eq!(card.fsrs.due_at, NOW);
    assert_anchor(&card, &input);
    let mut reviewed_at = NOW;
    for (rating, next_state, lapses) in [
        (Again, Learning, 0),
        (Hard, Learning, 0),
        (Good, Review, 0),
        (Again, Relearning, 1),
        (Easy, Review, 1),
    ] {
        let candidates = [Again, Hard, Good, Easy]
            .map(|choice| schedule_fsrs5_review(&card.fsrs, choice, reviewed_at));
        for candidate in &candidates {
            for value in [
                candidate.stability,
                candidate.difficulty,
                candidate.elapsed_days,
                candidate.scheduled_days,
            ] {
                assert!(value.is_finite());
            }
            assert_eq!(candidate.reps, card.fsrs.reps + 1);
            assert_eq!(candidate.last_reviewed_at, Some(reviewed_at));
            assert!(candidate.due_at > reviewed_at);
        }
        for pair in candidates.windows(2) {
            assert!(
                pair[0].scheduled_days < pair[1].scheduled_days,
                "non-monotonic intervals in {:?}",
                card.fsrs.state
            );
            assert!(pair[0].due_at < pair[1].due_at);
        }
        let expected = &candidates[usize::from(rating.as_u8() - 1)];
        assert_eq!(expected.state, next_state);
        assert_eq!(expected.lapses, lapses);
        let review = commit_vocab_review(
            &store,
            &ReviewVocabCardRequest {
                card_id: id.clone(),
                rating,
                now_ms: Some(reviewed_at),
            },
        )
        .unwrap();
        card = get_vocab_card(&store, &id).unwrap().unwrap();
        assert_eq!(card, review.card);
        assert_eq!(&card.fsrs, expected);
        assert_anchor(&card, &input);
        reviewed_at = card.fsrs.due_at;
    }
}

fn event(seq: i64, event_id: &str, hlc_ts: i64, command: DomainCommand) -> DomainEvent {
    DomainEvent {
        seq,
        event_id: event_id.into(),
        hlc_ts,
        actor: EventActor::User,
        command,
    }
}

fn review_event(
    event_id: &str,
    hlc_ts: i64,
    card_id: &str,
    rating: VocabReviewRating,
    reviewed_at: i64,
) -> DomainEvent {
    event(
        2,
        event_id,
        hlc_ts,
        DomainCommand::RecordVocabReview {
            review_id: format!("record-{event_id}"),
            card_id: card_id.into(),
            rating,
            reviewed_at,
            next_fsrs: schedule_fsrs5_review(&initial_fsrs_state(NOW), rating, reviewed_at),
        },
    )
}

fn vocab_projection(store: &UserStore, due_at: i64) -> (Vec<VocabCard>, Value) {
    (
        list_vocab_cards(store, None).unwrap(),
        serde_json::to_value(get_vocab_stats(store, due_at).unwrap()).unwrap(),
    )
}

#[test]
fn concurrent_vocab_peers_converge_with_separate_metadata_and_fsrs_winners() {
    let input_a = UpsertVocabCardInput {
        word: "Resilience!",
        lang: "EN",
        phonetic: Some("/rɪˈzɪliəns/"),
        definition: "Recovering after setbacks.",
        translation: Some("韧性"),
        document_id: Some(ARTICLE_ID),
        chapter_index: 0,
        block_index: 1,
        sentence_index: 3,
        context_sentence: "Resilience keeps the reader going.",
        source_title: Some("An article"),
        now_ms: NOW,
    };
    let input_b = UpsertVocabCardInput {
        word: "resilience",
        lang: "en",
        phonetic: None,
        definition: "Ability to withstand change.",
        translation: None,
        document_id: Some(BOOK_ID),
        chapter_index: 1,
        block_index: 4,
        sentence_index: 7,
        context_sentence: "Practicing resilience takes time.",
        source_title: Some("A book"),
        now_ms: NOW,
    };
    let card_id = deterministic_vocab_card_id("resilience", "en");
    let winner_at = NOW + 1_000;
    let initial = initial_fsrs_state(NOW);
    let winner = schedule_fsrs5_review(&initial, VocabReviewRating::Good, winner_at);
    let a_clock = NOW + 3_000;
    // In the first case B wins FSRS by HLC despite its lower event ID; in the second it
    // wins the equal-HLC tie. Neither should overwrite A's winning metadata/anchor.
    for (b_clock, b_review_id) in [(a_clock + 1, "review-a-b"), (a_clock, "review-zz-b")] {
        let dir = tempdir().unwrap();
        let peer_a = UserStore::open_empty(dir.path().join("peer_a.sqlite")).unwrap();
        let peer_b = UserStore::open_empty(dir.path().join("peer_b.sqlite")).unwrap();
        let a_events = [
            event(1, "add-z-a", NOW, build_upsert_vocab_command(&input_a)),
            review_event(
                "review-z-a",
                a_clock,
                &card_id,
                VocabReviewRating::Again,
                NOW + 2_000,
            ),
        ];
        let b_events = [
            event(1, "add-a-b", NOW, build_upsert_vocab_command(&input_b)),
            review_event(
                b_review_id,
                b_clock,
                &card_id,
                VocabReviewRating::Good,
                winner_at,
            ),
        ];
        // Install fixed event IDs/clocks as local offline histories, avoiding wall-time races.
        let histories = [
            (&peer_a, &a_events, &input_a),
            (&peer_b, &b_events, &input_b),
        ];
        for (peer, events, input) in histories {
            let installed = peer.apply_remote_events_from_peer(None, events).unwrap();
            assert_eq!(installed.accepted, 2);
            assert!(installed.rejected.is_empty(), "{:?}", installed.rejected);
            let card = get_vocab_card(peer, &card_id).unwrap().unwrap();
            assert_anchor(&card, input);
            assert_eq!(card.fsrs.reps, 1);
        }
        let from_a = peer_a.pull_events(0, 10).unwrap();
        let mut from_b = peer_b.pull_events(0, 10).unwrap();
        from_b.events.reverse(); // Deliver B's review before B's upsert on A.
        for (peer, origin, batch) in [(&peer_b, "peer_a", &from_a), (&peer_a, "peer_b", &from_b)] {
            let response = peer
                .apply_remote_events_from_peer_with_raw(
                    Some(origin),
                    &batch.events,
                    batch.raw_commands.as_ref(),
                )
                .unwrap();
            assert_eq!(response.accepted, 2);
            assert!(response.rejected.is_empty(), "{:?}", response.rejected);
        }

        let projection = vocab_projection(&peer_a, winner.due_at);
        assert_eq!(vocab_projection(&peer_b, winner.due_at), projection);
        let [card] = projection.0.as_slice() else {
            panic!("expected one deduplicated vocab card");
        };
        assert_eq!(card.id, card_id);
        assert_eq!(card.normalized_lemma, "resilience");
        assert_eq!(card.word, input_a.word);
        assert_eq!(card.definition, input_a.definition);
        assert_eq!(card.phonetic.as_deref(), input_a.phonetic);
        assert_eq!(card.translation.as_deref(), input_a.translation);
        assert_eq!(card.source_title.as_deref(), input_a.source_title);
        assert_anchor(card, &input_a);
        assert_eq!(card.fsrs, winner);
        assert_eq!(card.created_at, NOW);
        assert_eq!(card.updated_at, b_clock);
        assert_eq!(
            projection.1,
            json!({
                "total_cards": 1,
                "due_now": 1,
                "new_count": 0,
                "learning_count": 0,
                "review_count": 1,
                "relearning_count": 0,
                "total_reviews": 2
            })
        );
        for peer in [&peer_a, &peer_b] {
            assert_eq!(peer.rebuild_projections().unwrap().replayed_events, 4);
            assert_eq!(vocab_projection(peer, winner.due_at), projection);
            assert_eq!(get_vocab_stats(peer, winner.due_at - 1).unwrap().due_now, 0);
        }
    }
}
