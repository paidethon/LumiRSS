export * from "./generated";

import type {
  ActivateInviteRequest,
  AddPluginTrustRootRequest,
  AgentAskRequest,
  AgentAskResponse,
  AgentCardsRequest,
  AgentCardsResponse,
  AgentSummaryRequest,
  AgentSummaryResponse,
  AgentThreadDetail,
  AgentThreadSummary,
  AiEgressGrant,
  AiProviderConfig,
  ApplyFilterRulesRequest,
  ApplyFilterRulesResponse,
  AuthSuccessResponse,
  BackupManifestV1,
  BackupVerifyReport,
  BlobObjectMeta,
  BlobUploadInitRequest,
  BlobUploadSession,
  BootstrapStatus,
  CommitBatchResponse,
  ConfigureE2eeRequest,
  ConfigureImapRequest,
  ConfigureSyncRequest,
  CreateInviteRequest,
  CreateMcpTokenRequest,
  CreateMcpTokenResponse,
  DailyDigestRecord,
  DictionaryLookupResponse,
  DirectoryExportReport,
  DocumentChapterView,
  DocumentStreamPage,
  DocumentStreamQuery,
  DocumentView,
  DomainCommand,
  E2eeStatusSnapshot,
  E2eeSyncReport,
  EvaluatePluginRequest,
  EvaluatePluginResponse,
  ExtractKnowledgeRequest,
  ExtractKnowledgeResponse,
  FenceSettings,
  FetchPluginRegistryRequest,
  FilterRule,
  GenerateDailyDigestRequest,
  GrantPluginCapabilitiesRequest,
  ImapMailboxConfig,
  ImapPullResponse,
  ImportDictionaryRequest,
  ImportDictionaryResponse,
  ImportLibraryFileRequest,
  ImportLibraryFileResponse,
  InstallPluginFromRegistryRequest,
  InstallPluginPackageRequest,
  InstallPluginRequest,
  InviteCreatedResponse,
  InviteSummary,
  KnowledgeGraphSnapshot,
  LoginRequest,
  McpTokenSummary,
  MergeKnowledgeEntityRequest,
  OpmlExportResponse,
  OpmlImportRequest,
  OpmlImportResponse,
  PluginCapabilityAuditEntry,
  PluginRecord,
  PluginRegistryIndexV1,
  PluginTrustRoot,
  PreviewCaptureRequest,
  PreviewCaptureResponse,
  PutPluginSecretRequest,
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
  SynthesisExportBundle,
  SynthesisExportRequest,
  TranslateBlocksRequest,
  TranslateBlocksResponse,
  TranslationProviderConfig,
  UnlockE2eeRequest,
  UpdateFenceSettingsRequest,
  UpsertAiEgressGrantRequest,
  UpsertAiProviderRequest,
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

  // M4: Spoiler-Free Reading Agent, Knowledge Synthesis, Daily Digests & Plugin Sandbox
  getFenceSettings?(): Promise<FenceSettings>;
  updateFenceSettings?(req: UpdateFenceSettingsRequest): Promise<FenceSettings>;
  summarizeDocument?(req: AgentSummaryRequest): Promise<AgentSummaryResponse>;
  getCharacterCards?(req: AgentCardsRequest): Promise<AgentCardsResponse>;
  askReadingAgent?(req: AgentAskRequest): Promise<AgentAskResponse>;
  listAgentThreads?(documentId?: string): Promise<AgentThreadSummary[]>;
  getAgentThread?(threadId: string): Promise<AgentThreadDetail>;
  listAiProviders?(): Promise<AiProviderConfig[]>;
  upsertAiProvider?(req: UpsertAiProviderRequest): Promise<AiProviderConfig>;
  deleteAiProvider?(providerId: string): Promise<boolean>;
  listAiEgressGrants?(): Promise<AiEgressGrant[]>;
  upsertAiEgressGrant?(req: UpsertAiEgressGrantRequest): Promise<AiEgressGrant>;
  deleteAiEgressGrant?(grantId: string): Promise<boolean>;
  getKnowledgeGraph?(): Promise<KnowledgeGraphSnapshot>;
  extractKnowledge?(req?: ExtractKnowledgeRequest): Promise<ExtractKnowledgeResponse>;
  confirmAgentProposal?(proposalId: string): Promise<CommitBatchResponse>;
  discardAgentProposal?(proposalId: string): Promise<boolean>;
  mergeKnowledgeEntity?(req: MergeKnowledgeEntityRequest): Promise<CommitBatchResponse>;
  listDailyDigests?(limit?: number): Promise<DailyDigestRecord[]>;
  generateDailyDigest?(req?: GenerateDailyDigestRequest): Promise<DailyDigestRecord>;
  exportSynthesisBundle?(req?: SynthesisExportRequest): Promise<SynthesisExportBundle>;
  downloadSynthesisZip?(req?: SynthesisExportRequest): Promise<Uint8Array>;
  exportSynthesisDirectory?(
    rootPath: string,
    req?: SynthesisExportRequest,
  ): Promise<DirectoryExportReport>;
  listPlugins?(): Promise<PluginRecord[]>;
  installPlugin?(req: InstallPluginRequest): Promise<PluginRecord>;
  grantPluginCapabilities?(
    pluginId: string,
    req: GrantPluginCapabilitiesRequest,
  ): Promise<PluginRecord>;
  uninstallPlugin?(pluginId: string): Promise<boolean>;
  evaluatePlugin?(
    pluginId: string,
    req?: EvaluatePluginRequest,
  ): Promise<EvaluatePluginResponse>;
  listPluginAudit?(
    pluginId?: string,
    limit?: number,
  ): Promise<PluginCapabilityAuditEntry[]>;

  // M5 (v3.0 GA): Signed WASM Plugins, Trust Roots, Registry, Scoped MCP PATs & Online Hot Backup
  listPluginTrustRoots?(): Promise<PluginTrustRoot[]>;
  addPluginTrustRoot?(req: AddPluginTrustRootRequest): Promise<PluginTrustRoot>;
  revokePluginTrustRoot?(keyId: string): Promise<PluginTrustRoot>;
  fetchPluginRegistry?(req: FetchPluginRegistryRequest): Promise<PluginRegistryIndexV1>;
  installPluginPackage?(req: InstallPluginPackageRequest): Promise<PluginRecord>;
  installPluginFromRegistry?(req: InstallPluginFromRegistryRequest): Promise<PluginRecord>;
  putPluginSecret?(pluginId: string, req: PutPluginSecretRequest): Promise<boolean>;
  listMcpTokens?(): Promise<McpTokenSummary[]>;
  createMcpToken?(req: CreateMcpTokenRequest): Promise<CreateMcpTokenResponse>;
  revokeMcpToken?(tokenId: string): Promise<boolean>;
  revokeAllMcpTokens?(): Promise<number>;
  getMcpSkillMarkdown?(): Promise<string>;
  runBackupSelfCheck?(): Promise<BackupVerifyReport>;
  createLocalBackup?(backupName: string): Promise<BackupManifestV1>;
  verifyLocalBackup?(backupName: string): Promise<BackupVerifyReport>;
}
