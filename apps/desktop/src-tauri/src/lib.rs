use std::sync::Arc;

use lumi_core::{
    error::ApiErrorPayload,
    models::{
        BootstrapStatus, CommitBatchRequest, CommitBatchResponse, EventActor, RebuildReport,
        RuntimeHabitat, SearchHit, UserRole, UserSummary, WorkspaceSnapshot, APP_VERSION,
    },
    UserStore,
};
use tauri::{Manager, State};

pub struct DesktopStoreState {
    pub store: Arc<UserStore>,
}

fn ipc_err(err: lumi_core::LumiError) -> ApiErrorPayload {
    err.to_payload()
}

#[tauri::command]
fn lumi_bootstrap() -> BootstrapStatus {
    BootstrapStatus {
        version: APP_VERSION.to_string(),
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
fn lumi_workspace(
    state: State<'_, DesktopStoreState>,
) -> Result<WorkspaceSnapshot, ApiErrorPayload> {
    state.store.snapshot().map_err(ipc_err)
}

#[tauri::command]
fn lumi_commit_events(
    state: State<'_, DesktopStoreState>,
    req: CommitBatchRequest,
) -> Result<CommitBatchResponse, ApiErrorPayload> {
    state
        .store
        .commit_events(EventActor::User, &req.commands)
        .map_err(ipc_err)
}

#[tauri::command]
fn lumi_search(
    state: State<'_, DesktopStoreState>,
    query: String,
    limit: Option<usize>,
) -> Result<Vec<SearchHit>, ApiErrorPayload> {
    state
        .store
        .search(&query, limit.unwrap_or(30))
        .map_err(ipc_err)
}

#[tauri::command]
fn lumi_rebuild_projections(
    state: State<'_, DesktopStoreState>,
) -> Result<RebuildReport, ApiErrorPayload> {
    state.store.rebuild_projections().map_err(ipc_err)
}

pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            let store = UserStore::open(data_dir.join("lumi.sqlite"))
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;
            app.manage(DesktopStoreState {
                store: Arc::new(store),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            lumi_bootstrap,
            lumi_workspace,
            lumi_commit_events,
            lumi_search,
            lumi_rebuild_projections,
        ])
        .run(tauri::generate_context!())
        .expect("error while running LumiRSS Tauri application");
}
