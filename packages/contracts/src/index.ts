export * from "./generated";

import type {
  ActivateInviteRequest,
  ApplyFilterRulesRequest,
  ApplyFilterRulesResponse,
  AuthSuccessResponse,
  BlobObjectMeta,
  BlobUploadInitRequest,
  BlobUploadSession,
  BootstrapStatus,
  CommitBatchResponse,
  ConfigureE2eeRequest,
  ConfigureImapRequest,
  ConfigureSyncRequest,
  CreateInviteRequest,
  DictionaryLookupResponse,
  DocumentChapterView,
  DocumentStreamPage,
  DocumentStreamQuery,
  DocumentView,
  DomainCommand,
  E2eeStatusSnapshot,
  E2eeSyncReport,
  FilterRule,
  ImapMailboxConfig,
  ImapPullResponse,
  ImportDictionaryRequest,
  ImportDictionaryResponse,
  ImportLibraryFileRequest,
  ImportLibraryFileResponse,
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
  ReviewVocabCardRequest,
  ReviewVocabCardResponse,
  RotateE2eePassphraseRequest,
  SearchHit,
  SetupRequest,
  SiteCatalogEntry,
  SiteDiscoverRequest,
  SiteDiscoverResponse,
  SubscribeCaptureRequest,
  SubscribeSourceRequest,
  SubscribeSourceResponse,
  SyncStatusSnapshot,
  TranslateBlocksRequest,
  TranslateBlocksResponse,
  TranslationProviderConfig,
  UnlockE2eeRequest,
  UpsertTranslationProviderRequest,
  UserSummary,
  VocabCard,
  VocabStatsSnapshot,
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
  getDocumentChapter?(documentId: string, chapterIndex: number): Promise<DocumentChapterView | null>;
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

  // M3 Pillar 1: CAS Blobs, Multi-Chapter Bookshelf & Newsletter Mailbox
  initBlobUpload?(req: BlobUploadInitRequest): Promise<BlobUploadSession>;
  uploadBlobChunk?(uploadId: string, chunk: Uint8Array, offset?: number): Promise<BlobUploadSession>;
  completeBlobUpload?(uploadId: string): Promise<BlobObjectMeta>;
  fetchBlobBytes?(sha256: string, range?: { start: number; end?: number }): Promise<Uint8Array>;
  importLibraryFile?(req: ImportLibraryFileRequest): Promise<ImportLibraryFileResponse>;
  getImapConfig?(): Promise<ImapMailboxConfig | null>;
  configureImap?(req: ConfigureImapRequest): Promise<ImapMailboxConfig>;
  pullImapNewsletters?(): Promise<ImapPullResponse>;

  // M3 Pillar 2: Non-Destructive Bilingual Translation, Offline Dictionary & FSRS-5 Vocab
  listTranslationProviders?(): Promise<TranslationProviderConfig[]>;
  upsertTranslationProvider?(req: UpsertTranslationProviderRequest): Promise<TranslationProviderConfig>;
  deleteTranslationProvider?(providerId: string): Promise<boolean>;
  translateBlocks?(req: TranslateBlocksRequest): Promise<TranslateBlocksResponse>;
  lookupDictionary?(query: string, limit?: number): Promise<DictionaryLookupResponse>;
  importDictionary?(req: ImportDictionaryRequest): Promise<ImportDictionaryResponse>;
  listVocabCards?(dueOnly?: boolean): Promise<VocabCard[]>;
  getVocabStats?(): Promise<VocabStatsSnapshot>;
  reviewVocabCard?(req: ReviewVocabCardRequest): Promise<ReviewVocabCardResponse>;

  // M3 Pillar 3: Zero-Knowledge Lock-Free WebDAV / S3 E2EE Sync
  getE2eeStatus?(): Promise<E2eeStatusSnapshot>;
  configureE2ee?(req: ConfigureE2eeRequest): Promise<E2eeStatusSnapshot>;
  unlockE2ee?(req: UnlockE2eeRequest): Promise<E2eeStatusSnapshot>;
  rotateE2eePassphrase?(req: RotateE2eePassphraseRequest): Promise<E2eeStatusSnapshot>;
  triggerE2eeSync?(): Promise<E2eeSyncReport>;
}
