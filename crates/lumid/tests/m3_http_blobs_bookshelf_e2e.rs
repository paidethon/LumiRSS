//! M3 HTTP contracts on the production router, without a listener or external services.

#![forbid(unsafe_code)]

use std::sync::Arc;

use axum::{
    body::{to_bytes, Body, Bytes},
    http::{header, request::Builder, Method, Request, StatusCode},
    response::Response,
    Router,
};
use lumi_core::{
    coordinates::chapter_content_sha256,
    e2ee::{parse_lblob1_header, parse_lpk1_header},
    fetcher::{FetchConfig, DEFAULT_POLL_INTERVAL_MS},
    models::{
        AuthSuccessResponse, BlobObjectMeta, BlobObjectState, BlobUploadInitRequest,
        BlobUploadSession, CommitBatchRequest, CommitBatchResponse, ConfigureE2eeRequest,
        DictionaryLookupResponse, DocumentChapterView, DocumentKind, DocumentView, DomainCommand,
        E2eeBackendKind, E2eeStatusSnapshot, E2eeSyncReport, ImportDictionaryResponse,
        ImportLibraryFileRequest, ImportLibraryFileResponse, InviteCreatedResponse, LibraryFormat,
        RebuildReport, ReviewVocabCardRequest, ReviewVocabCardResponse, SearchHit,
        TranslateBlocksRequest, TranslateBlocksResponse, TranslationProviderConfig,
        TranslationProviderKind, UpsertTranslationProviderRequest, UserRole, VocabCard,
        VocabCardState, VocabReviewRating, VocabStatsSnapshot,
    },
    net::SsrfGuard,
    object_store::{memory_store_for_namespace, ObjectStoreBackend},
    vocab, ApiErrorPayload, ErrorCode, UserStore,
};
use lumid::{routes::build_router, tenant::AppState};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use tempfile::{tempdir, TempDir};
use tower::ServiceExt as _;

const ADMIN_PASSWORD: &str = "admin-password-123";
const VAULT_PASSPHRASE: &str = "fixture vault: amber lantern under a violet tide";
const REVIEWED_AT: i64 = 1_735_000_000_000;
const BOOK_MARKDOWN: &str = "# Atlas of Tides\n\nZephyr-only tide ledger.\n\
    \n# Harbor Signals\n\nHello world.\n\nParagraph cache for moonglass.\n";
// Independent digest of the original bytes, not the rendered chapters.
const BOOK_SHA256: &str = "5fcb0a27d189e1d7f9528c3224b1c8e7793c566b16ead0a0c6578e4ee0ae9079";
const BOOK_MIME: &str = "text/markdown";
const CHUNK_OFFSET: &str = "x-lumi-chunk-offset";
const FIRST_RANGE: &str = "bytes=0-15";
const VOCAB_DEFINITION: &str = "Fictional glass that stores moonlight.";
const OPERATIONAL_TABLES: &[&str] = &[
    "schema_meta",
    "source_fetch_states",
    "sync_peers",
    "blob_objects",
    "blob_upload_sessions",
    "translation_blocks",
    "translation_jobs",
    "translation_providers",
    "translation_provider_runtime",
    "dictionary_entries",
    "e2ee_config",
    "e2ee_peers",
    "e2ee_processed_packs",
    "e2ee_outbox",
    "e2ee_synced_blobs",
];

struct TestApp {
    state: Arc<AppState>,
    router: Router,
    _dir: TempDir,
}

impl TestApp {
    fn new() -> Self {
        let dir = tempdir().expect("create isolated lumid data directory");
        let state = AppState::open_with_guard(
            dir.path(),
            SsrfGuard::default(),
            FetchConfig::default(),
            DEFAULT_POLL_INTERVAL_MS,
        )
        .expect("open lumid state");
        let router = build_router(Arc::clone(&state));
        Self {
            state,
            router,
            _dir: dir,
        }
    }

    fn api<'a>(&'a self, token: Option<&'a str>) -> Api<'a> {
        Api {
            router: &self.router,
            token,
        }
    }

    async fn setup_tenants(&self) -> (AuthSuccessResponse, AuthSuccessResponse) {
        let anonymous = self.api(None);
        let zephyr: AuthSuccessResponse = anonymous
            .post_json(
                "/auth/setup",
                &json!({ "username": "zephyr", "password": ADMIN_PASSWORD }),
                StatusCode::OK,
            )
            .await;
        let invite: InviteCreatedResponse = self
            .api(Some(&zephyr.session_token))
            .post_json("/admin/invites", &json!({}), StatusCode::CREATED)
            .await;
        let alice: AuthSuccessResponse = anonymous
            .post_json(
                "/auth/activate",
                &json!({
                    "invite_code": invite.invite_code,
                    "username": "alice",
                    "password": "alice-fixture-password-123",
                }),
                StatusCode::OK,
            )
            .await;
        assert_eq!(zephyr.user.role, UserRole::Admin);
        assert_eq!(alice.user.role, UserRole::Member);
        assert_ne!(zephyr.user.id, alice.user.id);
        (zephyr, alice)
    }
}

struct Api<'a> {
    router: &'a Router,
    token: Option<&'a str>,
}

impl Api<'_> {
    fn request(&self, method: Method, path: &str) -> Builder {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/v1{path}"));
        if let Some(token) = self.token {
            request.header(header::AUTHORIZATION, format!("Bearer {token}"))
        } else {
            request
        }
    }

    async fn send(&self, request: Builder, body: Body) -> Response {
        self.router
            .clone()
            .oneshot(request.body(body).expect("build API request"))
            .await
            .expect("serve API request")
    }

    async fn get(&self, path: &str, range: Option<&str>) -> Response {
        let mut request = self.request(Method::GET, path);
        if let Some(range) = range {
            request = request.header(header::RANGE, range);
        }
        self.send(request, Body::empty()).await
    }

    async fn get_json<T: DeserializeOwned>(&self, path: &str) -> T {
        response_json(self.get(path, None).await, StatusCode::OK).await
    }

    async fn put_chunk(&self, path: &str, offset: usize, bytes: &'static [u8]) -> Response {
        let request = self
            .request(Method::PUT, path)
            .header(CHUNK_OFFSET, offset.to_string());
        self.send(request, Body::from(bytes)).await
    }

    async fn post(&self, path: &str, payload: &impl Serialize) -> Response {
        let request = self
            .request(Method::POST, path)
            .header(header::CONTENT_TYPE, "application/json");
        let body = Body::from(serde_json::to_vec(payload).expect("serialize API request"));
        self.send(request, body).await
    }

    async fn post_json<T: DeserializeOwned>(
        &self,
        path: &str,
        payload: &impl Serialize,
        status: StatusCode,
    ) -> T {
        response_json(self.post(path, payload).await, status).await
    }

    async fn post_empty<T: DeserializeOwned>(&self, path: &str) -> T {
        let response = self
            .send(self.request(Method::POST, path), Body::empty())
            .await;
        response_json(response, StatusCode::OK).await
    }
}

async fn checked_body(response: Response, status: StatusCode) -> Bytes {
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 1024 * 1024).await.expect("read HTTP body");
    assert_eq!(parts.status, status, "{}", String::from_utf8_lossy(&bytes));
    bytes
}

async fn response_json<T: DeserializeOwned>(response: Response, status: StatusCode) -> T {
    let bytes = checked_body(response, status).await;
    serde_json::from_slice(&bytes).expect("decode JSON response")
}

async fn init_upload(api: &Api<'_>, sha256: &str, len: usize) -> BlobUploadSession {
    api.post_json(
        "/blobs/uploads",
        &BlobUploadInitRequest {
            sha256: sha256.into(),
            byte_length: len as u64,
            mime: BOOK_MIME.into(),
        },
        StatusCode::OK,
    )
    .await
}

async fn upload_book(api: &Api<'_>) {
    let session = init_upload(api, BOOK_SHA256, BOOK_MARKDOWN.len()).await;
    assert_eq!(session.state, BlobObjectState::Incoming);
    assert_eq!(session.received_bytes, 0);
    assert_eq!(session.sha256, BOOK_SHA256);

    let path = format!("/blobs/uploads/{}", session.upload_id);
    let (first, second) = BOOK_MARKDOWN.as_bytes().split_at(BOOK_MARKDOWN.len() / 2);
    for (offset, chunk, status) in [
        (0, first, StatusCode::OK),
        (first.len() + 1, second, StatusCode::CONFLICT),
        (first.len(), second, StatusCode::OK),
    ] {
        let response = api.put_chunk(&path, offset, chunk).await;
        if status == StatusCode::CONFLICT {
            let error: ApiErrorPayload = response_json(response, status).await;
            assert_eq!(error.code, ErrorCode::Conflict);
        } else {
            let updated: BlobUploadSession = response_json(response, status).await;
            assert_eq!(updated.received_bytes, (offset + chunk.len()) as u64);
        }
    }

    let meta: BlobObjectMeta = api.post_empty(&format!("{path}/complete")).await;
    assert_eq!(meta.state, BlobObjectState::Ready);
    assert_eq!(meta.sha256, BOOK_SHA256);
    assert_eq!(meta.byte_length, BOOK_MARKDOWN.len() as u64);
}

fn book_import() -> ImportLibraryFileRequest {
    ImportLibraryFileRequest {
        filename: "atlas.md".into(),
        mime: Some(BOOK_MIME.into()),
        data_base64: None,
        blob_sha256: Some(BOOK_SHA256.into()),
        title_override: None,
        author_override: None,
        folder: Some("M3 Bookshelf".into()),
    }
}

fn assert_blob_headers(response: &Response) {
    let headers = response.headers();
    assert_eq!(headers[header::CONTENT_TYPE], "application/octet-stream");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(
        headers[header::CONTENT_DISPOSITION].to_str().unwrap(),
        format!("attachment; filename=\"{BOOK_SHA256}.bin\"")
    );
    assert_eq!(
        headers[header::CONTENT_SECURITY_POLICY],
        "sandbox; default-src 'none'"
    );
}

async fn assert_blob_error(response: Response, status: StatusCode, code: ErrorCode) {
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    assert!(!response.headers().contains_key(header::CONTENT_DISPOSITION));
    assert!(!response.headers().contains_key(header::CONTENT_RANGE));
    let body = checked_body(response, status).await;
    let text = std::str::from_utf8(&body).expect("error body is UTF-8 JSON");
    assert!(
        !text.contains(&BOOK_MARKDOWN[..16]) && !text.contains("Zephyr-only tide ledger."),
        "error leaked private book bytes"
    );
    let error: ApiErrorPayload = serde_json::from_str(text).expect("decode blob error");
    assert_eq!(error.code, code);
    if code == ErrorCode::BlobMissing {
        assert!(error.retryable, "a missing local CAS object is retryable");
    }
}

#[tokio::test]
async fn legacy_service_workers_unregister_and_clear_caches() {
    let app = TestApp::new();
    for path in ["/sw.js", "/service-worker.js"] {
        let request = Request::get(path).body(Body::empty()).unwrap();
        let response = app.router.clone().oneshot(request).await.unwrap();
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/javascript; charset=utf-8",
            "{path}"
        );
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "no-store, no-cache, must-revalidate, max-age=0",
            "{path}"
        );
        let body = checked_body(response, StatusCode::OK).await;
        let script = std::str::from_utf8(&body).unwrap();
        assert!(script.contains("self.registration.unregister()"), "{path}");
        assert!(script.contains("caches.delete"), "{path}");
    }
}

#[tokio::test]
async fn chunked_bookshelf_blob_ranges_and_tenant_boundaries() {
    let app = TestApp::new();
    let (zephyr, alice) = app.setup_tenants().await;
    let admin = app.api(Some(&zephyr.session_token));
    let member = app.api(Some(&alice.session_token));
    let path = format!("/blobs/{BOOK_SHA256}");
    upload_book(&admin).await;

    // Completing an upload does not by itself authorize serving that blob.
    assert_blob_error(
        admin.get(&path, None).await,
        StatusCode::FORBIDDEN,
        ErrorCode::Forbidden,
    )
    .await;

    let book: ImportLibraryFileResponse = admin
        .post_json("/library/import", &book_import(), StatusCode::OK)
        .await;
    assert_eq!(book.document.kind, DocumentKind::LibraryItem);
    assert_eq!(book.meta.format, LibraryFormat::Markdown);
    assert_eq!(book.chapters_count, 2);
    assert_eq!(book.meta.linear_chapters, 2);
    assert_eq!(book.meta.blob_sha256.as_deref(), Some(BOOK_SHA256));
    for (index, title, paragraph) in [
        (0, "Atlas of Tides", "Zephyr-only tide ledger."),
        (1, "Harbor Signals", "Paragraph cache for moonglass."),
    ] {
        let chapter: DocumentChapterView = admin
            .get_json(&format!("/documents/{}/chapters/{index}", book.document.id))
            .await;
        assert_eq!(chapter.document_id, book.document.id);
        assert_eq!(chapter.chapter_index, index);
        assert_eq!(chapter.coordinates.chapter_index, index);
        assert_eq!(chapter.title, title);
        assert!(chapter.plain_text.contains(paragraph));
    }

    let full = admin.get(&path, None).await;
    assert_blob_headers(&full);
    assert_eq!(
        checked_body(full, StatusCode::OK).await.as_ref(),
        BOOK_MARKDOWN.as_bytes()
    );
    let range = admin.get(&path, Some(FIRST_RANGE)).await;
    assert_blob_headers(&range);
    assert_eq!(
        range.headers()[header::CONTENT_RANGE].to_str().unwrap(),
        format!("bytes 0-15/{}", BOOK_MARKDOWN.len())
    );
    assert_eq!(
        checked_body(range, StatusCode::PARTIAL_CONTENT)
            .await
            .as_ref(),
        &BOOK_MARKDOWN.as_bytes()[..16]
    );

    assert_blob_error(
        member.get(&path, None).await,
        StatusCode::FORBIDDEN,
        ErrorCode::Forbidden,
    )
    .await;

    // A valid event may create an Alice projection for the digest, but not a CAS object.
    let claimed_id = "alice-cas-reference";
    let claim: CommitBatchResponse = member
        .post_json(
            "/events/commit",
            &CommitBatchRequest {
                commands: vec![DomainCommand::ImportLibraryDocument {
                    document_id: claimed_id.into(),
                    source_id: None,
                    format: LibraryFormat::Markdown,
                    title: "Alice's metadata-only book".into(),
                    author: None,
                    summary: String::new(),
                    published_at: REVIEWED_AT,
                    blob_sha256: Some(BOOK_SHA256.into()),
                    blob_mime: Some(BOOK_MIME.into()),
                    blob_bytes: Some(BOOK_MARKDOWN.len() as u64),
                    total_chapters: 2,
                    linear_chapters: 2,
                    toc: Vec::new(),
                    language: None,
                    isbn: None,
                    publisher: None,
                    revision_id: "alice-revision-1".into(),
                }],
            },
            StatusCode::OK,
        )
        .await;
    assert_eq!(claim.applied_events.len(), 1);
    let claimed: DocumentView = member
        .get_json(&format!("/documents/detail?id={claimed_id}"))
        .await;
    assert_eq!(
        claimed.library_meta.unwrap().blob_sha256.as_deref(),
        Some(BOOK_SHA256)
    );
    for range in [None, Some(FIRST_RANGE)] {
        assert_blob_error(
            member.get(&path, range).await,
            StatusCode::NOT_FOUND,
            ErrorCode::BlobMissing,
        )
        .await;
    }
    let import = member.post("/library/import", &book_import()).await;
    assert_blob_error(import, StatusCode::NOT_FOUND, ErrorCode::BlobMissing).await;

    let owner_cas = app.state.user_cas(&zephyr.user.id).unwrap();
    let member_cas = app.state.user_cas(&alice.user.id).unwrap();
    let owner_path = owner_cas.blob_path(BOOK_SHA256).unwrap();
    let member_path = member_cas.blob_path(BOOK_SHA256).unwrap();
    assert_ne!(owner_path, member_path);
    assert_eq!(std::fs::read(owner_path).unwrap(), BOOK_MARKDOWN.as_bytes());
    assert!(
        !member_path.exists(),
        "a metadata claim must not materialize a file"
    );
}

async fn exercise_study_endpoints(admin: &Api<'_>, book: &DocumentView) -> TranslateBlocksRequest {
    let request = TranslateBlocksRequest {
        document_id: book.id.clone(),
        chapter_index: 1,
        block_indices: vec![1, 2],
        target_lang: "zh".into(),
        provider_id: Some("local_neural".into()),
    };
    let translated: TranslateBlocksResponse = admin
        .post_json("/translation/blocks", &request, StatusCode::OK)
        .await;
    let chapter: DocumentChapterView = admin
        .get_json(&format!("/documents/{}/chapters/1", book.id))
        .await;
    assert_eq!(translated.document_id, book.id);
    assert_eq!(translated.content_sha256, chapter.content_sha256);
    assert_eq!(translated.items.len(), 2);
    for (item, (index, source, expected)) in translated.items.iter().zip([
        (1, "Hello world.", "你好世界"),
        (2, "Paragraph cache for moonglass.", "段落缓存"),
    ]) {
        assert_eq!(item.chapter_index, 1);
        assert_eq!(item.block_index, index);
        assert_eq!(item.source_text, source);
        assert!(item.translated_text.contains(expected));
        assert_eq!(item.provider_id, "local_neural");
        assert!(!item.cached);
    }
    let after: DocumentView = admin
        .get_json(&format!("/documents/detail?id={}", book.id))
        .await;
    assert!(
        !after.state.is_read,
        "opening/translating must leave the book unread"
    );
    assert!(after.state.cursor.is_none());

    let imported: ImportDictionaryResponse = admin
        .post_json(
            "/dictionary/import",
            &json!({ "format": "tsv", "content": format!("moonglass\t{VOCAB_DEFINITION}\n") }),
            StatusCode::OK,
        )
        .await;
    assert_eq!(imported.imported_entries, 1);
    let lookup: DictionaryLookupResponse = admin.get_json("/dictionary/lookup?q=MOONGLASS").await;
    let entry = lookup.exact.expect("look up the imported moonglass entry");
    assert_eq!(entry.lemma, "moonglass");
    assert_eq!(entry.definition, VOCAB_DEFINITION);

    let card_id = vocab::deterministic_vocab_card_id(&entry.lemma, "en");
    let commit: CommitBatchResponse = admin
        .post_json(
            "/events/commit",
            &CommitBatchRequest {
                commands: vec![DomainCommand::UpsertVocabCard {
                    id: card_id.clone(),
                    word: entry.word,
                    normalized_lemma: entry.lemma,
                    phonetic: entry.phonetic,
                    definition: entry.definition,
                    translation: entry.translation,
                    document_id: Some(book.id.clone()),
                    chapter_index: 1,
                    block_index: 2,
                    sentence_index: 0,
                    context_sentence: "Paragraph cache for moonglass.".into(),
                    source_title: Some(book.title.clone()),
                    fsrs: vocab::initial_fsrs_state(REVIEWED_AT),
                }],
            },
            StatusCode::OK,
        )
        .await;
    assert_eq!(commit.applied_events.len(), 1);
    let review: ReviewVocabCardResponse = admin
        .post_json(
            "/vocab/review",
            &ReviewVocabCardRequest {
                card_id: card_id.clone(),
                rating: VocabReviewRating::Good,
                now_ms: Some(REVIEWED_AT),
            },
            StatusCode::OK,
        )
        .await;
    assert_eq!(review.review.card_id, card_id);
    assert_eq!(review.review.rating, VocabReviewRating::Good);
    assert_eq!(review.card.fsrs.state, VocabCardState::Review);
    assert_eq!(review.card.fsrs.reps, 1);
    assert_eq!(review.card.fsrs.last_reviewed_at, Some(REVIEWED_AT));
    assert_eq!(review.review.next_due_at, review.card.fsrs.due_at);
    assert!(review.card.fsrs.due_at > REVIEWED_AT);

    let stats: VocabStatsSnapshot = admin.get_json("/vocab/stats").await;
    assert_eq!(
        (stats.total_cards, stats.total_reviews, stats.review_count),
        (1, 1, 1)
    );
    let cards: Vec<VocabCard> = admin.get_json("/vocab/cards?due_only=false").await;
    assert_eq!(cards, [review.card]);
    request
}

fn seed_external_operational_rows(store: &UserStore, source_id: &str, provider_id: &str) {
    // All other rows come from HTTP requests. Seed observations of external peers/providers
    // without contacting them, so rebuild coverage doesn't pass on empty tables.
    store
        .with_immediate_tx(|tx| {
            tx.execute(
                "INSERT INTO source_fetch_states (source_id, etag) VALUES (?1, 'fixture-etag')",
                [source_id],
            )?;
            tx.execute(
                "INSERT INTO sync_peers (peer_key, server_url, last_pulled_remote_seq)
                 VALUES ('legacy-peer', 'https://example.test', 3)",
                [],
            )?;
            tx.execute(
                "INSERT INTO translation_provider_runtime
                    (provider_id, consecutive_failures, updated_at)
                 VALUES (?1, 1, 1000)",
                [provider_id],
            )?;
            let peer_hmac = "a".repeat(64);
            let peer_id = "b".repeat(32);
            let pack_id = "c".repeat(32);
            tx.execute(
                "INSERT INTO e2ee_peers (peer_hmac_hex, peer_id_hex, last_pack_seq, last_seen_at)
                 VALUES (?1, ?2, 1, 1000)",
                [&peer_hmac, &peer_id],
            )?;
            tx.execute(
                "INSERT INTO e2ee_processed_packs
                    (peer_hmac_hex, pack_seq, pack_id_hex, processed_at)
                 VALUES (?1, 1, ?2, 1000)",
                [&peer_hmac, &pack_id],
            )?;
            Ok(())
        })
        .expect("seed external operational state");
}

fn operational_rows(store: &UserStore, table: &str) -> Vec<Vec<String>> {
    store
        .with_connection(|conn| {
            let mut stmt = conn.prepare(&format!("SELECT * FROM {table}"))?;
            let columns = stmt.column_count();
            let rows = stmt.query_map([], |row| {
                (0..columns)
                    .map(|index| row.get_ref(index).map(|value| format!("{value:?}")))
                    .collect::<Result<Vec<_>, _>>()
            })?;
            let mut rows = rows.collect::<Result<Vec<_>, _>>()?;
            rows.sort_unstable();
            Ok(rows)
        })
        .unwrap_or_else(|err| panic!("snapshot {table}: {err}"))
}

async fn assert_encrypted_remote_objects(config: &ConfigureE2eeRequest, report: &E2eeSyncReport) {
    let remote = memory_store_for_namespace(&config.endpoint_url, &config.bucket_or_root);
    let listing = remote.list_prefix("peers/").await.unwrap();
    let packs: Vec<_> = listing
        .iter()
        .filter(|item| item.key.ends_with(".lpk"))
        .collect();
    assert_eq!(packs.len(), report.pushed_packs);
    for pack in packs {
        let bytes = remote.get_object(&pack.key).await.unwrap().unwrap();
        assert_eq!(
            parse_lpk1_header(&bytes).unwrap().wrap_generation,
            report.wrap_generation
        );
    }

    let blobs = remote.list_prefix("blobs/").await.unwrap();
    assert_eq!(blobs.len(), 1);
    assert!(blobs[0].key.ends_with(".lblob"));
    assert!(
        !blobs[0].key.contains(BOOK_SHA256),
        "remote blobs must use opaque names"
    );
    let ciphertext = remote.get_object(&blobs[0].key).await.unwrap().unwrap();
    let header = parse_lblob1_header(&ciphertext).expect("read encrypted CAS framing");
    assert_eq!(header.plaintext_len, BOOK_MARKDOWN.len() as u64);
    assert_eq!(header.wrap_generation, report.wrap_generation);
    assert!(!ciphertext
        .windows(BOOK_MARKDOWN.len())
        .any(|bytes| bytes == BOOK_MARKDOWN.as_bytes()));
}

#[tokio::test]
async fn offline_study_e2ee_guards_and_rebuild_preserve_m3_state() {
    let app = TestApp::new();
    let (zephyr, alice) = app.setup_tenants().await;
    let admin = app.api(Some(&zephyr.session_token));
    let member = app.api(Some(&alice.session_token));
    upload_book(&admin).await;
    let book: ImportLibraryFileResponse = admin
        .post_json("/library/import", &book_import(), StatusCode::OK)
        .await;
    assert!(!book.document.state.is_read);
    let translate = exercise_study_endpoints(&admin, &book.document).await;

    let private_provider = UpsertTranslationProviderRequest {
        id: Some("private-fixture".into()),
        name: "Private fixture (not contacted)".into(),
        kind: TranslationProviderKind::OpenAiCompatible,
        endpoint_url: Some("http://127.0.0.1:9/v1".into()),
        model: None,
        api_key: None,
        allow_private_endpoint: true,
        enabled: true,
    };
    let forbidden: ApiErrorPayload = member
        .post_json(
            "/translation/providers",
            &private_provider,
            StatusCode::FORBIDDEN,
        )
        .await;
    assert_eq!(forbidden.code, ErrorCode::Forbidden);
    let provider: TranslationProviderConfig = admin
        .post_json("/translation/providers", &private_provider, StatusCode::OK)
        .await;
    assert!(provider.allow_private_endpoint);

    let config = ConfigureE2eeRequest {
        enabled: true,
        backend: E2eeBackendKind::Memory,
        endpoint_url: String::new(),
        bucket_or_root: format!("m3-http-{}", zephyr.user.id),
        region: None,
        access_key_or_user: None,
        secret_key_or_password: None,
        passphrase: Some(VAULT_PASSPHRASE.into()),
        allow_private_endpoint: false,
    };
    let reused = ConfigureE2eeRequest {
        passphrase: Some(ADMIN_PASSWORD.into()),
        ..config.clone()
    };
    let rejected: ApiErrorPayload = admin
        .post_json("/e2ee/configure", &reused, StatusCode::BAD_REQUEST)
        .await;
    assert_eq!(rejected.code, ErrorCode::ValidationFailed);
    assert!(rejected.message.contains("login password"));
    let private = ConfigureE2eeRequest {
        allow_private_endpoint: true,
        bucket_or_root: format!("m3-http-{}", alice.user.id),
        ..config.clone()
    };
    let forbidden: ApiErrorPayload = member
        .post_json("/e2ee/configure", &private, StatusCode::FORBIDDEN)
        .await;
    assert_eq!(forbidden.code, ErrorCode::Forbidden);
    let member_memory = ConfigureE2eeRequest {
        allow_private_endpoint: false,
        bucket_or_root: format!("m3-http-mem-{}", alice.user.id),
        ..config.clone()
    };
    let forbidden_mem: ApiErrorPayload = member
        .post_json("/e2ee/configure", &member_memory, StatusCode::FORBIDDEN)
        .await;
    assert_eq!(forbidden_mem.code, ErrorCode::Forbidden);
    let status: E2eeStatusSnapshot = admin
        .post_json("/e2ee/configure", &config, StatusCode::OK)
        .await;
    assert_eq!(status.backend, E2eeBackendKind::Memory);
    assert!(status.enabled && status.initialized && status.unlocked);

    let sync: E2eeSyncReport = admin.post_empty("/e2ee/sync").await;
    assert!(sync.pushed_packs > 0);
    assert!(sync.pushed_events > 0);
    assert_eq!(sync.uploaded_blobs, 1);
    assert_encrypted_remote_objects(&config, &sync).await;

    let pending = "An unfinished bookshelf upload.";
    let pending_sha = chapter_content_sha256(pending);
    let upload = init_upload(&admin, &pending_sha, pending.len()).await;
    let upload_path = format!("/blobs/uploads/{}", upload.upload_id);
    let (first, second) = pending.as_bytes().split_at(pending.len() / 2);
    let response = admin.put_chunk(&upload_path, 0, first).await;
    let staged: BlobUploadSession = response_json(response, StatusCode::OK).await;
    assert_eq!(staged.received_bytes, first.len() as u64);
    let store = app.state.user_store(&zephyr.user.id).unwrap();
    let source_id = book
        .document
        .source_id
        .as_deref()
        .expect("bookshelf source id");
    seed_external_operational_rows(&store, source_id, &provider.id);
    let operational_before: Vec<_> = OPERATIONAL_TABLES
        .iter()
        .map(|&table| (table, operational_rows(&store, table)))
        .collect();
    let chapter_path = format!("/documents/{}/chapters/1", book.document.id);
    let before: Value = admin.get_json("/workspace").await;
    let chapter_before: DocumentChapterView = admin.get_json(&chapter_path).await;
    let vault_before: Value = admin.get_json("/e2ee/status").await;
    let dictionary_before: Value = admin.get_json("/dictionary/lookup?q=moonglass").await;
    let stats_before: Value = admin.get_json("/vocab/stats").await;

    let report: RebuildReport = admin.post_empty("/maintenance/rebuild-projections").await;
    assert_eq!(report.replayed_events, sync.head_seq);
    assert_eq!(
        report.documents_count,
        before["documents"].as_array().unwrap().len()
    );
    assert_eq!(admin.get_json::<Value>("/workspace").await, before);
    assert_eq!(
        admin.get_json::<DocumentChapterView>(&chapter_path).await,
        chapter_before
    );
    let hits: Vec<SearchHit> = admin.get_json("/search?q=moonglass").await;
    assert!(hits.iter().any(|hit| hit.document_id == book.document.id));
    for (table, rows) in operational_before {
        assert!(!rows.is_empty(), "no fixture rows in {table}");
        assert_eq!(
            operational_rows(&store, table),
            rows,
            "rebuild changed {table}"
        );
    }
    assert_eq!(admin.get_json::<Value>("/e2ee/status").await, vault_before);
    assert_eq!(admin.get_json::<Value>("/vocab/stats").await, stats_before);
    assert_eq!(
        admin
            .get_json::<Value>("/dictionary/lookup?q=moonglass")
            .await,
        dictionary_before
    );
    let cached: TranslateBlocksResponse = admin
        .post_json("/translation/blocks", &translate, StatusCode::OK)
        .await;
    assert_eq!(cached.items.len(), 2);
    assert!(cached.items.iter().all(|item| item.cached));

    let blob = admin.get(&format!("/blobs/{BOOK_SHA256}"), None).await;
    assert_eq!(
        checked_body(blob, StatusCode::OK).await.as_ref(),
        BOOK_MARKDOWN.as_bytes()
    );
    let response = admin.put_chunk(&upload_path, first.len(), second).await;
    let resumed: BlobUploadSession = response_json(response, StatusCode::OK).await;
    assert_eq!(resumed.received_bytes, pending.len() as u64);
    let completed: BlobObjectMeta = admin.post_empty(&format!("{upload_path}/complete")).await;
    assert_eq!(completed.state, BlobObjectState::Ready);
    assert_eq!(completed.sha256, pending_sha);

    // Gate 2 M-B: DELETE /blobs/uploads/{upload_id} aborts unfinished sessions cleanly.
    let aborted_body = "Aborted unfinished upload session.";
    let aborted_sha = chapter_content_sha256(aborted_body);
    let aborted_upload = init_upload(&admin, &aborted_sha, aborted_body.len()).await;
    let abort_path = format!("/blobs/uploads/{}", aborted_upload.upload_id);
    let abort_resp = admin
        .send(admin.request(Method::DELETE, &abort_path), Body::empty())
        .await;
    let abort_json: Value = response_json(abort_resp, StatusCode::OK).await;
    assert_eq!(abort_json["aborted"], Value::Bool(true));
    let abort_again = admin
        .send(admin.request(Method::DELETE, &abort_path), Body::empty())
        .await;
    let abort_again_json: Value = response_json(abort_again, StatusCode::OK).await;
    assert_eq!(abort_again_json["aborted"], Value::Bool(false));

    let idle: E2eeSyncReport = admin.post_empty("/e2ee/sync").await;
    assert_eq!((idle.pushed_packs, idle.uploaded_blobs), (0, 0));
}
