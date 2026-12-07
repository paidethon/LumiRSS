use std::sync::Arc;
use std::time::Duration;

use lumi_core::{
    capture::list_site_catalog,
    discovery::DiscoveryOptions,
    error::ApiErrorPayload,
    fetcher::FetchConfig,
    ingest::IngestionCoordinator,
    models::{
        ApplyFilterRulesRequest, ApplyFilterRulesResponse, BootstrapStatus, CommitBatchRequest,
        CommitBatchResponse, ConfigureSyncRequest, DocumentStreamPage, DocumentStreamQuery,
        DocumentView, EventActor, ExtractDocumentRequest, FilterRule, OpmlExportResponse,
        OpmlImportRequest, OpmlImportResponse, PreviewCaptureRequest, PreviewCaptureResponse,
        RebuildReport, RefreshSourcesRequest, RefreshSourcesResponse, RuntimeHabitat, SearchHit,
        SiteCatalogEntry, SiteDiscoverRequest, SiteDiscoverResponse, SubscribeCaptureRequest,
        SubscribeSourceRequest, SubscribeSourceResponse, SyncStatusSnapshot, UserRole, UserSummary,
        WorkspaceSnapshot, APP_VERSION, PROTOCOL_VERSION,
    },
    net::{AllowlistPolicy, SsrfGuard},
    secrets::SecretVault,
    sync::DesktopSyncCoordinator,
    UserStore,
};
use tauri::{Emitter, Manager, State};
use tokio::sync::watch;

pub const WORKSPACE_UPDATED_EVENT: &str = "lumi://workspace-updated";

pub struct DesktopStoreState {
    pub store: Arc<UserStore>,
    pub ingestor: Arc<IngestionCoordinator>,
    pub sync: Arc<DesktopSyncCoordinator>,
    _shutdown_tx: watch::Sender<bool>,
}

fn ipc_err(err: lumi_core::LumiError) -> ApiErrorPayload {
    err.to_payload()
}

#[tauri::command]
fn lumi_bootstrap() -> BootstrapStatus {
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

#[tauri::command]
async fn lumi_workspace(
    state: State<'_, DesktopStoreState>,
) -> Result<WorkspaceSnapshot, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || store.snapshot())
        .await
        .map_err(|e| {
            ipc_err(lumi_core::LumiError::new(
                lumi_core::ErrorCode::Internal,
                e.to_string(),
            ))
        })?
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
        .map_err(|e| {
            ipc_err(lumi_core::LumiError::new(
                lumi_core::ErrorCode::Internal,
                e.to_string(),
            ))
        })?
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
        .map_err(|e| {
            ipc_err(lumi_core::LumiError::new(
                lumi_core::ErrorCode::Internal,
                e.to_string(),
            ))
        })?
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
        .map_err(|e| {
            ipc_err(lumi_core::LumiError::new(
                lumi_core::ErrorCode::Internal,
                e.to_string(),
            ))
        })?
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
        .map_err(|e| {
            ipc_err(lumi_core::LumiError::new(
                lumi_core::ErrorCode::Internal,
                e.to_string(),
            ))
        })?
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
            .map_err(|e| {
                ipc_err(lumi_core::LumiError::new(
                    lumi_core::ErrorCode::Internal,
                    e.to_string(),
                ))
            })?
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
        .map_err(|e| {
            ipc_err(lumi_core::LumiError::new(
                lumi_core::ErrorCode::Internal,
                e.to_string(),
            ))
        })?
        .map_err(ipc_err)
}

#[tauri::command]
async fn lumi_rebuild_projections(
    state: State<'_, DesktopStoreState>,
) -> Result<RebuildReport, ApiErrorPayload> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || store.rebuild_projections())
        .await
        .map_err(|e| {
            ipc_err(lumi_core::LumiError::new(
                lumi_core::ErrorCode::Internal,
                e.to_string(),
            ))
        })?
        .map_err(ipc_err)
}

pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            let store = Arc::new(
                UserStore::open(data_dir.join("lumi.sqlite"))
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?,
            );
            let vault = Arc::new(SecretVault::new(data_dir.join("secrets.json")));
            let ingestor = IngestionCoordinator::new(SsrfGuard::default(), FetchConfig::default())
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;

            let app_handle = app.handle().clone();
            let on_applied = Arc::new(move |accepted: usize| {
                let _ = app_handle.emit(WORKSPACE_UPDATED_EVENT, accepted);
            });
            let sync = DesktopSyncCoordinator::new(Arc::clone(&store), vault, Some(on_applied))
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;

            let (shutdown_tx, shutdown_rx) = watch::channel(false);

            // 1. Spawn background remote `lumid` incremental delta sync daemon
            let sync_daemon = Arc::clone(&sync);
            let sync_shutdown = shutdown_rx.clone();
            tauri::async_runtime::spawn(async move {
                sync_daemon
                    .run_daemon(Duration::from_secs(15), sync_shutdown)
                    .await;
            });

            // 2. Spawn local-first feed scheduler (yields fetch ownership to remote `lumid`
            //    automatically whenever active remote sync is enabled).
            let local_ingestor = Arc::clone(&ingestor);
            let local_store = Arc::clone(&store);
            let local_sync_check = Arc::clone(&sync);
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

            app.manage(DesktopStoreState {
                store,
                ingestor,
                sync,
                _shutdown_tx: shutdown_tx,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            lumi_bootstrap,
            lumi_workspace,
            lumi_query_documents,
            lumi_get_document,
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
        ])
        .run(tauri::generate_context!())
        .expect("error while running LumiRSS Tauri application");
}
