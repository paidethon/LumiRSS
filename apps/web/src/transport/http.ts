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
  ApiErrorPayload,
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

const WEB_SYNC_DISABLED_SNAPSHOT: SyncStatusSnapshot = {
  enabled: false,
  state: "disabled",
  server_url: null,
  remote_user_id: null,
  remote_username: null,
  last_pulled_remote_seq: 0,
  last_pushed_local_seq: 0,
  remote_head_seq: null,
  last_synced_at: null,
  backoff_until: null,
  last_error: null,
};

export class TransportError extends Error {
  readonly payload: ApiErrorPayload;

  constructor(payload: ApiErrorPayload) {
    super(payload.message);
    this.name = "TransportError";
    this.payload = payload;
  }
}

async function parseErrorResponse(response: Response): Promise<TransportError> {
  let payload: ApiErrorPayload = {
    code:
      response.status === 404
        ? "not_found"
        : response.status === 403
          ? "forbidden"
          : "internal",
    message: `HTTP ${response.status}`,
    retryable: response.status >= 500,
  };
  try {
    const parsed = (await response.json()) as Partial<ApiErrorPayload> | null;
    if (parsed && typeof parsed.code === "string" && typeof parsed.message === "string") {
      payload = {
        code: parsed.code,
        message: parsed.message,
        retryable: Boolean(parsed.retryable),
      };
    }
  } catch {
    // preserve fallback payload
  }
  return new TransportError(payload);
}

function toFetchBinaryBody(chunk: Uint8Array): Uint8Array<ArrayBuffer> {
  if (
    chunk.buffer instanceof ArrayBuffer &&
    chunk.byteOffset === 0 &&
    chunk.byteLength === chunk.buffer.byteLength
  ) {
    return chunk as Uint8Array<ArrayBuffer>;
  }
  if (chunk.buffer instanceof ArrayBuffer) {
    return new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength);
  }
  return new Uint8Array(chunk);
}

async function requestJson<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(`/api/v1${path}`, {
    credentials: "same-origin",
    ...init,
    headers: {
      "Content-Type": "application/json",
      ...(init?.headers ?? {}),
    },
  });

  if (!response.ok) {
    let payload: ApiErrorPayload = {
      code: "internal",
      message: `HTTP ${response.status}`,
      retryable: response.status >= 500,
    };
    try {
      payload = (await response.json()) as ApiErrorPayload;
    } catch {
      // preserve fallback payload
    }
    throw new TransportError(payload);
  }

  return (await response.json()) as T;
}

export class HttpTransport implements LumiTransport {
  readonly kind = "http" as const;

  bootstrap(): Promise<BootstrapStatus> {
    return requestJson<BootstrapStatus>("/bootstrap");
  }

  setupInitialAdmin(req: SetupRequest): Promise<AuthSuccessResponse> {
    return requestJson<AuthSuccessResponse>("/auth/setup", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  login(req: LoginRequest): Promise<AuthSuccessResponse> {
    return requestJson<AuthSuccessResponse>("/auth/login", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  activateInvite(req: ActivateInviteRequest): Promise<AuthSuccessResponse> {
    return requestJson<AuthSuccessResponse>("/auth/activate", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  registerPublic(req: SetupRequest): Promise<AuthSuccessResponse> {
    return requestJson<AuthSuccessResponse>("/auth/register", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async logout(): Promise<void> {
    await requestJson<{ ok: boolean }>("/auth/logout", { method: "POST" });
  }

  getWorkspace(): Promise<WorkspaceSnapshot> {
    return requestJson<WorkspaceSnapshot>("/workspace");
  }

  queryDocumentStream(req: DocumentStreamQuery): Promise<DocumentStreamPage> {
    return requestJson<DocumentStreamPage>("/documents/stream", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async getDocument(documentId: string): Promise<DocumentView | null> {
    const response = await fetch(
      `/api/v1/documents/detail?id=${encodeURIComponent(documentId)}`,
      {
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
      },
    );
    if (response.status === 404) {
      return null;
    }
    if (!response.ok) {
      let payload: ApiErrorPayload = {
        code: "internal",
        message: `HTTP ${response.status}`,
        retryable: response.status >= 500,
      };
      try {
        payload = (await response.json()) as ApiErrorPayload;
      } catch {
        // preserve fallback payload
      }
      throw new TransportError(payload);
    }
    return (await response.json()) as DocumentView;
  }

  async getDocumentChapter(
    documentId: string,
    chapterIndex: number,
  ): Promise<DocumentChapterView | null> {
    const response = await fetch(
      `/api/v1/documents/${encodeURIComponent(documentId)}/chapters/${chapterIndex}`,
      {
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
      },
    );
    if (response.status === 404) {
      return null;
    }
    if (!response.ok) {
      throw await parseErrorResponse(response);
    }
    return (await response.json()) as DocumentChapterView;
  }

  discoverSite(req: SiteDiscoverRequest): Promise<SiteDiscoverResponse> {
    return requestJson<SiteDiscoverResponse>("/sources/discover", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  previewCapture(req: PreviewCaptureRequest): Promise<PreviewCaptureResponse> {
    return requestJson<PreviewCaptureResponse>("/sources/preview-capture", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  subscribeCapture(req: SubscribeCaptureRequest): Promise<SubscribeSourceResponse> {
    return requestJson<SubscribeSourceResponse>("/sources/subscribe-capture", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  listSiteCatalog(): Promise<SiteCatalogEntry[]> {
    return requestJson<SiteCatalogEntry[]>("/sources/catalog");
  }

  listFilterRules(): Promise<FilterRule[]> {
    return requestJson<FilterRule[]>("/rules");
  }

  applyFilterRules(
    req: ApplyFilterRulesRequest = { rule_ids: null },
  ): Promise<ApplyFilterRulesResponse> {
    return requestJson<ApplyFilterRulesResponse>("/rules/apply", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  commitEvents(commands: DomainCommand[]): Promise<CommitBatchResponse> {
    return requestJson<CommitBatchResponse>("/events/commit", {
      method: "POST",
      body: JSON.stringify({ commands }),
    });
  }

  subscribeSource(req: SubscribeSourceRequest): Promise<SubscribeSourceResponse> {
    return requestJson<SubscribeSourceResponse>("/sources/subscribe", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  refreshSources(
    req: RefreshSourcesRequest = { source_ids: null, force: false },
  ): Promise<RefreshSourcesResponse> {
    return requestJson<RefreshSourcesResponse>("/sources/refresh", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  extractDocument(documentId: string): Promise<DocumentView> {
    return requestJson<DocumentView>("/documents/extract", {
      method: "POST",
      body: JSON.stringify({ document_id: documentId }),
    });
  }

  importOpml(req: OpmlImportRequest): Promise<OpmlImportResponse> {
    return requestJson<OpmlImportResponse>("/opml/import", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  exportOpml(): Promise<OpmlExportResponse> {
    return requestJson<OpmlExportResponse>("/opml/export");
  }

  getSyncStatus(): Promise<SyncStatusSnapshot> {
    return Promise.resolve(WEB_SYNC_DISABLED_SNAPSHOT);
  }

  configureSync(_req: ConfigureSyncRequest): Promise<SyncStatusSnapshot> {
    return Promise.reject(new Error("Remote lumid sync client is only used in Desktop mode"));
  }

  triggerSync(): Promise<SyncStatusSnapshot> {
    return Promise.reject(new Error("Remote lumid sync client is only used in Desktop mode"));
  }

  search(query: string, limit = 30): Promise<SearchHit[]> {
    const params = new URLSearchParams({ q: query, limit: String(limit) });
    return requestJson<SearchHit[]>(`/search?${params.toString()}`);
  }

  rebuildProjections(): Promise<RebuildReport> {
    return requestJson<RebuildReport>("/maintenance/rebuild-projections", {
      method: "POST",
    });
  }

  listUsers(): Promise<UserSummary[]> {
    return requestJson<UserSummary[]>("/admin/users");
  }

  listInvites(): Promise<InviteSummary[]> {
    return requestJson<InviteSummary[]>("/admin/invites");
  }

  createInvite(req: CreateInviteRequest): Promise<InviteCreatedResponse> {
    return requestJson<InviteCreatedResponse>("/admin/invites", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async setRegistrationPolicy(allowPublicRegistration: boolean): Promise<boolean> {
    const res = await requestJson<{ allow_public_registration: boolean }>(
      "/admin/registration-policy",
      {
        method: "PUT",
        body: JSON.stringify({ allow_public_registration: allowPublicRegistration }),
      },
    );
    return res.allow_public_registration;
  }

  // M3 Pillar 1: CAS Blobs, Multi-Chapter Bookshelf & Newsletter Mailbox

  initBlobUpload(req: BlobUploadInitRequest): Promise<BlobUploadSession> {
    return requestJson<BlobUploadSession>("/blobs/uploads", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async uploadBlobChunk(
    uploadId: string,
    chunk: Uint8Array,
    offset?: number,
  ): Promise<BlobUploadSession> {
    const headers: Record<string, string> = {
      "Content-Type": "application/octet-stream",
    };
    if (offset !== undefined) {
      headers["X-Lumi-Chunk-Offset"] = String(offset);
    }
    const response = await fetch(`/api/v1/blobs/uploads/${encodeURIComponent(uploadId)}`, {
      method: "PUT",
      credentials: "same-origin",
      headers,
      body: toFetchBinaryBody(chunk),
    });
    if (!response.ok) {
      throw await parseErrorResponse(response);
    }
    return (await response.json()) as BlobUploadSession;
  }

  completeBlobUpload(uploadId: string): Promise<BlobObjectMeta> {
    return requestJson<BlobObjectMeta>(
      `/blobs/uploads/${encodeURIComponent(uploadId)}/complete`,
      {
        method: "POST",
      },
    );
  }

  async fetchBlobBytes(
    sha256: string,
    range?: { start: number; end?: number },
  ): Promise<Uint8Array> {
    const headers: Record<string, string> = {};
    if (range !== undefined) {
      headers.Range = `bytes=${range.start}-${range.end ?? ""}`;
    }
    const response = await fetch(`/api/v1/blobs/${encodeURIComponent(sha256)}`, {
      credentials: "same-origin",
      headers,
    });
    if (!response.ok) {
      throw await parseErrorResponse(response);
    }
    return new Uint8Array(await response.arrayBuffer());
  }

  importLibraryFile(req: ImportLibraryFileRequest): Promise<ImportLibraryFileResponse> {
    return requestJson<ImportLibraryFileResponse>("/library/import", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async getImapConfig(): Promise<ImapMailboxConfig | null> {
    const response = await fetch("/api/v1/mailbox/imap", {
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
    });
    if (response.status === 404) {
      return null;
    }
    if (!response.ok) {
      throw await parseErrorResponse(response);
    }
    return (await response.json()) as ImapMailboxConfig | null;
  }

  configureImap(req: ConfigureImapRequest): Promise<ImapMailboxConfig> {
    return requestJson<ImapMailboxConfig>("/mailbox/imap", {
      method: "PUT",
      body: JSON.stringify(req),
    });
  }

  pullImapNewsletters(): Promise<ImapPullResponse> {
    return requestJson<ImapPullResponse>("/mailbox/imap/pull", {
      method: "POST",
    });
  }

  // M3 Pillar 2: Non-Destructive Bilingual Translation, Offline Dictionary & FSRS-5 Vocab

  listTranslationProviders(): Promise<TranslationProviderConfig[]> {
    return requestJson<TranslationProviderConfig[]>("/translation/providers");
  }

  upsertTranslationProvider(
    req: UpsertTranslationProviderRequest,
  ): Promise<TranslationProviderConfig> {
    return requestJson<TranslationProviderConfig>("/translation/providers", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async deleteTranslationProvider(providerId: string): Promise<boolean> {
    const res = await requestJson<{ deleted: boolean }>(
      `/translation/providers/${encodeURIComponent(providerId)}`,
      {
        method: "DELETE",
      },
    );
    return res.deleted;
  }

  translateBlocks(req: TranslateBlocksRequest): Promise<TranslateBlocksResponse> {
    return requestJson<TranslateBlocksResponse>("/translation/blocks", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  lookupDictionary(query: string, limit = 10): Promise<DictionaryLookupResponse> {
    const params = new URLSearchParams({ q: query, limit: String(limit) });
    return requestJson<DictionaryLookupResponse>(`/dictionary/lookup?${params.toString()}`);
  }

  importDictionary(req: ImportDictionaryRequest): Promise<ImportDictionaryResponse> {
    return requestJson<ImportDictionaryResponse>("/dictionary/import", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  listVocabCards(dueOnly = false): Promise<VocabCard[]> {
    return requestJson<VocabCard[]>(`/vocab/cards?due_only=${dueOnly}`);
  }

  getVocabStats(): Promise<VocabStatsSnapshot> {
    return requestJson<VocabStatsSnapshot>("/vocab/stats");
  }

  reviewVocabCard(req: ReviewVocabCardRequest): Promise<ReviewVocabCardResponse> {
    return requestJson<ReviewVocabCardResponse>("/vocab/review", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  // M3 Pillar 3: Zero-Knowledge Lock-Free WebDAV / S3 E2EE Sync

  getE2eeStatus(): Promise<E2eeStatusSnapshot> {
    return requestJson<E2eeStatusSnapshot>("/e2ee/status");
  }

  configureE2ee(req: ConfigureE2eeRequest): Promise<E2eeStatusSnapshot> {
    return requestJson<E2eeStatusSnapshot>("/e2ee/configure", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  unlockE2ee(req: UnlockE2eeRequest): Promise<E2eeStatusSnapshot> {
    return requestJson<E2eeStatusSnapshot>("/e2ee/unlock", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  rotateE2eePassphrase(req: RotateE2eePassphraseRequest): Promise<E2eeStatusSnapshot> {
    return requestJson<E2eeStatusSnapshot>("/e2ee/rotate-passphrase", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  triggerE2eeSync(): Promise<E2eeSyncReport> {
    return requestJson<E2eeSyncReport>("/e2ee/sync", {
      method: "POST",
    });
  }

  // M4: Spoiler-Free Reading Agent, Knowledge Synthesis, Daily Digests & Plugin Sandbox

  getFenceSettings(): Promise<FenceSettings> {
    return requestJson<FenceSettings>("/agent/fence-settings");
  }

  updateFenceSettings(req: UpdateFenceSettingsRequest): Promise<FenceSettings> {
    return requestJson<FenceSettings>("/agent/fence-settings", {
      method: "PUT",
      body: JSON.stringify(req),
    });
  }

  summarizeDocument(req: AgentSummaryRequest): Promise<AgentSummaryResponse> {
    return requestJson<AgentSummaryResponse>("/agent/summarize", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  getCharacterCards(req: AgentCardsRequest): Promise<AgentCardsResponse> {
    return requestJson<AgentCardsResponse>("/agent/cards", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  askReadingAgent(req: AgentAskRequest): Promise<AgentAskResponse> {
    return requestJson<AgentAskResponse>("/agent/ask", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  listAgentThreads(documentId?: string): Promise<AgentThreadSummary[]> {
    const query =
      documentId !== undefined && documentId.length > 0
        ? `?${new URLSearchParams({ document_id: documentId }).toString()}`
        : "";
    return requestJson<AgentThreadSummary[]>(`/agent/threads${query}`);
  }

  getAgentThread(threadId: string): Promise<AgentThreadDetail> {
    return requestJson<AgentThreadDetail>(`/agent/threads/${encodeURIComponent(threadId)}`);
  }

  listAiProviders(): Promise<AiProviderConfig[]> {
    return requestJson<AiProviderConfig[]>("/ai/providers");
  }

  upsertAiProvider(req: UpsertAiProviderRequest): Promise<AiProviderConfig> {
    return requestJson<AiProviderConfig>("/ai/providers", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async deleteAiProvider(providerId: string): Promise<boolean> {
    const res = await requestJson<boolean | { deleted: boolean }>(
      `/ai/providers/${encodeURIComponent(providerId)}`,
      { method: "DELETE" },
    );
    return typeof res === "boolean" ? res : Boolean(res.deleted);
  }

  listAiEgressGrants(): Promise<AiEgressGrant[]> {
    return requestJson<AiEgressGrant[]>("/ai/egress-grants");
  }

  upsertAiEgressGrant(req: UpsertAiEgressGrantRequest): Promise<AiEgressGrant> {
    return requestJson<AiEgressGrant>("/ai/egress-grants", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async deleteAiEgressGrant(grantId: string): Promise<boolean> {
    const res = await requestJson<boolean | { deleted: boolean }>(
      `/ai/egress-grants/${encodeURIComponent(grantId)}`,
      { method: "DELETE" },
    );
    return typeof res === "boolean" ? res : Boolean(res.deleted);
  }

  getKnowledgeGraph(): Promise<KnowledgeGraphSnapshot> {
    return requestJson<KnowledgeGraphSnapshot>("/synthesis/graph");
  }

  extractKnowledge(
    req: ExtractKnowledgeRequest = { document_ids: null, auto_confirm: false },
  ): Promise<ExtractKnowledgeResponse> {
    return requestJson<ExtractKnowledgeResponse>("/synthesis/extract", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  confirmAgentProposal(proposalId: string): Promise<CommitBatchResponse> {
    return requestJson<CommitBatchResponse>(
      `/synthesis/proposals/${encodeURIComponent(proposalId)}/confirm`,
      { method: "POST" },
    );
  }

  async discardAgentProposal(proposalId: string): Promise<boolean> {
    const res = await requestJson<boolean | { discarded?: boolean; deleted?: boolean }>(
      `/synthesis/proposals/${encodeURIComponent(proposalId)}/discard`,
      { method: "POST" },
    );
    return typeof res === "boolean" ? res : Boolean(res.discarded ?? res.deleted);
  }

  mergeKnowledgeEntity(req: MergeKnowledgeEntityRequest): Promise<CommitBatchResponse> {
    return requestJson<CommitBatchResponse>("/synthesis/entities/merge", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  listDailyDigests(limit?: number): Promise<DailyDigestRecord[]> {
    const query =
      limit !== undefined ? `?${new URLSearchParams({ limit: String(limit) }).toString()}` : "";
    return requestJson<DailyDigestRecord[]>(`/synthesis/digests${query}`);
  }

  generateDailyDigest(
    req: GenerateDailyDigestRequest = { digest_date: null, force: false, provider_id: null },
  ): Promise<DailyDigestRecord> {
    return requestJson<DailyDigestRecord>("/synthesis/digests/generate", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  exportSynthesisBundle(
    req: SynthesisExportRequest = {
      format: "obsidian_vault",
      include_digests: true,
      overwrite_conflicts: false,
    },
  ): Promise<SynthesisExportBundle> {
    return requestJson<SynthesisExportBundle>("/synthesis/export", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async downloadSynthesisZip(
    req: SynthesisExportRequest = {
      format: "obsidian_vault",
      include_digests: true,
      overwrite_conflicts: false,
    },
  ): Promise<Uint8Array> {
    const response = await fetch("/api/v1/synthesis/export-zip", {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(req),
    });
    if (!response.ok) {
      throw await parseErrorResponse(response);
    }
    return new Uint8Array(await response.arrayBuffer());
  }

  listPlugins(): Promise<PluginRecord[]> {
    return requestJson<PluginRecord[]>("/plugins");
  }

  installPlugin(req: InstallPluginRequest): Promise<PluginRecord> {
    return requestJson<PluginRecord>("/plugins", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  grantPluginCapabilities(
    pluginId: string,
    req: GrantPluginCapabilitiesRequest,
  ): Promise<PluginRecord> {
    return requestJson<PluginRecord>(`/plugins/${encodeURIComponent(pluginId)}/grants`, {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async uninstallPlugin(pluginId: string): Promise<boolean> {
    const res = await requestJson<boolean | { deleted: boolean }>(
      `/plugins/${encodeURIComponent(pluginId)}`,
      { method: "DELETE" },
    );
    return typeof res === "boolean" ? res : Boolean(res.deleted);
  }

  evaluatePlugin(
    pluginId: string,
    req: EvaluatePluginRequest = {
      document_id: null,
      contribution_id: null,
      invoke_capability: null,
    },
  ): Promise<EvaluatePluginResponse> {
    return requestJson<EvaluatePluginResponse>(
      `/plugins/${encodeURIComponent(pluginId)}/evaluate`,
      {
        method: "POST",
        body: JSON.stringify(req),
      },
    );
  }

  listPluginAudit(pluginId?: string, limit?: number): Promise<PluginCapabilityAuditEntry[]> {
    const params = new URLSearchParams();
    if (pluginId !== undefined && pluginId.length > 0) {
      params.set("plugin_id", pluginId);
    }
    if (limit !== undefined) {
      params.set("limit", String(limit));
    }
    const query = params.toString();
    return requestJson<PluginCapabilityAuditEntry[]>(
      query.length > 0 ? `/plugins/audit?${query}` : "/plugins/audit",
    );
  }

  // M5 (v3.0 GA): Signed WASM Plugins, Trust Roots, Registry, Scoped MCP PATs & Online Hot Backup

  listPluginTrustRoots(): Promise<PluginTrustRoot[]> {
    return requestJson<PluginTrustRoot[]>("/plugins/trust-roots");
  }

  addPluginTrustRoot(req: AddPluginTrustRootRequest): Promise<PluginTrustRoot> {
    return requestJson<PluginTrustRoot>("/plugins/trust-roots", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  revokePluginTrustRoot(keyId: string): Promise<PluginTrustRoot> {
    return requestJson<PluginTrustRoot>(`/plugins/trust-roots/${encodeURIComponent(keyId)}`, {
      method: "DELETE",
    });
  }

  fetchPluginRegistry(req: FetchPluginRegistryRequest): Promise<PluginRegistryIndexV1> {
    return requestJson<PluginRegistryIndexV1>("/plugins/registry/fetch", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  installPluginPackage(req: InstallPluginPackageRequest): Promise<PluginRecord> {
    return requestJson<PluginRecord>("/plugins/package", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  installPluginFromRegistry(req: InstallPluginFromRegistryRequest): Promise<PluginRecord> {
    return requestJson<PluginRecord>("/plugins/registry/install", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async putPluginSecret(pluginId: string, req: PutPluginSecretRequest): Promise<boolean> {
    const res = await requestJson<boolean | { saved: boolean }>(
      `/plugins/${encodeURIComponent(pluginId)}/secrets`,
      {
        method: "POST",
        body: JSON.stringify(req),
      },
    );
    return typeof res === "boolean" ? res : Boolean(res.saved);
  }

  listMcpTokens(): Promise<McpTokenSummary[]> {
    return requestJson<McpTokenSummary[]>("/auth/mcp-tokens");
  }

  createMcpToken(req: CreateMcpTokenRequest): Promise<CreateMcpTokenResponse> {
    return requestJson<CreateMcpTokenResponse>("/auth/mcp-tokens", {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  async revokeMcpToken(tokenId: string): Promise<boolean> {
    const res = await requestJson<boolean | { deleted?: boolean; revoked?: boolean }>(
      `/auth/mcp-tokens/${encodeURIComponent(tokenId)}`,
      {
        method: "DELETE",
      },
    );
    return typeof res === "boolean" ? res : Boolean(res.deleted ?? res.revoked);
  }

  revokeAllMcpTokens(): Promise<number> {
    return requestJson<number>("/auth/mcp-tokens/revoke-all", {
      method: "POST",
    });
  }

  async getMcpSkillMarkdown(): Promise<string> {
    const response = await fetch("/api/v1/mcp/skill", {
      credentials: "same-origin",
      headers: { Accept: "text/markdown, text/plain" },
    });
    if (!response.ok) {
      throw await parseErrorResponse(response);
    }
    return response.text();
  }

  runBackupSelfCheck(): Promise<BackupVerifyReport> {
    return requestJson<BackupVerifyReport>("/maintenance/backup-selfcheck", {
      method: "POST",
    });
  }

  createLocalBackup(_backupName: string): Promise<BackupManifestV1> {
    return Promise.reject(
      new Error("Named local backup directory creation is only available in Desktop local mode"),
    );
  }

  verifyLocalBackup(_backupName: string): Promise<BackupVerifyReport> {
    return Promise.reject(
      new Error("Named local backup verification is only available in Desktop local mode"),
    );
  }
}
