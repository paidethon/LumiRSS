//! Headless parity through the actual Tauri desktop state, with no lumid or network access.

#![forbid(unsafe_code)]

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use lumi_core::{
    dictionary,
    models::{
        ConfigureE2eeRequest, DocumentChapterView, DocumentKind, E2eeBackendKind, EventActor,
        ImportDictionaryRequest, ImportLibraryFileRequest, ImportLibraryFileResponse,
        LibraryFormat, ReviewVocabCardRequest, ReviewVocabCardResponse, RuntimeHabitat,
        SyncRunState, TranslateBlocksRequest, VocabCardState, VocabReviewRating,
    },
    vocab::{self, UpsertVocabCardInput, DAY_MS},
    ErrorCode,
};
use lumi_desktop_lib::DesktopStoreState;
use tempfile::tempdir;

const BOOK: &[u8] = b"# Window Seat\n\nA first chapter for offline reading.\n\
    \n# Lanterns\n\nHello world.\n\nA moonglass lantern.\n";
const NEWSLETTER: &[u8] = b"From: Tide Editor <editor@example.test>\r\n\
    To: Reader <reader@example.test>\r\n\
    Subject: Offline Harbor Dispatch\r\n\
    Message-ID: <offline-harbor@example.test>\r\n\
    Date: Mon, 02 Feb 2026 08:00:00 +0000\r\n\
    MIME-Version: 1.0\r\n\
    Content-Type: text/plain; charset=utf-8\r\n\r\n\
    The tide is turning.\r\n";
const DEFINITION: &str = "Fictional glass that stores moonlight.";
const REVIEWED_AT: i64 = 1_735_000_000_000;

async fn import_bytes(
    desktop: &DesktopStoreState,
    filename: &str,
    bytes: &[u8],
) -> ImportLibraryFileResponse {
    desktop
        .import_library_file(ImportLibraryFileRequest {
            filename: filename.into(),
            mime: None,
            data_base64: Some(BASE64.encode(bytes)),
            blob_sha256: None,
            title_override: None,
            author_override: None,
            folder: Some("Offline Bookshelf".into()),
        })
        .await
        .unwrap_or_else(|err| panic!("import {filename}: {err}"))
}

async fn chapter(desktop: &DesktopStoreState, id: &str, index: u32) -> DocumentChapterView {
    desktop
        .get_document_chapter(id.into(), index)
        .await
        .expect("load local chapter")
        .unwrap_or_else(|| panic!("missing chapter {index} of {id}"))
}

async fn blob_bytes(
    desktop: &DesktopStoreState,
    sha256: &str,
    start: Option<u64>,
    end: Option<u64>,
) -> Vec<u8> {
    let payload = desktop
        .read_blob_range(sha256.into(), start, end)
        .await
        .expect("read referenced local CAS bytes");
    BASE64
        .decode(payload.bytes_base64)
        .expect("decode desktop blob response")
}

fn add_and_review_card(
    desktop: &DesktopStoreState,
    document_id: &str,
    definition: &str,
) -> ReviewVocabCardResponse {
    let command = vocab::build_upsert_vocab_command(&UpsertVocabCardInput {
        word: "moonglass",
        lang: "en",
        phonetic: None,
        definition,
        translation: None,
        document_id: Some(document_id),
        chapter_index: 1,
        block_index: 2,
        sentence_index: 0,
        context_sentence: "A moonglass lantern.",
        source_title: None,
        now_ms: REVIEWED_AT,
    });
    desktop
        .store
        .commit_events(EventActor::User, &[command])
        .expect("project local vocabulary card");
    let review = vocab::commit_vocab_review(
        &desktop.store,
        &ReviewVocabCardRequest {
            card_id: vocab::deterministic_vocab_card_id("moonglass", "en"),
            rating: VocabReviewRating::Good,
            now_ms: Some(REVIEWED_AT),
        },
    )
    .expect("commit offline FSRS review");
    assert_eq!(review.card.fsrs.state, VocabCardState::Review);
    assert_eq!(review.card.fsrs.reps, 1);
    assert_eq!(review.card.fsrs.last_reviewed_at, Some(REVIEWED_AT));
    assert!(review.card.fsrs.due_at > REVIEWED_AT);
    review
}

#[tokio::test]
async fn desktop_bootstraps_and_rebuilds_its_bookshelf_and_study_state_offline() {
    let dir = tempdir().expect("create offline desktop directory");
    let desktop = DesktopStoreState::open_for_dir(dir.path()).expect("open desktop state");
    let boot = DesktopStoreState::bootstrap_status();
    assert_eq!(boot.habitat, RuntimeHabitat::DesktopLocal);
    assert!(!boot.needs_setup);
    assert!(!boot.allow_public_registration);
    assert_eq!(boot.current_user.expect("synthetic local user").id, "local");
    assert!(!dir.path().join("control.sqlite").exists());
    let remote_sync = desktop
        .sync
        .status()
        .await
        .expect("read remote sync status");
    assert_eq!(remote_sync.state, SyncRunState::Disabled);
    assert!(remote_sync.server_url.is_none());
    assert!(remote_sync.remote_user_id.is_none());

    let book = import_bytes(&desktop, "window-seat.md", BOOK).await;
    let email = import_bytes(&desktop, "dispatch.eml", NEWSLETTER).await;
    assert_eq!(book.document.kind, DocumentKind::LibraryItem);
    assert_eq!(book.meta.format, LibraryFormat::Markdown);
    assert_eq!(book.chapters_count, 2);
    assert_eq!(email.document.kind, DocumentKind::LibraryItem);
    assert_eq!(email.meta.format, LibraryFormat::Email);
    assert_eq!(email.document.title, "Offline Harbor Dispatch");
    assert_eq!(email.document.author.as_deref(), Some("Tide Editor"));
    assert_eq!(email.chapters_count, 1);

    let book_id = book.document.id.as_str();
    let email_id = email.document.id.as_str();
    let first = chapter(&desktop, book_id, 0).await;
    let second = chapter(&desktop, book_id, 1).await;
    let dispatch = chapter(&desktop, email_id, 0).await;
    assert_eq!(first.title, "Window Seat");
    assert!(first
        .plain_text
        .contains("A first chapter for offline reading."));
    assert_eq!(second.title, "Lanterns");
    assert_eq!(second.coordinates.chapter_index, 1);
    assert!(second.plain_text.contains("A moonglass lantern."));
    assert_eq!(dispatch.title, email.document.title);
    assert_eq!(dispatch.plain_text, "The tide is turning.");
    assert!(dispatch
        .content_html
        .contains("<p>The tide is turning.</p>"));

    let book_sha = book.blob_sha256.as_deref().expect("book CAS digest");
    let email_sha = email.blob_sha256.as_deref().expect("newsletter CAS digest");
    assert_eq!(blob_bytes(&desktop, book_sha, None, None).await, BOOK);
    assert_eq!(
        blob_bytes(&desktop, book_sha, Some(5), Some(20)).await,
        &BOOK[5..=20]
    );
    assert_eq!(
        blob_bytes(&desktop, email_sha, None, None).await,
        NEWSLETTER
    );
    let unreferenced = desktop
        .cas
        .put_verified_bytes(&desktop.store, b"Stored but not shelved", "text/plain")
        .expect("put orphan fixture in the same physical CAS");
    let denied = desktop
        .read_blob_range(unreferenced.sha256, None, None)
        .await
        .expect_err("deny even locally present but unreferenced blobs");
    assert_eq!(denied.code(), ErrorCode::Forbidden);

    let translate = TranslateBlocksRequest {
        document_id: book_id.to_owned(),
        chapter_index: 1,
        block_indices: vec![1],
        target_lang: "zh".into(),
        provider_id: Some("local_neural".into()),
    };
    let translated = desktop
        .translate_blocks(translate.clone())
        .await
        .expect("translate offline");
    assert_eq!(translated.content_sha256, second.content_sha256);
    assert_eq!(translated.items.len(), 1);
    let item = &translated.items[0];
    assert_eq!(item.source_text, "Hello world.");
    assert!(item.translated_text.contains("你好世界"));
    assert_eq!(item.provider_id, "local_neural");
    assert!(!item.cached);
    let reading_state = desktop.store.get_document(book_id).unwrap().unwrap().state;
    assert!(!reading_state.is_read);

    let imported = dictionary::import_dictionary_corpus(
        &desktop.store,
        &ImportDictionaryRequest {
            format: "tsv".into(),
            content: format!("moonglass\t{DEFINITION}\n"),
        },
    )
    .expect("import local dictionary corpus");
    assert_eq!(imported.imported_entries, 1);
    let entry = dictionary::lookup_word(&desktop.store, "MOONGLASS", 5)
        .expect("look up word offline")
        .exact
        .expect("find imported word");
    assert_eq!(entry.lemma, "moonglass");
    assert_eq!(entry.definition, DEFINITION);
    let review = add_and_review_card(&desktop, book_id, &entry.definition);

    let before = desktop
        .store
        .snapshot()
        .expect("snapshot live desktop projections");
    let report = desktop
        .store
        .rebuild_projections()
        .expect("replay desktop event log");
    let after = desktop
        .store
        .snapshot()
        .expect("snapshot rebuilt desktop projections");
    assert_eq!(report.replayed_events, before.head_seq);
    assert_eq!(report.documents_count, before.documents.len());
    assert_eq!(
        serde_json::to_value(after).unwrap(),
        serde_json::to_value(before).unwrap()
    );
    assert_eq!(chapter(&desktop, book_id, 0).await, first);
    assert_eq!(chapter(&desktop, book_id, 1).await, second);
    assert_eq!(chapter(&desktop, email_id, 0).await, dispatch);
    assert_eq!(blob_bytes(&desktop, book_sha, None, None).await, BOOK);
    assert_eq!(
        dictionary::lookup_word(&desktop.store, "moonglass", 5)
            .unwrap()
            .exact,
        Some(entry)
    );
    assert_eq!(
        vocab::get_vocab_card(&desktop.store, &review.card.id).unwrap(),
        Some(review.card)
    );
    let stats = vocab::get_vocab_stats(&desktop.store, REVIEWED_AT).unwrap();
    assert_eq!(stats.total_reviews, 1);
    let cached = desktop
        .translate_blocks(translate)
        .await
        .expect("reuse offline translation");
    assert_eq!(cached.items.len(), 1);
    assert!(cached.items[0].cached);
    assert_eq!(cached.items[0].translated_text, item.translated_text);
}

#[tokio::test]
async fn desktop_peers_exchange_books_cas_and_reviews_through_memory_e2ee() {
    let dir_a = tempdir().expect("desktop A data directory");
    let dir_b = tempdir().expect("desktop B data directory");
    let desktop_a = DesktopStoreState::open_for_dir(dir_a.path()).expect("start desktop A");
    let desktop_b = DesktopStoreState::open_for_dir(dir_b.path()).expect("start desktop B");
    let book = import_bytes(&desktop_a, "window-seat.md", BOOK).await;
    let book_id = book.document.id.as_str();
    let book_sha = book.blob_sha256.as_deref().expect("book CAS digest");
    let review = add_and_review_card(&desktop_a, book_id, DEFINITION);
    assert!(desktop_b
        .get_document_chapter(book_id.to_owned(), 1)
        .await
        .unwrap()
        .is_none());
    assert!(vocab::get_vocab_card(&desktop_b.store, &review.card.id)
        .unwrap()
        .is_none());

    // Independent coordinators and stores, sharing only the process-local remote namespace.
    let namespace = dir_a.path().file_name().unwrap().to_string_lossy();
    let config = ConfigureE2eeRequest {
        enabled: true,
        backend: E2eeBackendKind::Memory,
        endpoint_url: String::new(),
        bucket_or_root: format!("m3-desktop-{namespace}"),
        region: None,
        access_key_or_user: None,
        secret_key_or_password: None,
        passphrase: Some("offline fixture vault: two lanterns on the pier".into()),
        allow_private_endpoint: false,
    };
    let state_a = desktop_a
        .configure_e2ee(config.clone())
        .await
        .expect("initialize memory vault");
    let state_b = desktop_b
        .configure_e2ee(config)
        .await
        .expect("join memory vault");
    assert!(state_a.enabled && state_a.initialized && state_a.unlocked);
    assert!(state_b.enabled && state_b.initialized && state_b.unlocked);
    assert_eq!(state_a.backend, E2eeBackendKind::Memory);
    assert_eq!(state_b.backend, E2eeBackendKind::Memory);
    assert_eq!(state_a.vault_id, state_b.vault_id);
    assert_ne!(state_a.local_peer_id, state_b.local_peer_id);

    let push = desktop_a
        .trigger_e2ee_sync()
        .await
        .expect("push A's book and review");
    assert!(push.pushed_packs > 0);
    assert_eq!(push.uploaded_blobs, 1);
    let pull = desktop_b
        .trigger_e2ee_sync()
        .await
        .expect("pull A's book and review onto B");
    assert!(pull.pulled_packs > 0);
    assert!(pull.pulled_events_accepted > 0);
    assert_eq!(pull.downloaded_blobs, 1);
    assert_eq!(
        desktop_b.store.get_library_document_meta(book_id).unwrap(),
        Some(book.meta)
    );
    for index in 0..2 {
        assert_eq!(
            chapter(&desktop_b, book_id, index).await,
            chapter(&desktop_a, book_id, index).await
        );
    }
    assert_eq!(blob_bytes(&desktop_b, book_sha, None, None).await, BOOK);
    let synced_card = vocab::get_vocab_card(&desktop_b.store, &review.card.id).unwrap();
    assert_eq!(synced_card.as_ref(), Some(&review.card));
    let stats = vocab::get_vocab_stats(&desktop_b.store, REVIEWED_AT).unwrap();
    assert_eq!(stats.total_reviews, 1);

    // B adds a different shelf item and reviews the synced card; A must receive both back.
    let email = import_bytes(&desktop_b, "dispatch.eml", NEWSLETTER).await;
    let next_review_at = REVIEWED_AT + 3 * DAY_MS;
    let latest = vocab::commit_vocab_review(
        &desktop_b.store,
        &ReviewVocabCardRequest {
            card_id: review.card.id.clone(),
            rating: VocabReviewRating::Easy,
            now_ms: Some(next_review_at),
        },
    )
    .expect("review synced card on B");
    assert_eq!(latest.card.fsrs.reps, 2);
    assert_eq!(latest.card.fsrs.last_reviewed_at, Some(next_review_at));
    let push_back = desktop_b
        .trigger_e2ee_sync()
        .await
        .expect("push B's changes");
    assert!(push_back.pushed_packs > 0);
    assert_eq!(push_back.uploaded_blobs, 1);
    let pull_back = desktop_a
        .trigger_e2ee_sync()
        .await
        .expect("pull B's changes onto A");
    assert!(pull_back.pulled_events_accepted > 0);
    assert_eq!(pull_back.downloaded_blobs, 1);

    let email_id = email.document.id.as_str();
    let email_sha = email.blob_sha256.as_deref().expect("newsletter CAS digest");
    assert_eq!(
        chapter(&desktop_a, email_id, 0).await,
        chapter(&desktop_b, email_id, 0).await
    );
    assert_eq!(
        blob_bytes(&desktop_a, email_sha, None, None).await,
        NEWSLETTER
    );
    assert_eq!(
        vocab::get_vocab_card(&desktop_a.store, &review.card.id).unwrap(),
        Some(latest.card)
    );
    for desktop in [&desktop_a, &desktop_b] {
        let stats = vocab::get_vocab_stats(&desktop.store, next_review_at).unwrap();
        assert_eq!((stats.total_cards, stats.total_reviews), (1, 2));
    }
}
