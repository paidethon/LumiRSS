export * from "./generated";

import type {
  ActivateInviteRequest,
  AuthSuccessResponse,
  BootstrapStatus,
  CommitBatchResponse,
  CreateInviteRequest,
  DomainCommand,
  InviteCreatedResponse,
  InviteSummary,
  LoginRequest,
  RebuildReport,
  SearchHit,
  SetupRequest,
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
  commitEvents(commands: DomainCommand[]): Promise<CommitBatchResponse>;
  search(query: string, limit?: number): Promise<SearchHit[]>;
  rebuildProjections(): Promise<RebuildReport>;
  listUsers(): Promise<UserSummary[]>;
  listInvites(): Promise<InviteSummary[]>;
  createInvite(req: CreateInviteRequest): Promise<InviteCreatedResponse>;
  setRegistrationPolicy(allowPublicRegistration: boolean): Promise<boolean>;
}
