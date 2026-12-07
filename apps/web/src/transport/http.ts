import type {
  ActivateInviteRequest,
  ApiErrorPayload,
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
}
