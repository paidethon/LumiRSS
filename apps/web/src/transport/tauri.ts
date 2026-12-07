import { invoke } from "@tauri-apps/api/core";
import type {
  ActivateInviteRequest,
  AuthSuccessResponse,
  BootstrapStatus,
  CommitBatchResponse,
  ConfigureSyncRequest,
  CreateInviteRequest,
  DocumentView,
  DomainCommand,
  InviteCreatedResponse,
  InviteSummary,
  LoginRequest,
  LumiTransport,
  OpmlExportResponse,
  OpmlImportRequest,
  OpmlImportResponse,
  RebuildReport,
  RefreshSourcesRequest,
  RefreshSourcesResponse,
  SearchHit,
  SetupRequest,
  SubscribeSourceRequest,
  SubscribeSourceResponse,
  SyncStatusSnapshot,
  UserSummary,
  WorkspaceSnapshot,
} from "@lumi/contracts";

export class TauriIpcTransport implements LumiTransport {
  readonly kind = "tauri" as const;

  bootstrap(): Promise<BootstrapStatus> {
    return invoke<BootstrapStatus>("lumi_bootstrap");
  }

  setupInitialAdmin(_req: SetupRequest): Promise<AuthSuccessResponse> {
    return Promise.reject(new Error("Desktop local mode does not require account setup"));
  }

  login(_req: LoginRequest): Promise<AuthSuccessResponse> {
    return Promise.reject(new Error("Desktop local mode is offline-first without login"));
  }

  activateInvite(_req: ActivateInviteRequest): Promise<AuthSuccessResponse> {
    return Promise.reject(new Error("Invite activation is only applicable to lumid server mode"));
  }

  registerPublic(_req: SetupRequest): Promise<AuthSuccessResponse> {
    return Promise.reject(new Error("Public registration is only applicable to lumid server mode"));
  }

  logout(): Promise<void> {
    return Promise.resolve();
  }

  getWorkspace(): Promise<WorkspaceSnapshot> {
    return invoke<WorkspaceSnapshot>("lumi_workspace");
  }

  commitEvents(commands: DomainCommand[]): Promise<CommitBatchResponse> {
    return invoke<CommitBatchResponse>("lumi_commit_events", { req: { commands } });
  }

  subscribeSource(req: SubscribeSourceRequest): Promise<SubscribeSourceResponse> {
    return invoke<SubscribeSourceResponse>("lumi_subscribe_source", { req });
  }

  refreshSources(
    req: RefreshSourcesRequest = { source_ids: null, force: false },
  ): Promise<RefreshSourcesResponse> {
    return invoke<RefreshSourcesResponse>("lumi_refresh_sources", { req });
  }

  extractDocument(documentId: string): Promise<DocumentView> {
    return invoke<DocumentView>("lumi_extract_document", { req: { document_id: documentId } });
  }

  importOpml(req: OpmlImportRequest): Promise<OpmlImportResponse> {
    return invoke<OpmlImportResponse>("lumi_import_opml", { req });
  }

  exportOpml(): Promise<OpmlExportResponse> {
    return invoke<OpmlExportResponse>("lumi_export_opml");
  }

  getSyncStatus(): Promise<SyncStatusSnapshot> {
    return invoke<SyncStatusSnapshot>("lumi_sync_status");
  }

  configureSync(req: ConfigureSyncRequest): Promise<SyncStatusSnapshot> {
    return invoke<SyncStatusSnapshot>("lumi_configure_sync", { req });
  }

  triggerSync(): Promise<SyncStatusSnapshot> {
    return invoke<SyncStatusSnapshot>("lumi_trigger_sync");
  }

  search(query: string, limit = 30): Promise<SearchHit[]> {
    return invoke<SearchHit[]>("lumi_search", { query, limit });
  }

  rebuildProjections(): Promise<RebuildReport> {
    return invoke<RebuildReport>("lumi_rebuild_projections");
  }

  listUsers(): Promise<UserSummary[]> {
    return Promise.resolve([]);
  }

  listInvites(): Promise<InviteSummary[]> {
    return Promise.resolve([]);
  }

  createInvite(_req: CreateInviteRequest): Promise<InviteCreatedResponse> {
    return Promise.reject(new Error("Connect to a lumid server to manage multi-user invites"));
  }

  setRegistrationPolicy(_allowPublicRegistration: boolean): Promise<boolean> {
    return Promise.resolve(false);
  }
}
