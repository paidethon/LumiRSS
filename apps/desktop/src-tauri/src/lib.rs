use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use lumi_core::{
    agent::{AiProviderService, FencedStoreView},
    backup,
    blobs::{CasBlobStore, DEFAULT_ORPHAN_STAGING_TTL_MS},
    capture::list_site_catalog,
    dictionary,
    discovery::DiscoveryOptions,
    e2ee::{can_allow_private_endpoint, E2eeSyncCoordinator},
    error::ApiErrorPayload,
    fetcher::FetchConfig,
    ingest::IngestionCoordinator,
    library::import_library_file,
    mailbox, mcp,
    models::{
        now_ms, AddPluginTrustRootRequest, AgentAskRequest, AgentAskResponse, AgentCardsRequest,
        AgentCardsResponse, AgentSummaryRequest, AgentSummaryResponse, AgentThreadDetail,
        AgentThreadSummary, AiEgressGrant, AiProviderConfig, ApplyFilterRulesRequest,
        ApplyFilterRulesResponse, BackupManifestV1, BackupVerifyReport, BlobObjectMeta,
        BlobUploadInitRequest, BlobUploadSession, BootstrapStatus, CommitBatchRequest,
        CommitBatchResponse, ConfigureE2eeRequest, ConfigureImapRequest, ConfigureSyncRequest,
        DailyDigestRecord, DictionaryLookupResponse, DirectoryExportReport, DocumentChapterView,
        DocumentStreamPage, DocumentStreamQuery, DocumentView, E2eeStatusSnapshot, E2eeSyncReport,
        EvaluatePluginRequest, EvaluatePluginResponse, EventActor, ExtractDocumentRequest,
        ExtractKnowledgeRequest, ExtractKnowledgeResponse, FenceSettings,
        FetchPluginRegistryRequest, FilterRule, GenerateDailyDigestRequest,
        GrantPluginCapabilitiesRequest, ImapMailboxConfig, ImapPullResponse,
        ImportDictionaryRequest, ImportDictionaryResponse, ImportLibraryFileRequest,
        ImportLibraryFileResponse, InstallPluginFromRegistryRequest, InstallPluginPackageRequest,
        InstallPluginRequest, KnowledgeGraphSnapshot, MergeKnowledgeEntityRequest,
        OpmlExportResponse, OpmlImportRequest, OpmlImportResponse, PluginCapabilityAuditEntry,
        PluginRecord, PluginRegistryIndexV1, PluginTrustRoot, PreviewCaptureRequest,
        PreviewCaptureResponse, PutPluginSecretRequest, RebuildReport, RefreshSourcesRequest,
        RefreshSourcesResponse, ReviewVocabCardRequest, ReviewVocabCardResponse,
        RotateE2eePassphraseRequest, RuntimeHabitat, SearchHit, SiteCatalogEntry,
        SiteDiscoverRequest, SiteDiscoverResponse, SubscribeCaptureRequest, SubscribeSourceRequest,
        SubscribeSourceResponse, SyncStatusSnapshot, SynthesisExportBundle, SynthesisExportRequest,
        TranslateBlocksRequest, TranslateBlocksResponse, TranslationProviderConfig,
        UnlockE2eeRequest, UpdateFenceSettingsRequest, UpsertAiEgressGrantRequest,
        UpsertAiProviderRequest, UpsertTranslationProviderRequest, UserRole, UserSummary,
        VocabCard, VocabStatsSnapshot, WorkspaceSnapshot, APP_VERSION, PROTOCOL_VERSION,
    },
    net::{AllowlistPolicy, SsrfGuard},
    plugin,
    secrets::SecretVault,
    sync::DesktopSyncCoordinator,
    synthesis,
    translation::TranslationService,
    vocab, ErrorCode, LumiError, LumiResult, UserStore,
};
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, State};
use tokio::sync::watch;

pub const WORKSPACE_UPDATED_EVENT: &str = "lumi://workspace-updated";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlobReadPayload {
    pub bytes_base64: String,
}

pub struct DesktopStoreState {
    data_dir: PathBuf,
    pub store: Arc<UserStore>,
    pub cas: Arc<CasBlobStore>,
    pub vault: Arc<SecretVault>,
    pub ssrf_guard: SsrfGuard,
    pub ingestor: Arc<IngestionCoordinator>,
    pub sync: Arc<DesktopSyncCoordinator>,
    pub translator: Arc<TranslationService>,
    pub ai: Arc<AiProviderService>,
    pub e2ee: Arc<E2eeSyncCoordinator>,
    _shutdown_tx: watch::Sender<bool>,
}

impl DesktopStoreState {
    /// Opens an offline-first desktop store state rooted at `data_dir` without requiring a GUI
    /// window (used both by Tauri `.setup()` and by headless `m3_desktop_parity` integration tests).
    pub fn open_for_dir(data_dir: impl AsRef<Path>) -> LumiResult<Self> {
        Self::open_for_dir_with_hook(data_dir, None)
    }

    pub fn open_for_dir_with_hook(
        data_dir: impl AsRef<Path>,
        on_applied: Option<Arc<dyn Fn(usize) + Send + Sync>>,
    ) -> LumiResult<Self> {
        let root = data_dir.as_ref();
        fs::create_dir_all(root)?;
        let store = Arc::new(UserStore::open(root.join("lumi.sqlite"))?);
        let cas = Arc::new(CasBlobStore::new(root.join("blobs"))?);
        let _ = cas.gc_orphan_staging(&store, DEFAULT_ORPHAN_STAGING_TTL_MS);
        let vault = Arc::new(SecretVault::new(root.join("secrets.json")));
        let ssrf_guard = SsrfGuard::default();
        let ingestor = IngestionCoordinator::new(ssrf_guard.clone(), FetchConfig::default())?;
        let sync = DesktopSyncCoordinator::new(Arc::clone(&store), Arc::clone(&vault), on_applied)?;
        let translator = Arc::new(TranslationService::new(ssrf_guard.clone()));
        let ai = Arc::new(AiProviderService::new(ssrf_guard.clone()));
        let e2ee = Arc::new(E2eeSyncCoordinator::new(ssrf_guard.clone()));
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);

        Ok(Self {
            data_dir: root.to_path_buf(),
            store,
            cas,
            vault,
            ssrf_guard,
            ingestor,
            sync,
            translator,
            ai,
            e2ee,
            _shutdown_tx: shutdown_tx,
        })
    }

    pub fn bootstrap_status() -> BootstrapStatus {
        BootstrapStatus {
            version: APP_VERSION.to_string(),
            protocol_version: PROTOCOL_VERSION,
            habitat: RuntimeHabitat::DesktopLocal,
            needs_setup: false,
            allow_public_registration: false,
            current_user: Some(UserSummary {
                id: "local".into(),
                username: "Local Library".into(),
                role: UserRole::Admin,
                created_at: 0,
            }),
        }
    }

    pub async fn import_library_file(
        &self,
        req: ImportLibraryFileRequest,
    ) -> LumiResult<ImportLibraryFileResponse> {
        let store = Arc::clone(&self.store);
        let cas = Arc::clone(&self.cas);
        let resp = tokio::task::spawn_blocking(move || import_library_file(&store, &cas, &req))
            .await
            .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;
        self.sync.notify_local_mutation();
        Ok(resp)
    }

    pub async fn get_document_chapter(
        &self,
        document_id: String,
        chapter_index: u32,
    ) -> LumiResult<Option<DocumentChapterView>> {
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || store.get_document_chapter(&document_id, chapter_index))
            .await
            .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))?
    }

    pub async fn read_blob_range(
        &self,
        sha256: String,
        start: Option<u64>,
        end: Option<u64>,
    ) -> LumiResult<BlobReadPayload> {
        if start.is_none() && end.is_some() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Range start offset is required when end offset is provided",
            ));
        }
        let range = start.map(|s| (s, end));
        let store = Arc::clone(&self.store);
        let cas = Arc::clone(&self.cas);
        let read = tokio::task::spawn_blocking(move || {
            cas.authorize_and_read_range(&store, &sha256, range)
        })
        .await
        .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;
        Ok(BlobReadPayload {
            bytes_base64: BASE64_STANDARD.encode(&read.bytes),
        })
    }

    pub async fn translate_blocks(
        &self,
        req: TranslateBlocksRequest,
    ) -> LumiResult<TranslateBlocksResponse> {
        self.translator
            .translate_blocks(Arc::clone(&self.store), Arc::clone(&self.vault), true, req)
            .await
    }

    pub async fn configure_e2ee(
        &self,
        req: ConfigureE2eeRequest,
    ) -> LumiResult<E2eeStatusSnapshot> {
        let allow_private =
            can_allow_private_endpoint(RuntimeHabitat::DesktopLocal, UserRole::Admin);
        self.e2ee
            .configure(
                Arc::clone(&self.store),
                Arc::clone(&self.vault),
                req,
                allow_private,
                None,
            )
            .await
    }

    pub async fn trigger_e2ee_sync(&self) -> LumiResult<E2eeSyncReport> {
        self.e2ee
            .sync_now(
                Arc::clone(&self.store),
                Arc::clone(&self.cas),
                Arc::clone(&self.vault),
            )
            .await
    }
}

fn ipc_err(err: LumiError) -> ApiErrorPayload {
    err.to_payload()
}

fn join_err(err: tokio::task::JoinError) -> ApiErrorPayload {
    ipc_err(LumiError::new(ErrorCode::Internal, err.to_string()))
}

#[tauri::command]
fn lumi_bootstrap() -> BootstrapStatus {
    DesktopStoreState::bootstrap_status()
}

#[tauri::command]
async fn lumi_workspace(
    state: State<'_, DesktopStoreState>,
) -> Result<WorkspaceSnapshot, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || store.snapshot())
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_query_documents(
    state: State<'_, DesktopStoreState>,
    req: DocumentStreamQuery,
) -> Result<DocumentStreamPage, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || store.query_document_stream(&req))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_get_document(
    state: State<'_, DesktopStoreState>,
    document_id: String,
) -> Result<Option<DocumentView>, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || store.get_document(&document_id))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_get_document_chapter(
    state: State<'_, DesktopStoreState>,
    document_id: String,
    chapter_index: u32,
) -> Result<Option<DocumentChapterView>, ApiErrorPayload> {
    state
        .get_document_chapter(document_id, chapter_index)
        .await
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_discover_site(
    state: State<'_, DesktopStoreState>,
    req: SiteDiscoverRequest,
) -> Result<SiteDiscoverResponse, ApiErrorPayload> {
    state
        .ingestor
        .discover_site(
            req,
            DiscoveryOptions {
                configured_rsshub_base_url: None,
                allow_client_rsshub_override: true,
            },
        )
        .await
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_preview_capture(
    state: State<'_, DesktopStoreState>,
    req: PreviewCaptureRequest,
) -> Result<PreviewCaptureResponse, ApiErrorPayload> {
    state
        .ingestor
        .preview_capture(req, AllowlistPolicy::PermitOperatorAllowlist)
        .await
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_subscribe_capture(
    state: State<'_, DesktopStoreState>,
    req: SubscribeCaptureRequest,
) -> Result<SubscribeSourceResponse, ApiErrorPayload> {
    let resp = state
        .ingestor
        .subscribe_capture(
            "local",
            Arc::clone(&state.store),
            req,
            AllowlistPolicy::PermitOperatorAllowlist,
        )
        .await
        .map_err(ipc_err)?;
    state.sync.notify_local_mutation();
    Ok(resp)
}

#[tauri::command]
fn lumi_list_site_catalog() -> Vec<SiteCatalogEntry> {
    list_site_catalog()
}

#[tauri::command]
async fn lumi_list_filter_rules(
    state: State<'_, DesktopStoreState>,
) -> Result<Vec<FilterRule>, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || store.list_filter_rules())
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_apply_filter_rules(
    state: State<'_, DesktopStoreState>,
    req: Option<ApplyFilterRulesRequest>,
) -> Result<ApplyFilterRulesResponse, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let sync = Arc::clone(&state.sync);
    let request = req.unwrap_or_default();
    let resp = tokio::task::spawn_blocking(move || store.apply_filter_rules(&request))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)?;
    if resp.applied_commands > 0 {
        sync.notify_local_mutation();
    }
    Ok(resp)
}

#[tauri::command]
async fn lumi_commit_events(
    state: State<'_, DesktopStoreState>,
    req: CommitBatchRequest,
) -> Result<CommitBatchResponse, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let sync = Arc::clone(&state.sync);
    let resp =
        tokio::task::spawn_blocking(move || store.commit_events(EventActor::User, &req.commands))
            .await
            .map_err(join_err)?
            .map_err(ipc_err)?;

    sync.notify_local_mutation();
    Ok(resp)
}

#[tauri::command]
async fn lumi_subscribe_source(
    state: State<'_, DesktopStoreState>,
    req: SubscribeSourceRequest,
) -> Result<SubscribeSourceResponse, ApiErrorPayload> {
    let resp = state
        .ingestor
        .subscribe_and_fetch("local", Arc::clone(&state.store), req)
        .await
        .map_err(ipc_err)?;
    state.sync.notify_local_mutation();
    Ok(resp)
}

#[tauri::command]
async fn lumi_refresh_sources(
    state: State<'_, DesktopStoreState>,
    req: Option<RefreshSourcesRequest>,
) -> Result<RefreshSourcesResponse, ApiErrorPayload> {
    let resp = state
        .ingestor
        .refresh_sources("local", Arc::clone(&state.store), req.unwrap_or_default())
        .await
        .map_err(ipc_err)?;
    if resp.total_ingested > 0 {
        state.sync.notify_local_mutation();
    }
    Ok(resp)
}

#[tauri::command]
async fn lumi_extract_document(
    state: State<'_, DesktopStoreState>,
    req: ExtractDocumentRequest,
) -> Result<DocumentView, ApiErrorPayload> {
    let doc = state
        .ingestor
        .extract_document_full_text(Arc::clone(&state.store), &req.document_id)
        .await
        .map_err(ipc_err)?;
    state.sync.notify_local_mutation();
    Ok(doc)
}

#[tauri::command]
async fn lumi_import_opml(
    state: State<'_, DesktopStoreState>,
    req: OpmlImportRequest,
) -> Result<OpmlImportResponse, ApiErrorPayload> {
    let resp = state
        .ingestor
        .import_opml("local", Arc::clone(&state.store), req)
        .await
        .map_err(ipc_err)?;
    if resp.imported_sources > 0 {
        state.sync.notify_local_mutation();
    }
    Ok(resp)
}

#[tauri::command]
async fn lumi_export_opml(
    state: State<'_, DesktopStoreState>,
) -> Result<OpmlExportResponse, ApiErrorPayload> {
    state
        .ingestor
        .export_opml(Arc::clone(&state.store), "LumiRSS Local Library")
        .await
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_sync_status(
    state: State<'_, DesktopStoreState>,
) -> Result<SyncStatusSnapshot, ApiErrorPayload> {
    state.sync.status().await.map_err(ipc_err)
}

#[tauri::command]
async fn lumi_configure_sync(
    state: State<'_, DesktopStoreState>,
    req: ConfigureSyncRequest,
) -> Result<SyncStatusSnapshot, ApiErrorPayload> {
    state.sync.configure(req).await.map_err(ipc_err)
}

#[tauri::command]
async fn lumi_trigger_sync(
    state: State<'_, DesktopStoreState>,
) -> Result<SyncStatusSnapshot, ApiErrorPayload> {
    let _ = state.sync.sync_now(true).await.map_err(ipc_err)?;
    state.sync.status().await.map_err(ipc_err)
}

#[tauri::command]
async fn lumi_search(
    state: State<'_, DesktopStoreState>,
    query: String,
    limit: Option<usize>,
) -> Result<Vec<SearchHit>, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let lim = limit.unwrap_or(30);
    tokio::task::spawn_blocking(move || store.search(&query, lim))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_rebuild_projections(
    state: State<'_, DesktopStoreState>,
) -> Result<RebuildReport, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || store.rebuild_projections())
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

// ==================== M3 Pillar 1: CAS Blobs, Bookshelf & Mailbox ====================

#[tauri::command]
async fn lumi_blob_init_upload(
    state: State<'_, DesktopStoreState>,
    req: BlobUploadInitRequest,
) -> Result<BlobUploadSession, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let cas = Arc::clone(&state.cas);
    tokio::task::spawn_blocking(move || cas.init_upload(&store, &req))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_blob_upload_chunk(
    state: State<'_, DesktopStoreState>,
    upload_id: String,
    chunk_base64: String,
    offset: Option<u64>,
) -> Result<BlobUploadSession, ApiErrorPayload> {
    let chunk = BASE64_STANDARD.decode(chunk_base64.trim()).map_err(|_| {
        ipc_err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Invalid Base64 chunk payload",
        ))
    })?;
    let store = Arc::clone(&state.store);
    let cas = Arc::clone(&state.cas);
    tokio::task::spawn_blocking(move || cas.write_chunk(&store, &upload_id, offset, &chunk))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_blob_complete_upload(
    state: State<'_, DesktopStoreState>,
    upload_id: String,
) -> Result<BlobObjectMeta, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let cas = Arc::clone(&state.cas);
    tokio::task::spawn_blocking(move || cas.complete_upload(&store, &upload_id))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_blob_abort_upload(
    state: State<'_, DesktopStoreState>,
    upload_id: String,
) -> Result<bool, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let cas = Arc::clone(&state.cas);
    tokio::task::spawn_blocking(move || cas.abort_upload(&store, &upload_id))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_blob_read(
    state: State<'_, DesktopStoreState>,
    sha256: String,
    start: Option<u64>,
    end: Option<u64>,
) -> Result<BlobReadPayload, ApiErrorPayload> {
    state
        .read_blob_range(sha256, start, end)
        .await
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_import_library_file(
    state: State<'_, DesktopStoreState>,
    req: ImportLibraryFileRequest,
) -> Result<ImportLibraryFileResponse, ApiErrorPayload> {
    state.import_library_file(req).await.map_err(ipc_err)
}

#[tauri::command]
async fn lumi_get_imap_config(
    state: State<'_, DesktopStoreState>,
) -> Result<Option<ImapMailboxConfig>, ApiErrorPayload> {
    let vault = Arc::clone(&state.vault);
    tokio::task::spawn_blocking(move || mailbox::load_imap_config(&vault))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_configure_imap(
    state: State<'_, DesktopStoreState>,
    req: ConfigureImapRequest,
) -> Result<ImapMailboxConfig, ApiErrorPayload> {
    let vault = Arc::clone(&state.vault);
    let guard = state.ssrf_guard.clone();
    tokio::task::spawn_blocking(move || {
        mailbox::save_imap_config(
            &vault,
            &guard,
            AllowlistPolicy::PermitOperatorAllowlist,
            &req,
        )
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_pull_imap(
    state: State<'_, DesktopStoreState>,
) -> Result<ImapPullResponse, ApiErrorPayload> {
    let resp = mailbox::pull_imap_newsletters(
        Arc::clone(&state.store),
        Arc::clone(&state.cas),
        Arc::clone(&state.vault),
    )
    .await
    .map_err(ipc_err)?;
    if resp.imported_documents > 0 {
        state.sync.notify_local_mutation();
    }
    Ok(resp)
}

// ==================== M3 Pillar 2: Translation, Dictionary & FSRS-5 Vocab ====================

#[tauri::command]
async fn lumi_list_translation_providers(
    state: State<'_, DesktopStoreState>,
) -> Result<Vec<TranslationProviderConfig>, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let vault = Arc::clone(&state.vault);
    let translator = Arc::clone(&state.translator);
    tokio::task::spawn_blocking(move || translator.list_providers(&store, &vault))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_upsert_translation_provider(
    state: State<'_, DesktopStoreState>,
    req: UpsertTranslationProviderRequest,
) -> Result<TranslationProviderConfig, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let vault = Arc::clone(&state.vault);
    let translator = Arc::clone(&state.translator);
    tokio::task::spawn_blocking(move || translator.upsert_provider(&store, &vault, true, &req))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_delete_translation_provider(
    state: State<'_, DesktopStoreState>,
    provider_id: String,
) -> Result<bool, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let vault = Arc::clone(&state.vault);
    let translator = Arc::clone(&state.translator);
    tokio::task::spawn_blocking(move || translator.delete_provider(&store, &vault, &provider_id))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_translate_blocks(
    state: State<'_, DesktopStoreState>,
    req: TranslateBlocksRequest,
) -> Result<TranslateBlocksResponse, ApiErrorPayload> {
    state.translate_blocks(req).await.map_err(ipc_err)
}

#[tauri::command]
async fn lumi_lookup_dictionary(
    state: State<'_, DesktopStoreState>,
    query: String,
    limit: Option<usize>,
) -> Result<DictionaryLookupResponse, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let lim = limit.unwrap_or(10);
    tokio::task::spawn_blocking(move || dictionary::lookup_word(&store, &query, lim))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_import_dictionary(
    state: State<'_, DesktopStoreState>,
    req: ImportDictionaryRequest,
) -> Result<ImportDictionaryResponse, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || dictionary::import_dictionary_corpus(&store, &req))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_list_vocab_cards(
    state: State<'_, DesktopStoreState>,
    due_only: Option<bool>,
) -> Result<Vec<VocabCard>, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let cutoff = if due_only.unwrap_or(false) {
        Some(lumi_core::db::now_ms())
    } else {
        None
    };
    tokio::task::spawn_blocking(move || vocab::list_vocab_cards(&store, cutoff))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_vocab_stats(
    state: State<'_, DesktopStoreState>,
) -> Result<VocabStatsSnapshot, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || vocab::get_vocab_stats(&store, lumi_core::db::now_ms()))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_review_vocab_card(
    state: State<'_, DesktopStoreState>,
    req: ReviewVocabCardRequest,
) -> Result<ReviewVocabCardResponse, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let sync = Arc::clone(&state.sync);
    let resp = tokio::task::spawn_blocking(move || vocab::commit_vocab_review(&store, &req))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)?;
    sync.notify_local_mutation();
    Ok(resp)
}

// ==================== M3 Pillar 3: Zero-Knowledge E2EE Sync ====================

#[tauri::command]
async fn lumi_e2ee_status(
    state: State<'_, DesktopStoreState>,
) -> Result<E2eeStatusSnapshot, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let vault = Arc::clone(&state.vault);
    let e2ee = Arc::clone(&state.e2ee);
    tokio::task::spawn_blocking(move || e2ee.status(&store, &vault))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_configure_e2ee(
    state: State<'_, DesktopStoreState>,
    req: ConfigureE2eeRequest,
) -> Result<E2eeStatusSnapshot, ApiErrorPayload> {
    state.configure_e2ee(req).await.map_err(ipc_err)
}

#[tauri::command]
async fn lumi_unlock_e2ee(
    state: State<'_, DesktopStoreState>,
    req: UnlockE2eeRequest,
) -> Result<E2eeStatusSnapshot, ApiErrorPayload> {
    state
        .e2ee
        .unlock(Arc::clone(&state.store), Arc::clone(&state.vault), req)
        .await
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_rotate_e2ee_passphrase(
    state: State<'_, DesktopStoreState>,
    req: RotateE2eePassphraseRequest,
) -> Result<E2eeStatusSnapshot, ApiErrorPayload> {
    state
        .e2ee
        .rotate_passphrase(
            Arc::clone(&state.store),
            Arc::clone(&state.vault),
            req,
            None,
        )
        .await
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_trigger_e2ee_sync(
    state: State<'_, DesktopStoreState>,
) -> Result<E2eeSyncReport, ApiErrorPayload> {
    state.trigger_e2ee_sync().await.map_err(ipc_err)
}

// ==================== M4 Pillar 1: Hard Spoiler-Fence Reading Agent & AI ====================

#[tauri::command]
async fn lumi_get_fence_settings(
    state: State<'_, DesktopStoreState>,
) -> Result<FenceSettings, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || FencedStoreView::new(&store).get_fence_settings())
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_update_fence_settings(
    state: State<'_, DesktopStoreState>,
    req: UpdateFenceSettingsRequest,
) -> Result<FenceSettings, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || FencedStoreView::new(&store).update_fence_settings(&req))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_agent_summarize(
    state: State<'_, DesktopStoreState>,
    req: AgentSummaryRequest,
) -> Result<AgentSummaryResponse, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let ai = Arc::clone(&state.ai);
    let vault = Arc::clone(&state.vault);
    let view = FencedStoreView::new(&store);
    synthesis::summarize_document(&view, &ai, &vault, true, &req)
        .await
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_agent_cards(
    state: State<'_, DesktopStoreState>,
    req: AgentCardsRequest,
) -> Result<AgentCardsResponse, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || {
        let view = FencedStoreView::new(&store);
        synthesis::build_character_concept_cards(&view, &req)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_agent_ask(
    state: State<'_, DesktopStoreState>,
    req: AgentAskRequest,
) -> Result<AgentAskResponse, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let ai = Arc::clone(&state.ai);
    let vault = Arc::clone(&state.vault);
    let view = FencedStoreView::new(&store);
    synthesis::ask_reading_agent(&view, &ai, &vault, true, &req)
        .await
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_list_agent_threads(
    state: State<'_, DesktopStoreState>,
    document_id: Option<String>,
) -> Result<Vec<AgentThreadSummary>, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let doc_id = document_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    tokio::task::spawn_blocking(move || {
        FencedStoreView::new(&store).list_agent_threads(doc_id.as_deref())
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_get_agent_thread(
    state: State<'_, DesktopStoreState>,
    thread_id: String,
) -> Result<AgentThreadDetail, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || {
        FencedStoreView::new(&store)
            .get_agent_thread_detail(&thread_id)?
            .ok_or_else(|| LumiError::new(ErrorCode::NotFound, "Agent thread not found"))
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_list_ai_providers(
    state: State<'_, DesktopStoreState>,
) -> Result<Vec<AiProviderConfig>, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let vault = Arc::clone(&state.vault);
    tokio::task::spawn_blocking(move || FencedStoreView::new(&store).list_ai_providers(&vault))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_upsert_ai_provider(
    state: State<'_, DesktopStoreState>,
    req: UpsertAiProviderRequest,
) -> Result<AiProviderConfig, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let vault = Arc::clone(&state.vault);
    tokio::task::spawn_blocking(move || {
        FencedStoreView::new(&store).upsert_ai_provider(&vault, true, &req)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_delete_ai_provider(
    state: State<'_, DesktopStoreState>,
    provider_id: String,
) -> Result<bool, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let vault = Arc::clone(&state.vault);
    tokio::task::spawn_blocking(move || {
        FencedStoreView::new(&store).delete_ai_provider(&vault, &provider_id)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_list_ai_egress_grants(
    state: State<'_, DesktopStoreState>,
) -> Result<Vec<AiEgressGrant>, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || FencedStoreView::new(&store).list_ai_egress_grants())
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_upsert_ai_egress_grant(
    state: State<'_, DesktopStoreState>,
    req: UpsertAiEgressGrantRequest,
) -> Result<AiEgressGrant, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || FencedStoreView::new(&store).upsert_ai_egress_grant(&req))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_delete_ai_egress_grant(
    state: State<'_, DesktopStoreState>,
    grant_id: String,
) -> Result<bool, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || {
        FencedStoreView::new(&store).delete_ai_egress_grant(&grant_id)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

// ==================== M4 Pillar 2: Knowledge Synthesis, Digests & Export ====================

#[tauri::command]
async fn lumi_get_knowledge_graph(
    state: State<'_, DesktopStoreState>,
) -> Result<KnowledgeGraphSnapshot, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || {
        let view = FencedStoreView::new(&store);
        synthesis::get_knowledge_graph(&view)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_extract_knowledge(
    state: State<'_, DesktopStoreState>,
    req: Option<ExtractKnowledgeRequest>,
) -> Result<ExtractKnowledgeResponse, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let sync = Arc::clone(&state.sync);
    let request = req.unwrap_or_default();
    let resp = tokio::task::spawn_blocking(move || {
        let view = FencedStoreView::new(&store);
        synthesis::extract_knowledge(&view, &request)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)?;
    if resp.committed_entities > 0 || resp.committed_edges > 0 {
        sync.notify_local_mutation();
    }
    Ok(resp)
}

#[tauri::command]
async fn lumi_confirm_agent_proposal(
    state: State<'_, DesktopStoreState>,
    proposal_id: String,
) -> Result<CommitBatchResponse, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let sync = Arc::clone(&state.sync);
    let resp = tokio::task::spawn_blocking(move || {
        let view = FencedStoreView::new(&store);
        synthesis::confirm_agent_proposal(&view, &proposal_id)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)?;
    if !resp.applied_events.is_empty() {
        sync.notify_local_mutation();
    }
    Ok(resp)
}

#[tauri::command]
async fn lumi_discard_agent_proposal(
    state: State<'_, DesktopStoreState>,
    proposal_id: String,
) -> Result<bool, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || {
        let view = FencedStoreView::new(&store);
        synthesis::discard_agent_proposal(&view, &proposal_id)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_merge_knowledge_entity(
    state: State<'_, DesktopStoreState>,
    req: MergeKnowledgeEntityRequest,
) -> Result<CommitBatchResponse, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let sync = Arc::clone(&state.sync);
    let resp = tokio::task::spawn_blocking(move || {
        let view = FencedStoreView::new(&store);
        synthesis::merge_knowledge_entity(&view, &req)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)?;
    sync.notify_local_mutation();
    Ok(resp)
}

#[tauri::command]
async fn lumi_list_daily_digests(
    state: State<'_, DesktopStoreState>,
    limit: Option<usize>,
) -> Result<Vec<DailyDigestRecord>, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let lim = limit.unwrap_or(30).clamp(1, 365);
    tokio::task::spawn_blocking(move || FencedStoreView::new(&store).list_daily_digests(lim))
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_generate_daily_digest(
    state: State<'_, DesktopStoreState>,
    req: Option<GenerateDailyDigestRequest>,
) -> Result<DailyDigestRecord, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let ai = Arc::clone(&state.ai);
    let vault = Arc::clone(&state.vault);
    let request = req.unwrap_or_default();
    let view = FencedStoreView::new(&store);
    synthesis::generate_daily_digest(&view, &ai, &vault, true, &request)
        .await
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_export_synthesis_bundle(
    state: State<'_, DesktopStoreState>,
    req: Option<SynthesisExportRequest>,
) -> Result<SynthesisExportBundle, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let request = req.unwrap_or_default();
    tokio::task::spawn_blocking(move || {
        let view = FencedStoreView::new(&store);
        synthesis::render_export_bundle(&view, &request)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_export_synthesis_zip(
    state: State<'_, DesktopStoreState>,
    req: Option<SynthesisExportRequest>,
) -> Result<BlobReadPayload, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let request = req.unwrap_or_default();
    let bytes = tokio::task::spawn_blocking(move || {
        let view = FencedStoreView::new(&store);
        synthesis::render_export_zip(&view, &request)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)?;
    Ok(BlobReadPayload {
        bytes_base64: BASE64_STANDARD.encode(&bytes),
    })
}

#[tauri::command]
async fn lumi_export_synthesis_directory(
    state: State<'_, DesktopStoreState>,
    root_path: String,
    req: Option<SynthesisExportRequest>,
) -> Result<DirectoryExportReport, ApiErrorPayload> {
    let trimmed = root_path.trim().to_string();
    if trimmed.is_empty() {
        return Err(ipc_err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Export root path must not be empty",
        )));
    }
    let store = Arc::clone(&state.store);
    let request = req.unwrap_or_default();
    tokio::task::spawn_blocking(move || {
        let view = FencedStoreView::new(&store);
        synthesis::export_to_directory(&view, Path::new(&trimmed), &request)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

// ==================== Plugin Sandbox ====================

async fn local_plugin_trust_roots(
    store: &Arc<UserStore>,
) -> Result<Vec<PluginTrustRoot>, ApiErrorPayload> {
    let store = Arc::clone(store);
    tokio::task::spawn_blocking(move || {
        FencedStoreView::new(&store).list_local_plugin_trust_roots()
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_list_plugin_trust_roots(
    state: State<'_, DesktopStoreState>,
) -> Result<Vec<PluginTrustRoot>, ApiErrorPayload> {
    local_plugin_trust_roots(&state.store).await
}

#[tauri::command]
async fn lumi_add_plugin_trust_root(
    state: State<'_, DesktopStoreState>,
    req: AddPluginTrustRootRequest,
) -> Result<PluginTrustRoot, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || {
        FencedStoreView::new(&store).add_local_plugin_trust_root(&req)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_revoke_plugin_trust_root(
    state: State<'_, DesktopStoreState>,
    key_id: String,
) -> Result<PluginTrustRoot, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let vault = Arc::clone(&state.vault);
    tokio::task::spawn_blocking(move || -> LumiResult<PluginTrustRoot> {
        let (revoked, disabled) =
            FencedStoreView::new(&store).revoke_local_plugin_trust_root(&key_id)?;
        for plugin_id in disabled {
            vault.remove_prefix(&format!("plugin/{plugin_id}/secret/"))?;
        }
        Ok(revoked)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_list_plugins(
    state: State<'_, DesktopStoreState>,
) -> Result<Vec<PluginRecord>, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || FencedStoreView::new(&store).list_plugin_records())
        .await
        .map_err(join_err)?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_install_plugin(
    state: State<'_, DesktopStoreState>,
    req: InstallPluginRequest,
) -> Result<PluginRecord, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let vault = Arc::clone(&state.vault);
    let guard = state.ssrf_guard.clone();
    tokio::task::spawn_blocking(move || {
        let view = FencedStoreView::new(&store);
        plugin::install_plugin_with_policy(
            &view,
            &vault,
            &guard,
            RuntimeHabitat::DesktopLocal,
            UserRole::Admin,
            &view.list_local_plugin_trust_roots()?,
            &req,
        )
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_install_plugin_package(
    state: State<'_, DesktopStoreState>,
    req: InstallPluginPackageRequest,
) -> Result<PluginRecord, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let vault = Arc::clone(&state.vault);
    let guard = state.ssrf_guard.clone();
    tokio::task::spawn_blocking(move || {
        let view = FencedStoreView::new(&store);
        plugin::install_plugin_package_with_policy(
            &view,
            &vault,
            &guard,
            RuntimeHabitat::DesktopLocal,
            UserRole::Admin,
            &view.list_local_plugin_trust_roots()?,
            &req,
        )
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_fetch_plugin_registry(
    state: State<'_, DesktopStoreState>,
    req: FetchPluginRegistryRequest,
) -> Result<PluginRegistryIndexV1, ApiErrorPayload> {
    let roots = local_plugin_trust_roots(&state.store).await?;
    let view = FencedStoreView::new(&state.store);
    plugin::fetch_verified_plugin_registry(&view, &state.ssrf_guard, &roots, &req.registry_url)
        .await
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_install_plugin_from_registry(
    state: State<'_, DesktopStoreState>,
    req: InstallPluginFromRegistryRequest,
) -> Result<PluginRecord, ApiErrorPayload> {
    let roots = local_plugin_trust_roots(&state.store).await?;
    let view = FencedStoreView::new(&state.store);
    let reload_store = Arc::clone(&state.store);
    plugin::install_plugin_from_registry_with_roots_loader(
        &view,
        &state.vault,
        &state.ssrf_guard,
        &roots,
        move || FencedStoreView::new(&reload_store).list_local_plugin_trust_roots(),
        &req,
    )
    .await
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_put_plugin_secret(
    state: State<'_, DesktopStoreState>,
    plugin_id: String,
    req: PutPluginSecretRequest,
) -> Result<bool, ApiErrorPayload> {
    let vault = Arc::clone(&state.vault);
    tokio::task::spawn_blocking(move || {
        plugin::put_plugin_secret(&vault, &plugin_id, &req.secret_key, &req.secret_value)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)?;
    Ok(true)
}

#[tauri::command]
async fn lumi_grant_plugin_capabilities(
    state: State<'_, DesktopStoreState>,
    plugin_id: String,
    req: GrantPluginCapabilitiesRequest,
) -> Result<PluginRecord, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || {
        let view = FencedStoreView::new(&store);
        plugin::grant_plugin_capabilities(&view, &plugin_id, &req)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_uninstall_plugin(
    state: State<'_, DesktopStoreState>,
    plugin_id: String,
) -> Result<bool, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let vault = Arc::clone(&state.vault);
    tokio::task::spawn_blocking(move || {
        let view = FencedStoreView::new(&store);
        plugin::uninstall_plugin(&view, &vault, &plugin_id)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_evaluate_plugin(
    state: State<'_, DesktopStoreState>,
    plugin_id: String,
    req: Option<EvaluatePluginRequest>,
) -> Result<EvaluatePluginResponse, ApiErrorPayload> {
    let roots = local_plugin_trust_roots(&state.store).await?;
    let view = FencedStoreView::new(&state.store);
    plugin::evaluate_plugin_with_policy(
        &view,
        &state.vault,
        &state.ssrf_guard,
        &state.ai,
        RuntimeHabitat::DesktopLocal,
        UserRole::Admin,
        &roots,
        &plugin_id,
        &req.unwrap_or_default(),
    )
    .await
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_list_plugin_audit(
    state: State<'_, DesktopStoreState>,
    plugin_id: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<PluginCapabilityAuditEntry>, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    let pid = plugin_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let lim = limit.unwrap_or(100).clamp(1, 5000);
    tokio::task::spawn_blocking(move || {
        FencedStoreView::new(&store).list_plugin_audit(pid.as_deref(), lim)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
fn lumi_get_mcp_skill() -> &'static str {
    mcp::LUMI_MCP_SKILL_MD
}

fn desktop_backup_root(data_dir: &Path) -> LumiResult<PathBuf> {
    let root = data_dir.join("backups");
    fs::create_dir_all(&root)?;
    let meta = fs::symlink_metadata(&root)?;
    if meta.file_type().is_symlink()
        || !meta.file_type().is_dir()
        || fs::canonicalize(&root)? != fs::canonicalize(data_dir)?.join("backups")
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Backups directory must not redirect outside its expected path",
        ));
    }
    Ok(root)
}

fn desktop_backup_path(data_dir: &Path, backup_name: &str) -> LumiResult<PathBuf> {
    if !(1..=64).contains(&backup_name.len())
        || !backup_name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Backup name must be 1–64 ASCII letters, digits, underscores, or hyphens",
        ));
    }
    Ok(desktop_backup_root(data_dir)?.join(backup_name))
}

fn create_backup_directory(path: &Path) -> LumiResult<()> {
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt as _;
        fs::DirBuilder::new().mode(0o700).create(path)
    };
    #[cfg(not(unix))]
    let created = fs::create_dir(path);
    match created {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Err(LumiError::new(
            ErrorCode::Conflict,
            "Backup destination already exists",
        )),
        Err(error) => Err(error.into()),
    }
}

fn remove_backup_directory(path: &Path) {
    if let Err(error) = fs::remove_dir_all(path) {
        tracing::warn!(%error, path = %path.display(), "Could not remove incomplete backup directory");
    }
}

struct BackupSelfcheckDir(PathBuf);

impl Drop for BackupSelfcheckDir {
    fn drop(&mut self) {
        remove_backup_directory(&self.0);
    }
}

#[tauri::command]
async fn lumi_backup_selfcheck(
    state: State<'_, DesktopStoreState>,
) -> Result<BackupVerifyReport, ApiErrorPayload> {
    static SELF_CHECK_COUNTER: AtomicU64 = AtomicU64::new(0);
    let data_dir = state.data_dir.clone();
    let cas = Arc::clone(&state.cas);
    tokio::task::spawn_blocking(move || {
        let dest = desktop_backup_root(&data_dir)?.join(format!(
            ".selfcheck-{}-{}-{}",
            std::process::id(),
            now_ms(),
            SELF_CHECK_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        create_backup_directory(&dest)?;
        let snapshot = BackupSelfcheckDir(dest);
        backup::create_online_backup(&data_dir.join("lumi.sqlite"), &cas, &snapshot.0)?;
        backup::verify_backup(&snapshot.0)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_create_local_backup(
    state: State<'_, DesktopStoreState>,
    backup_name: String,
) -> Result<BackupManifestV1, ApiErrorPayload> {
    let data_dir = state.data_dir.clone();
    let cas = Arc::clone(&state.cas);
    tokio::task::spawn_blocking(move || {
        let dest = desktop_backup_path(&data_dir, &backup_name)?;
        // Require a fresh directory so pre-existing files or links cannot redirect writes.
        create_backup_directory(&dest)?;
        let result = backup::create_online_backup(&data_dir.join("lumi.sqlite"), &cas, &dest);
        if result.is_err() {
            remove_backup_directory(&dest);
        }
        result
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_verify_local_backup(
    state: State<'_, DesktopStoreState>,
    backup_name: String,
) -> Result<BackupVerifyReport, ApiErrorPayload> {
    let data_dir = state.data_dir.clone();
    tokio::task::spawn_blocking(move || {
        let dest = desktop_backup_path(&data_dir, &backup_name)?;
        let metadata = match fs::symlink_metadata(&dest) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Err(LumiError::new(
                    ErrorCode::NotFound,
                    "Backup directory does not exist",
                ));
            }
            Err(error) => return Err(error.into()),
        };
        if metadata.file_type().is_symlink()
            || !metadata.file_type().is_dir()
            || fs::canonicalize(&dest)?
                != fs::canonicalize(data_dir.join("backups"))?.join(&backup_name)
        {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Backup path must be a directory inside the local backups directory",
            ));
        }
        backup::verify_backup(&dest)
    })
    .await
    .map_err(join_err)?
    .map_err(ipc_err)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let data_dir = match std::env::var_os("LUMIRSS_DESKTOP_DATA_DIR")
                .filter(|path| !path.is_empty())
            {
                Some(path) => PathBuf::from(path),
                None => app.path().app_data_dir()?,
            };
            let app_handle = app.handle().clone();
            let on_applied: Arc<dyn Fn(usize) + Send + Sync> = Arc::new(move |accepted: usize| {
                let _ = app_handle.emit(WORKSPACE_UPDATED_EVENT, accepted);
            });

            let mut desktop_state = DesktopStoreState::open_for_dir_with_hook(&data_dir, Some(on_applied))
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;

            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            desktop_state._shutdown_tx = shutdown_tx;

            // 1. Spawn background remote `lumid` incremental delta sync daemon
            let sync_daemon = Arc::clone(&desktop_state.sync);
            let sync_shutdown = shutdown_rx.clone();
            tauri::async_runtime::spawn(async move {
                sync_daemon
                    .run_daemon(Duration::from_secs(15), sync_shutdown)
                    .await;
            });

            // 2. Spawn local-first feed scheduler (yields fetch ownership to remote `lumid`
            //    automatically whenever active remote sync is enabled).
            let local_ingestor = Arc::clone(&desktop_state.ingestor);
            let local_store = Arc::clone(&desktop_state.store);
            let local_sync_check = Arc::clone(&desktop_state.sync);
            let mut local_shutdown = shutdown_rx;
            let emit_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(60));
                ticker.tick().await;
                loop {
                    tokio::select! {
                        _ = local_shutdown.changed() => {
                            if *local_shutdown.borrow() {
                                break;
                            }
                        }
                        _ = ticker.tick() => {
                            if local_sync_check.has_active_remote_sync().await {
                                continue;
                            }
                            if let Ok(outcomes) = local_ingestor
                                .run_due_for_store("local", Arc::clone(&local_store), 8)
                                .await
                            {
                                let ingested: usize = outcomes.iter().map(|o| o.ingested_count).sum();
                                if ingested > 0 {
                                    let _ = emit_handle.emit(WORKSPACE_UPDATED_EVENT, ingested);
                                }
                            }
                        }
                    }
                }
            });

            app.manage(desktop_state);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            lumi_bootstrap,
            lumi_workspace,
            lumi_query_documents,
            lumi_get_document,
            lumi_get_document_chapter,
            lumi_discover_site,
            lumi_preview_capture,
            lumi_subscribe_capture,
            lumi_list_site_catalog,
            lumi_list_filter_rules,
            lumi_apply_filter_rules,
            lumi_commit_events,
            lumi_subscribe_source,
            lumi_refresh_sources,
            lumi_extract_document,
            lumi_import_opml,
            lumi_export_opml,
            lumi_sync_status,
            lumi_configure_sync,
            lumi_trigger_sync,
            lumi_search,
            lumi_rebuild_projections,
            lumi_blob_init_upload,
            lumi_blob_upload_chunk,
            lumi_blob_complete_upload,
            lumi_blob_abort_upload,
            lumi_blob_read,
            lumi_import_library_file,
            lumi_get_imap_config,
            lumi_configure_imap,
            lumi_pull_imap,
            lumi_list_translation_providers,
            lumi_upsert_translation_provider,
            lumi_delete_translation_provider,
            lumi_translate_blocks,
            lumi_lookup_dictionary,
            lumi_import_dictionary,
            lumi_list_vocab_cards,
            lumi_vocab_stats,
            lumi_review_vocab_card,
            lumi_e2ee_status,
            lumi_configure_e2ee,
            lumi_unlock_e2ee,
            lumi_rotate_e2ee_passphrase,
            lumi_trigger_e2ee_sync,
            lumi_get_fence_settings,
            lumi_update_fence_settings,
            lumi_agent_summarize,
            lumi_agent_cards,
            lumi_agent_ask,
            lumi_list_agent_threads,
            lumi_get_agent_thread,
            lumi_list_ai_providers,
            lumi_upsert_ai_provider,
            lumi_delete_ai_provider,
            lumi_list_ai_egress_grants,
            lumi_upsert_ai_egress_grant,
            lumi_delete_ai_egress_grant,
            lumi_get_knowledge_graph,
            lumi_extract_knowledge,
            lumi_confirm_agent_proposal,
            lumi_discard_agent_proposal,
            lumi_merge_knowledge_entity,
            lumi_list_daily_digests,
            lumi_generate_daily_digest,
            lumi_export_synthesis_bundle,
            lumi_export_synthesis_zip,
            lumi_export_synthesis_directory,
            lumi_list_plugins,
            lumi_install_plugin,
            lumi_grant_plugin_capabilities,
            lumi_uninstall_plugin,
            lumi_evaluate_plugin,
            lumi_list_plugin_audit,
            lumi_list_plugin_trust_roots,
            lumi_add_plugin_trust_root,
            lumi_revoke_plugin_trust_root,
            lumi_fetch_plugin_registry,
            lumi_install_plugin_package,
            lumi_install_plugin_from_registry,
            lumi_put_plugin_secret,
            lumi_get_mcp_skill,
            lumi_backup_selfcheck,
            lumi_create_local_backup,
            lumi_verify_local_backup,
        ])
        .run(tauri::generate_context!())
        .expect("error while running LumiRSS Tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_names_are_single_safe_ascii_components() {
        let data_dir = tempfile::tempdir().unwrap();
        for invalid in [
            "",
            ".",
            "..",
            "../escape",
            r"foo\bar",
            "a/b",
            "a.b",
            "x:y",
            "你好",
            "leading space",
        ] {
            assert_eq!(
                desktop_backup_path(data_dir.path(), invalid)
                    .unwrap_err()
                    .code(),
                ErrorCode::ValidationFailed
            );
        }
        assert!(desktop_backup_path(data_dir.path(), &"a".repeat(64)).is_ok());
        assert!(desktop_backup_path(data_dir.path(), &"a".repeat(65)).is_err());
        assert_eq!(
            desktop_backup_path(data_dir.path(), "Ga_2026-01").unwrap(),
            data_dir.path().join("backups").join("Ga_2026-01")
        );
    }
}
