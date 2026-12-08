import { invoke } from "@tauri-apps/api/core";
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
  LumiTransport,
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
} from "@lumi/contracts";

const BASE64_CHUNK_SIZE = 0x8000;

function bytesToBase64(bytes: Uint8Array): string {
  if (bytes.byteLength === 0) return "";
  const parts: string[] = [];
  for (let i = 0; i < bytes.byteLength; i += BASE64_CHUNK_SIZE) {
    const slice = bytes.subarray(i, Math.min(i + BASE64_CHUNK_SIZE, bytes.byteLength));
    let chunkStr = "";
    for (let j = 0; j < slice.length; j += 1) {
      chunkStr += String.fromCharCode(slice[j] ?? 0);
    }
    parts.push(chunkStr);
  }
  return btoa(parts.join(""));
}

function base64ToBytes(base64: string): Uint8Array {
  if (!base64) return new Uint8Array(0);
  const binary = atob(base64);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    out[i] = binary.charCodeAt(i);
  }
  return out;
}

type TauriBinaryPayload = { bytes_base64: string } | string | number[] | Uint8Array;

function decodeTauriBinary(payload: TauriBinaryPayload): Uint8Array {
  if (payload instanceof Uint8Array) return payload;
  if (typeof payload === "string") return base64ToBytes(payload);
  if (Array.isArray(payload)) return new Uint8Array(payload);
  return base64ToBytes(payload.bytes_base64);
}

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

  queryDocumentStream(req: DocumentStreamQuery): Promise<DocumentStreamPage> {
    return invoke<DocumentStreamPage>("lumi_query_documents", { req });
  }

  getDocument(documentId: string): Promise<DocumentView | null> {
    return invoke<DocumentView | null>("lumi_get_document", { documentId });
  }

  getDocumentChapter(
    documentId: string,
    chapterIndex: number,
  ): Promise<DocumentChapterView | null> {
    return invoke<DocumentChapterView | null>("lumi_get_document_chapter", {
      documentId,
      chapterIndex,
    });
  }

  discoverSite(req: SiteDiscoverRequest): Promise<SiteDiscoverResponse> {
    return invoke<SiteDiscoverResponse>("lumi_discover_site", { req });
  }

  previewCapture(req: PreviewCaptureRequest): Promise<PreviewCaptureResponse> {
    return invoke<PreviewCaptureResponse>("lumi_preview_capture", { req });
  }

  subscribeCapture(req: SubscribeCaptureRequest): Promise<SubscribeSourceResponse> {
    return invoke<SubscribeSourceResponse>("lumi_subscribe_capture", { req });
  }

  listSiteCatalog(): Promise<SiteCatalogEntry[]> {
    return invoke<SiteCatalogEntry[]>("lumi_list_site_catalog");
  }

  listFilterRules(): Promise<FilterRule[]> {
    return invoke<FilterRule[]>("lumi_list_filter_rules");
  }

  applyFilterRules(
    req: ApplyFilterRulesRequest = { rule_ids: null },
  ): Promise<ApplyFilterRulesResponse> {
    return invoke<ApplyFilterRulesResponse>("lumi_apply_filter_rules", { req });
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

  // M3 Pillar 1: CAS Blobs, Multi-Chapter Bookshelf & Newsletter Mailbox

  initBlobUpload(req: BlobUploadInitRequest): Promise<BlobUploadSession> {
    return invoke<BlobUploadSession>("lumi_blob_init_upload", { req });
  }

  uploadBlobChunk(
    uploadId: string,
    chunk: Uint8Array,
    offset?: number,
  ): Promise<BlobUploadSession> {
    return invoke<BlobUploadSession>("lumi_blob_upload_chunk", {
      uploadId,
      chunkBase64: bytesToBase64(chunk),
      offset,
    });
  }

  completeBlobUpload(uploadId: string): Promise<BlobObjectMeta> {
    return invoke<BlobObjectMeta>("lumi_blob_complete_upload", { uploadId });
  }

  async fetchBlobBytes(
    sha256: string,
    range?: { start: number; end?: number },
  ): Promise<Uint8Array> {
    const res = await invoke<{ bytes_base64: string }>("lumi_blob_read", {
      sha256,
      start: range?.start ?? null,
      end: range?.end ?? null,
    });
    return base64ToBytes(res.bytes_base64);
  }

  importLibraryFile(req: ImportLibraryFileRequest): Promise<ImportLibraryFileResponse> {
    return invoke<ImportLibraryFileResponse>("lumi_import_library_file", { req });
  }

  getImapConfig(): Promise<ImapMailboxConfig | null> {
    return invoke<ImapMailboxConfig | null>("lumi_get_imap_config");
  }

  configureImap(req: ConfigureImapRequest): Promise<ImapMailboxConfig> {
    return invoke<ImapMailboxConfig>("lumi_configure_imap", { req });
  }

  pullImapNewsletters(): Promise<ImapPullResponse> {
    return invoke<ImapPullResponse>("lumi_pull_imap");
  }

  // M3 Pillar 2: Non-Destructive Bilingual Translation, Offline Dictionary & FSRS-5 Vocab

  listTranslationProviders(): Promise<TranslationProviderConfig[]> {
    return invoke<TranslationProviderConfig[]>("lumi_list_translation_providers");
  }

  upsertTranslationProvider(
    req: UpsertTranslationProviderRequest,
  ): Promise<TranslationProviderConfig> {
    return invoke<TranslationProviderConfig>("lumi_upsert_translation_provider", { req });
  }

  deleteTranslationProvider(providerId: string): Promise<boolean> {
    return invoke<boolean>("lumi_delete_translation_provider", { providerId });
  }

  translateBlocks(req: TranslateBlocksRequest): Promise<TranslateBlocksResponse> {
    return invoke<TranslateBlocksResponse>("lumi_translate_blocks", { req });
  }

  lookupDictionary(query: string, limit = 10): Promise<DictionaryLookupResponse> {
    return invoke<DictionaryLookupResponse>("lumi_lookup_dictionary", { query, limit });
  }

  importDictionary(req: ImportDictionaryRequest): Promise<ImportDictionaryResponse> {
    return invoke<ImportDictionaryResponse>("lumi_import_dictionary", { req });
  }

  listVocabCards(dueOnly = false): Promise<VocabCard[]> {
    return invoke<VocabCard[]>("lumi_list_vocab_cards", { dueOnly });
  }

  getVocabStats(): Promise<VocabStatsSnapshot> {
    return invoke<VocabStatsSnapshot>("lumi_vocab_stats");
  }

  reviewVocabCard(req: ReviewVocabCardRequest): Promise<ReviewVocabCardResponse> {
    return invoke<ReviewVocabCardResponse>("lumi_review_vocab_card", { req });
  }

  // M3 Pillar 3: Zero-Knowledge Lock-Free WebDAV / S3 E2EE Sync

  getE2eeStatus(): Promise<E2eeStatusSnapshot> {
    return invoke<E2eeStatusSnapshot>("lumi_e2ee_status");
  }

  configureE2ee(req: ConfigureE2eeRequest): Promise<E2eeStatusSnapshot> {
    return invoke<E2eeStatusSnapshot>("lumi_configure_e2ee", { req });
  }

  unlockE2ee(req: UnlockE2eeRequest): Promise<E2eeStatusSnapshot> {
    return invoke<E2eeStatusSnapshot>("lumi_unlock_e2ee", { req });
  }

  rotateE2eePassphrase(req: RotateE2eePassphraseRequest): Promise<E2eeStatusSnapshot> {
    return invoke<E2eeStatusSnapshot>("lumi_rotate_e2ee_passphrase", { req });
  }

  triggerE2eeSync(): Promise<E2eeSyncReport> {
    return invoke<E2eeSyncReport>("lumi_trigger_e2ee_sync");
  }

  // M4: Spoiler-Free Reading Agent, Knowledge Synthesis, Daily Digests & Plugin Sandbox

  getFenceSettings(): Promise<FenceSettings> {
    return invoke<FenceSettings>("lumi_get_fence_settings");
  }

  updateFenceSettings(req: UpdateFenceSettingsRequest): Promise<FenceSettings> {
    return invoke<FenceSettings>("lumi_update_fence_settings", { req });
  }

  summarizeDocument(req: AgentSummaryRequest): Promise<AgentSummaryResponse> {
    return invoke<AgentSummaryResponse>("lumi_agent_summarize", { req });
  }

  getCharacterCards(req: AgentCardsRequest): Promise<AgentCardsResponse> {
    return invoke<AgentCardsResponse>("lumi_agent_cards", { req });
  }

  askReadingAgent(req: AgentAskRequest): Promise<AgentAskResponse> {
    return invoke<AgentAskResponse>("lumi_agent_ask", { req });
  }

  listAgentThreads(documentId?: string): Promise<AgentThreadSummary[]> {
    return invoke<AgentThreadSummary[]>("lumi_list_agent_threads", {
      documentId: documentId ?? null,
    });
  }

  getAgentThread(threadId: string): Promise<AgentThreadDetail> {
    return invoke<AgentThreadDetail>("lumi_get_agent_thread", { threadId });
  }

  listAiProviders(): Promise<AiProviderConfig[]> {
    return invoke<AiProviderConfig[]>("lumi_list_ai_providers");
  }

  upsertAiProvider(req: UpsertAiProviderRequest): Promise<AiProviderConfig> {
    return invoke<AiProviderConfig>("lumi_upsert_ai_provider", { req });
  }

  deleteAiProvider(providerId: string): Promise<boolean> {
    return invoke<boolean>("lumi_delete_ai_provider", { providerId });
  }

  listAiEgressGrants(): Promise<AiEgressGrant[]> {
    return invoke<AiEgressGrant[]>("lumi_list_ai_egress_grants");
  }

  upsertAiEgressGrant(req: UpsertAiEgressGrantRequest): Promise<AiEgressGrant> {
    return invoke<AiEgressGrant>("lumi_upsert_ai_egress_grant", { req });
  }

  deleteAiEgressGrant(grantId: string): Promise<boolean> {
    return invoke<boolean>("lumi_delete_ai_egress_grant", { grantId });
  }

  getKnowledgeGraph(): Promise<KnowledgeGraphSnapshot> {
    return invoke<KnowledgeGraphSnapshot>("lumi_get_knowledge_graph");
  }

  extractKnowledge(
    req: ExtractKnowledgeRequest = { document_ids: null, auto_confirm: false },
  ): Promise<ExtractKnowledgeResponse> {
    return invoke<ExtractKnowledgeResponse>("lumi_extract_knowledge", { req });
  }

  confirmAgentProposal(proposalId: string): Promise<CommitBatchResponse> {
    return invoke<CommitBatchResponse>("lumi_confirm_agent_proposal", { proposalId });
  }

  discardAgentProposal(proposalId: string): Promise<boolean> {
    return invoke<boolean>("lumi_discard_agent_proposal", { proposalId });
  }

  mergeKnowledgeEntity(req: MergeKnowledgeEntityRequest): Promise<CommitBatchResponse> {
    return invoke<CommitBatchResponse>("lumi_merge_knowledge_entity", { req });
  }

  listDailyDigests(limit?: number): Promise<DailyDigestRecord[]> {
    return invoke<DailyDigestRecord[]>("lumi_list_daily_digests", {
      limit: limit ?? null,
    });
  }

  generateDailyDigest(
    req: GenerateDailyDigestRequest = { digest_date: null, force: false, provider_id: null },
  ): Promise<DailyDigestRecord> {
    return invoke<DailyDigestRecord>("lumi_generate_daily_digest", { req });
  }

  exportSynthesisBundle(
    req: SynthesisExportRequest = {
      format: "obsidian_vault",
      include_digests: true,
      overwrite_conflicts: false,
    },
  ): Promise<SynthesisExportBundle> {
    return invoke<SynthesisExportBundle>("lumi_export_synthesis_bundle", { req });
  }

  async downloadSynthesisZip(
    req: SynthesisExportRequest = {
      format: "obsidian_vault",
      include_digests: true,
      overwrite_conflicts: false,
    },
  ): Promise<Uint8Array> {
    const payload = await invoke<TauriBinaryPayload>("lumi_export_synthesis_zip", { req });
    return decodeTauriBinary(payload);
  }

  exportSynthesisDirectory(
    rootPath: string,
    req: SynthesisExportRequest = {
      format: "markdown_dir",
      include_digests: true,
      overwrite_conflicts: false,
    },
  ): Promise<DirectoryExportReport> {
    return invoke<DirectoryExportReport>("lumi_export_synthesis_directory", { rootPath, req });
  }

  listPlugins(): Promise<PluginRecord[]> {
    return invoke<PluginRecord[]>("lumi_list_plugins");
  }

  installPlugin(req: InstallPluginRequest): Promise<PluginRecord> {
    return invoke<PluginRecord>("lumi_install_plugin", { req });
  }

  grantPluginCapabilities(
    pluginId: string,
    req: GrantPluginCapabilitiesRequest,
  ): Promise<PluginRecord> {
    return invoke<PluginRecord>("lumi_grant_plugin_capabilities", { pluginId, req });
  }

  uninstallPlugin(pluginId: string): Promise<boolean> {
    return invoke<boolean>("lumi_uninstall_plugin", { pluginId });
  }

  evaluatePlugin(
    pluginId: string,
    req: EvaluatePluginRequest = {
      document_id: null,
      contribution_id: null,
      invoke_capability: null,
    },
  ): Promise<EvaluatePluginResponse> {
    return invoke<EvaluatePluginResponse>("lumi_evaluate_plugin", { pluginId, req });
  }

  listPluginAudit(pluginId?: string, limit?: number): Promise<PluginCapabilityAuditEntry[]> {
    return invoke<PluginCapabilityAuditEntry[]>("lumi_list_plugin_audit", {
      pluginId: pluginId ?? null,
      limit: limit ?? null,
    });
  }

  // M5 (v3.0 GA): Signed WASM Plugins, Trust Roots, Registry, Scoped MCP PATs & Online Hot Backup

  listPluginTrustRoots(): Promise<PluginTrustRoot[]> {
    return invoke<PluginTrustRoot[]>("lumi_list_plugin_trust_roots");
  }

  addPluginTrustRoot(req: AddPluginTrustRootRequest): Promise<PluginTrustRoot> {
    return invoke<PluginTrustRoot>("lumi_add_plugin_trust_root", { req });
  }

  revokePluginTrustRoot(keyId: string): Promise<PluginTrustRoot> {
    return invoke<PluginTrustRoot>("lumi_revoke_plugin_trust_root", { keyId });
  }

  fetchPluginRegistry(req: FetchPluginRegistryRequest): Promise<PluginRegistryIndexV1> {
    return invoke<PluginRegistryIndexV1>("lumi_fetch_plugin_registry", { req });
  }

  installPluginPackage(req: InstallPluginPackageRequest): Promise<PluginRecord> {
    return invoke<PluginRecord>("lumi_install_plugin_package", { req });
  }

  installPluginFromRegistry(req: InstallPluginFromRegistryRequest): Promise<PluginRecord> {
    return invoke<PluginRecord>("lumi_install_plugin_from_registry", { req });
  }

  putPluginSecret(pluginId: string, req: PutPluginSecretRequest): Promise<boolean> {
    return invoke<boolean>("lumi_put_plugin_secret", { pluginId, req });
  }

  listMcpTokens(): Promise<McpTokenSummary[]> {
    return Promise.resolve([]);
  }

  createMcpToken(_req: CreateMcpTokenRequest): Promise<CreateMcpTokenResponse> {
    return Promise.reject(
      new Error(
        "Scoped MCP PATs are only available in lumid server mode; use `lumi mcp serve --db <path> --read-only` locally",
      ),
    );
  }

  revokeMcpToken(_tokenId: string): Promise<boolean> {
    return Promise.resolve(false);
  }

  revokeAllMcpTokens(): Promise<number> {
    return Promise.resolve(0);
  }

  getMcpSkillMarkdown(): Promise<string> {
    return invoke<string>("lumi_get_mcp_skill", {});
  }

  runBackupSelfCheck(): Promise<BackupVerifyReport> {
    return invoke<BackupVerifyReport>("lumi_backup_selfcheck", {});
  }

  createLocalBackup(backupName: string): Promise<BackupManifestV1> {
    return invoke<BackupManifestV1>("lumi_create_local_backup", { backupName });
  }

  verifyLocalBackup(backupName: string): Promise<BackupVerifyReport> {
    return invoke<BackupVerifyReport>("lumi_verify_local_backup", { backupName });
  }
}
