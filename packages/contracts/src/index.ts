export * from "./generated";

import type {
  ActivateInviteRequest,
  ApplyFilterRulesRequest,
  ApplyFilterRulesResponse,
  AuthSuccessResponse,
  BootstrapStatus,
  CommitBatchResponse,
  ConfigureSyncRequest,
  CreateInviteRequest,
  DocumentStreamPage,
  DocumentStreamQuery,
  DocumentView,
  DomainCommand,
  FilterRule,
  InviteCreatedResponse,
  InviteSummary,
  LoginRequest,
  OpmlExportResponse,
  OpmlImportRequest,
  OpmlImportResponse,
  PreviewCaptureRequest,
  PreviewCaptureResponse,
  RebuildReport,
  RefreshSourcesRequest,
  RefreshSourcesResponse,
  SearchHit,
  SetupRequest,
  SiteCatalogEntry,
  SiteDiscoverRequest,
  SiteDiscoverResponse,
  SubscribeCaptureRequest,
  SubscribeSourceRequest,
  SubscribeSourceResponse,
  SyncStatusSnapshot,
  UserSummary,
  WorkspaceSnapshot,
} from "./generated";

export interface LumiTransport {
  readonly kind: "http" | "tauri";
  bootstrap(): Promise<BootstrapStatus>;
  setupInitialAdmin(req: SetupRequest): Promise<AuthSuccessResponse>;
  login(req: LoginRequest): Promise<AuthSuccessResponse>;
  activateInvite(req: ActivateInviteRequest): Promise<AuthSuccessResponse>;
  registerPublic(req: SetupRequest): Promise<AuthSuccessResponse>;
  logout(): Promise<void>;
  getWorkspace(): Promise<WorkspaceSnapshot>;
  queryDocumentStream?(req: DocumentStreamQuery): Promise<DocumentStreamPage>;
  getDocument?(documentId: string): Promise<DocumentView | null>;
  commitEvents(commands: DomainCommand[]): Promise<CommitBatchResponse>;
  subscribeSource(req: SubscribeSourceRequest): Promise<SubscribeSourceResponse>;
  discoverSite?(req: SiteDiscoverRequest): Promise<SiteDiscoverResponse>;
  previewCapture?(req: PreviewCaptureRequest): Promise<PreviewCaptureResponse>;
  subscribeCapture?(req: SubscribeCaptureRequest): Promise<SubscribeSourceResponse>;
  listSiteCatalog?(): Promise<SiteCatalogEntry[]>;
  listFilterRules?(): Promise<FilterRule[]>;
  applyFilterRules?(req?: ApplyFilterRulesRequest): Promise<ApplyFilterRulesResponse>;
  refreshSources(req?: RefreshSourcesRequest): Promise<RefreshSourcesResponse>;
  extractDocument(documentId: string): Promise<DocumentView>;
  importOpml(req: OpmlImportRequest): Promise<OpmlImportResponse>;
  exportOpml(): Promise<OpmlExportResponse>;
  getSyncStatus(): Promise<SyncStatusSnapshot>;
  configureSync(req: ConfigureSyncRequest): Promise<SyncStatusSnapshot>;
  triggerSync(): Promise<SyncStatusSnapshot>;
  search(query: string, limit?: number): Promise<SearchHit[]>;
  rebuildProjections(): Promise<RebuildReport>;
  listUsers(): Promise<UserSummary[]>;
  listInvites(): Promise<InviteSummary[]>;
  createInvite(req: CreateInviteRequest): Promise<InviteCreatedResponse>;
  setRegistrationPolicy(allowPublicRegistration: boolean): Promise<boolean>;
}
