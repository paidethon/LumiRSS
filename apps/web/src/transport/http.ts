import type {
  ActivateInviteRequest,
  ApiErrorPayload,
  AuthSuccessResponse,
  BootstrapStatus,
  CommitBatchResponse,
  CreateInviteRequest,
  DomainCommand,
  InviteCreatedResponse,
  InviteSummary,
  LoginRequest,
  LumiTransport,
  RebuildReport,
  SearchHit,
  SetupRequest,
  UserSummary,
  WorkspaceSnapshot,
} from "@lumi/contracts";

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
    headers: {
      "Content-Type": "application/json",
      ...(init?.headers ?? {}),
    },
    ...init,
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
