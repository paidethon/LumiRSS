import React from "react";
import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  BackupManifestV1,
  BackupVerifyReport,
  CitationAnchor,
  CreateMcpTokenResponse,
  FenceManifest,
  KnowledgeGraphSnapshot,
  LumiTransport,
  McpTokenSummary,
  PluginPackageV1,
  PluginRecord,
  PluginRegistryIndexV1,
  PluginTrustRoot,
  WorkspaceSnapshot,
} from "@lumi/contracts";
import { CitationChip, SpoilerFenceBadge } from "@lumi/ui";
import { invoke } from "@tauri-apps/api/core";
import { App } from "../App";
import { useUiStore } from "../store/ui-store";
import { HttpTransport } from "../transport/http";
import { TauriIpcTransport } from "../transport/tauri";
import { KnowledgeSynthesisModal } from "../views/KnowledgeSynthesisModal";
import { McpSettingsModal } from "../views/McpSettingsModal";
import { PluginSandboxModal } from "../views/PluginSandboxModal";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

function renderWithQuery(ui: React.ReactElement): ReturnType<typeof render> {
  const client = new QueryClient({
    defaultOptions: {
      queries: { retry: false, refetchOnWindowFocus: false },
      mutations: { retry: false },
    },
  });
  return render(<QueryClientProvider client={client}>{ui}</QueryClientProvider>);
}

function resetUi(): void {
  useUiStore.setState({
    filter: "all",
    selectedSubscriptionId: null,
    selectedDocId: null,
    sentenceFocusMode: false,
    activeSentenceIndex: 0,
    theme: "stone-light",
    einkMode: false,
    sortMode: "chronological",
    collapseStories: true,
    viewModeFilter: null,
    activeMedia: null,
    mobilePane: "stream",
  });
}

const SAMPLE_MANIFEST: FenceManifest = {
  schema_version: 1,
  document_id: "doc_m5",
  revision_id: "rev_m5_1",
  anchor_state: "ready",
  strictness: "sentence",
  cursor_chapter: 0,
  cursor_block: 1,
  cursor_sentence: 2,
  cursor_char_limit: 320,
  visible_chapters: 1,
  total_chapters: 3,
  visible_chars: 900,
  total_chars: 3000,
  dropped_cross_fence_spans: 2,
  footnote_chapters_included: [2],
  cursor_fingerprint: "fp_m5_deadbeef",
};

const SAMPLE_ANCHOR: CitationAnchor = {
  document_id: "doc_m5",
  revision_id: "rev_m5_1",
  chapter_index: 0,
  block_index: 1,
  sentence_index: 2,
  char_start: 10,
  char_end: 42,
  quote_sha256: "b".repeat(64),
  quote_prefix: "Every capability must be explicitly granted.",
};

const SAMPLE_BACKUP_REPORT: BackupVerifyReport = {
  ok: true,
  store_epoch: "epoch_2026_12",
  head_seq: 88,
  events_count: 142,
  documents_count: 19,
  sqlite_sha256: "c".repeat(64),
  sqlite_byte_length: 262_144,
  verified_blobs: 7,
  uncached_remote_blobs: [],
  elapsed_ms: 42,
};

const SAMPLE_BACKUP_MANIFEST: BackupManifestV1 = {
  format_version: 1,
  app_version: "3.0.0",
  store_epoch: "epoch_2026_12",
  head_seq: 88,
  events_count: 142,
  documents_count: 19,
  sqlite_sha256: "c".repeat(64),
  sqlite_byte_length: 262_144,
  blobs: [{ sha256: "d".repeat(64), byte_length: 4096 }],
  uncached_remote_blobs: [],
  created_at: 1_765_000_000_000,
};

const SAMPLE_TRUST_ROOT: PluginTrustRoot = {
  key_id: "pub.lumi.official-2026",
  label: "LumiRSS Official",
  pubkey_hex: "1".repeat(64),
  fingerprint_sha256: "2".repeat(64),
  added_at: 1_765_000_000_000,
  revoked_at: null,
};

const SAMPLE_WASM_PLUGIN: PluginRecord = {
  plugin_id: "lumi.wasm-glossary",
  manifest: {
    schema_version: 1,
    id: "lumi.wasm-glossary",
    name: "WASM 术语助手",
    version: "1.2.0",
    runtime: "wasm32",
    domains: ["reader", "synthesis"],
    capabilities: [
      {
        capability: { kind: "read_fenced_context", max_spans: 8 },
        rationale: "读取当前围栏内已读片段以提取术语。",
      },
      {
        capability: { kind: "secret_get", secret_key: "glossary_api_key" },
        rationale: "访问受隔离的词典 API 密钥。",
      },
    ],
    contributions: [
      {
        kind: "reader_panel",
        id: "glossary-panel",
        title: "术语表",
        max_spans: 8,
        template_body: "",
      },
    ],
    services: [],
    entry_sha256: "3".repeat(64),
    min_core_version: 1,
  },
  manifest_sha256: "4".repeat(64),
  enabled: true,
  granted_capabilities: [{ kind: "read_fenced_context", max_spans: 8 }],
  publisher_key_id: "pub.lumi.official-2026",
  publisher_pubkey_fingerprint: "2".repeat(64),
  signature_verified: true,
  signed_at: 1_765_000_010_000,
  installed_at: 1_765_000_020_000,
  updated_at: 1_765_000_020_000,
};

const SAMPLE_REGISTRY_INDEX: PluginRegistryIndexV1 = {
  registry_version: 1,
  registry_name: "Lumi Official Verified Registry",
  sequence: 17,
  issued_at: 1_765_000_000_000,
  expires_at: 1_900_000_000_000,
  plugins: [
    {
      id: "lumi.wasm-timeline",
      name: "WASM 时间线面板",
      version: "2.0.1",
      description: "基于已读围栏生成无剧透时间线。",
      runtime: "wasm32",
      package_url: "https://plugins.example.com/pkgs/timeline-2.0.1.json",
      manifest_sha256: "5".repeat(64),
      entry_sha256: "6".repeat(64),
      publisher_key_id: "pub.lumi.official-2026",
      min_core_version: 1,
    },
  ],
  signature: {
    alg: "ed25519",
    publisher_key_id: "pub.lumi.official-2026",
    pubkey_hex: "1".repeat(64),
    signature_hex: "7".repeat(128),
    signed_at: 1_765_000_000_000,
  },
};

const WORKSPACE_FIXTURE: WorkspaceSnapshot = {
  head_seq: 20,
  sources: [
    {
      id: "src_1",
      kind: "rss",
      title: "Systems Engineering Weekly",
      site_url: "https://systems.example",
      feed_url: "https://systems.example/feed.xml",
      etag: null,
      last_modified: null,
      backoff_until: null,
      fetch_status: null,
      created_at: 100,
      updated_at: 100,
    },
  ],
  subscriptions: [
    {
      id: "sub_1",
      source_id: "src_1",
      folder: "Tech",
      title_override: null,
      view_mode: "article",
      is_muted: false,
      is_paused: false,
      sort_order: 1,
      created_at: 100,
      updated_at: 100,
    },
  ],
  documents: [
    {
      id: "doc_m5",
      source_id: "src_1",
      kind: "stream_item",
      canonical_url: "https://systems.example/wasm-sandbox",
      title: "Capability-Based WASM Sandboxing",
      author: "Ada",
      summary: "Zero-privilege fuel-metered plugins.",
      content_html: "<p>First sentence. Second sentence.</p>",
      plain_text: "First sentence. Second sentence.",
      has_extracted_content: false,
      published_at: 2000,
      created_at: 2000,
      state: {
        document_id: "doc_m5",
        is_read: false,
        is_starred: false,
        read_later_at: null,
        progress_observed_at: null,
        cursor: null,
      },
      coordinates: {
        chapter_index: 0,
        block_offsets: [0],
        sentence_offsets: [0, 16],
      },
    },
  ],
  annotations: [],
  library_metas: [],
};

function createBaseTransport(overrides: Partial<LumiTransport> = {}): LumiTransport {
  return {
    kind: "http",
    bootstrap: vi.fn().mockResolvedValue({
      version: "3.0.0",
      protocol_version: 1,
      habitat: "server",
      needs_setup: false,
      allow_public_registration: false,
      current_user: { id: "u_admin", username: "admin", role: "admin", created_at: 0 },
    }),
    setupInitialAdmin: vi.fn(),
    login: vi.fn(),
    activateInvite: vi.fn(),
    registerPublic: vi.fn(),
    logout: vi.fn().mockResolvedValue(undefined),
    getWorkspace: vi.fn().mockResolvedValue(WORKSPACE_FIXTURE),
    commitEvents: vi.fn().mockResolvedValue({ head_seq: 21, applied_events: [] }),
    subscribeSource: vi.fn(),
    refreshSources: vi.fn(),
    extractDocument: vi.fn(),
    importOpml: vi.fn(),
    exportOpml: vi.fn(),
    getSyncStatus: vi.fn().mockResolvedValue({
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
    }),
    configureSync: vi.fn(),
    triggerSync: vi.fn(),
    search: vi.fn().mockResolvedValue([]),
    rebuildProjections: vi.fn(),
    listUsers: vi.fn().mockResolvedValue([]),
    listInvites: vi.fn().mockResolvedValue([]),
    createInvite: vi.fn(),
    setRegistrationPolicy: vi.fn().mockResolvedValue(false),
    ...overrides,
  };
}

describe("M5 HTTP & Tauri transport wiring", () => {
  it("routes all M5 HttpTransport methods to exact /api/v1 endpoints", async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    const jsonRes = (data: unknown) =>
      ({
        ok: true,
        status: 200,
        json: () => Promise.resolve(data),
      }) as Response;

    const http = new HttpTransport();

    fetchMock.mockResolvedValueOnce(jsonRes([SAMPLE_TRUST_ROOT]));
    await expect(http.listPluginTrustRoots()).resolves.toEqual([SAMPLE_TRUST_ROOT]);
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/plugins/trust-roots",
      expect.objectContaining({ credentials: "same-origin" }),
    );

    fetchMock.mockResolvedValueOnce(jsonRes(SAMPLE_TRUST_ROOT));
    await http.addPluginTrustRoot({
      key_id: "k1",
      label: "Pub",
      pubkey_hex: "1".repeat(64),
    });
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/plugins/trust-roots",
      expect.objectContaining({ method: "POST" }),
    );

    fetchMock.mockResolvedValueOnce(jsonRes({ ...SAMPLE_TRUST_ROOT, revoked_at: 123 }));
    await http.revokePluginTrustRoot("pub/key");
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/plugins/trust-roots/pub%2Fkey",
      expect.objectContaining({ method: "DELETE" }),
    );

    fetchMock.mockResolvedValueOnce(jsonRes(SAMPLE_REGISTRY_INDEX));
    await http.fetchPluginRegistry({ registry_url: "https://plugins.example.com/reg.json" });
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/plugins/registry/fetch",
      expect.objectContaining({ method: "POST" }),
    );

    const pkg: PluginPackageV1 = {
      package_version: 1,
      manifest_raw_json: "{}",
      manifest_sha256: "4".repeat(64),
    };
    fetchMock.mockResolvedValueOnce(jsonRes(SAMPLE_WASM_PLUGIN));
    await http.installPluginPackage({ package: pkg });
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/plugins/package",
      expect.objectContaining({ method: "POST" }),
    );

    fetchMock.mockResolvedValueOnce(jsonRes(SAMPLE_WASM_PLUGIN));
    await http.installPluginFromRegistry({
      registry_url: "https://plugins.example.com/reg.json",
      plugin_id: "lumi.wasm-timeline",
    });
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/plugins/registry/install",
      expect.objectContaining({ method: "POST" }),
    );

    fetchMock.mockResolvedValueOnce(jsonRes(true));
    await expect(
      http.putPluginSecret("lumi/plug", { secret_key: "api", secret_value: "s3cr3t" }),
    ).resolves.toBe(true);
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/plugins/lumi%2Fplug/secrets",
      expect.objectContaining({ method: "POST" }),
    );

    fetchMock.mockResolvedValueOnce(jsonRes([]));
    await expect(http.listMcpTokens()).resolves.toEqual([]);
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/auth/mcp-tokens",
      expect.objectContaining({ credentials: "same-origin" }),
    );

    fetchMock.mockResolvedValueOnce(jsonRes({ token: {}, plaintext_token: "lumi_mcp_abc" }));
    await http.createMcpToken({
      label: "Claude",
      scope: "read_fenced_only",
      expires_in_days: 90,
    });
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/auth/mcp-tokens",
      expect.objectContaining({ method: "POST" }),
    );

    fetchMock.mockResolvedValueOnce(jsonRes(true));
    await expect(http.revokeMcpToken("tok/1")).resolves.toBe(true);
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/auth/mcp-tokens/tok%2F1",
      expect.objectContaining({ method: "DELETE" }),
    );

    fetchMock.mockResolvedValueOnce(jsonRes(3));
    await expect(http.revokeAllMcpTokens()).resolves.toBe(3);
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/auth/mcp-tokens/revoke-all",
      expect.objectContaining({ method: "POST" }),
    );

    fetchMock.mockResolvedValueOnce({
      ok: true,
      status: 200,
      text: () => Promise.resolve("# LumiRSS MCP Skill"),
    } as Response);
    await expect(http.getMcpSkillMarkdown()).resolves.toBe("# LumiRSS MCP Skill");
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/mcp/skill",
      expect.objectContaining({ credentials: "same-origin" }),
    );

    fetchMock.mockResolvedValueOnce(jsonRes(SAMPLE_BACKUP_REPORT));
    await expect(http.runBackupSelfCheck()).resolves.toEqual(SAMPLE_BACKUP_REPORT);
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/maintenance/backup-selfcheck",
      expect.objectContaining({ method: "POST" }),
    );
  });

  it("invokes exact Tauri IPC commands for all M5 DesktopLocal methods", async () => {
    const invokeMock = vi.mocked(invoke);
    const tauri = new TauriIpcTransport();

    invokeMock.mockResolvedValueOnce([SAMPLE_TRUST_ROOT]);
    await tauri.listPluginTrustRoots();
    expect(invokeMock).toHaveBeenLastCalledWith("lumi_list_plugin_trust_roots");

    const addReq = { key_id: "k1", label: "Pub", pubkey_hex: "1".repeat(64) };
    invokeMock.mockResolvedValueOnce(SAMPLE_TRUST_ROOT);
    await tauri.addPluginTrustRoot(addReq);
    expect(invokeMock).toHaveBeenLastCalledWith("lumi_add_plugin_trust_root", { req: addReq });

    invokeMock.mockResolvedValueOnce(SAMPLE_TRUST_ROOT);
    await tauri.revokePluginTrustRoot("k1");
    expect(invokeMock).toHaveBeenLastCalledWith("lumi_revoke_plugin_trust_root", { keyId: "k1" });

    const regReq = { registry_url: "https://plugins.example.com/reg.json" };
    invokeMock.mockResolvedValueOnce(SAMPLE_REGISTRY_INDEX);
    await tauri.fetchPluginRegistry(regReq);
    expect(invokeMock).toHaveBeenLastCalledWith("lumi_fetch_plugin_registry", { req: regReq });

    const pkgReq = {
      package: { package_version: 1, manifest_raw_json: "{}", manifest_sha256: "4".repeat(64) },
    };
    invokeMock.mockResolvedValueOnce(SAMPLE_WASM_PLUGIN);
    await tauri.installPluginPackage(pkgReq);
    expect(invokeMock).toHaveBeenLastCalledWith("lumi_install_plugin_package", { req: pkgReq });

    const regInstallReq = {
      registry_url: "https://plugins.example.com/reg.json",
      plugin_id: "lumi.wasm-timeline",
    };
    invokeMock.mockResolvedValueOnce(SAMPLE_WASM_PLUGIN);
    await tauri.installPluginFromRegistry(regInstallReq);
    expect(invokeMock).toHaveBeenLastCalledWith("lumi_install_plugin_from_registry", {
      req: regInstallReq,
    });

    const secReq = { secret_key: "token", secret_value: "val" };
    invokeMock.mockResolvedValueOnce(true);
    await tauri.putPluginSecret("lumi.wasm-glossary", secReq);
    expect(invokeMock).toHaveBeenLastCalledWith("lumi_put_plugin_secret", {
      pluginId: "lumi.wasm-glossary",
      req: secReq,
    });

    invokeMock.mockResolvedValueOnce("# SKILL");
    await expect(tauri.getMcpSkillMarkdown()).resolves.toBe("# SKILL");
    expect(invokeMock).toHaveBeenLastCalledWith("lumi_get_mcp_skill", {});

    invokeMock.mockResolvedValueOnce(SAMPLE_BACKUP_REPORT);
    await tauri.runBackupSelfCheck();
    expect(invokeMock).toHaveBeenLastCalledWith("lumi_backup_selfcheck", {});

    invokeMock.mockResolvedValueOnce(SAMPLE_BACKUP_MANIFEST);
    await tauri.createLocalBackup("snap-1");
    expect(invokeMock).toHaveBeenLastCalledWith("lumi_create_local_backup", {
      backupName: "snap-1",
    });

    invokeMock.mockResolvedValueOnce(SAMPLE_BACKUP_REPORT);
    await tauri.verifyLocalBackup("snap-1");
    expect(invokeMock).toHaveBeenLastCalledWith("lumi_verify_local_backup", {
      backupName: "snap-1",
    });

    await expect(tauri.listMcpTokens()).resolves.toEqual([]);
  });
});

describe("McpSettingsModal", () => {
  it("mints read_fenced_only and read_and_propose PATs, displays one-time plaintext token, revokes PATs, loads SKILL.md, and runs backup self-check", async () => {
    const futureMs = Date.now() + 30 * 86_400_000;
    const existingTokens: McpTokenSummary[] = [
      {
        id: "tok_existing",
        user_id: "u_admin",
        label: "Existing Reader",
        token_prefix: "lumi_mcp_a1b2c3d4",
        scope: "read_fenced_only",
        created_at: Date.now() - 3_600_000,
        expires_at: futureMs,
        last_used_at: Date.now() - 60_000,
        revoked_at: null,
      },
    ];

    let tokenStore = [...existingTokens];
    const createMcpToken = vi.fn().mockImplementation((req) => {
      const id = `tok_${tokenStore.length + 1}`;
      const plaintext = `lumi_mcp_${"f".repeat(48)}`;
      const created: CreateMcpTokenResponse = {
        token: {
          id,
          user_id: "u_admin",
          label: req.label,
          token_prefix: plaintext.slice(0, 17),
          scope: req.scope,
          created_at: Date.now(),
          expires_at: futureMs,
          last_used_at: null,
          revoked_at: null,
        },
        plaintext_token: plaintext,
      };
      tokenStore = [created.token, ...tokenStore];
      return Promise.resolve(created);
    });
    const revokeMcpToken = vi.fn().mockImplementation((id: string) => {
      tokenStore = tokenStore.map((t) => (t.id === id ? { ...t, revoked_at: Date.now() } : t));
      return Promise.resolve(true);
    });
    const revokeAllMcpTokens = vi.fn().mockImplementation(() => {
      const count = tokenStore.filter((t) => t.revoked_at === null).length;
      tokenStore = tokenStore.map((t) => ({ ...t, revoked_at: t.revoked_at ?? Date.now() }));
      return Promise.resolve(count);
    });
    const getMcpSkillMarkdown = vi
      .fn()
      .mockResolvedValue("# LumiRSS Spoiler-Fenced MCP Skill\nUse lumi_get_fenced_context.");
    const runBackupSelfCheck = vi.fn().mockResolvedValue(SAMPLE_BACKUP_REPORT);

    const transport = createBaseTransport({
      listMcpTokens: vi.fn().mockImplementation(() => Promise.resolve([...tokenStore])),
      createMcpToken,
      revokeMcpToken,
      revokeAllMcpTokens,
      getMcpSkillMarkdown,
      runBackupSelfCheck,
    });

    renderWithQuery(
      <McpSettingsModal
        open={true}
        onOpenChange={vi.fn()}
        transport={transport}
        habitat="server"
        serverOrigin="https://lumi.example.com"
      />,
    );

    expect(await screen.findByText("Existing Reader")).toBeInTheDocument();
    expect(screen.getByText("ReadFencedOnly")).toBeInTheDocument();

    // Mint read_fenced_only PAT
    fireEvent.change(screen.getByLabelText("令牌标签"), { target: { value: "Claude ReadOnly" } });
    fireEvent.change(screen.getByLabelText("有效期（天，1–365）"), { target: { value: "30" } });
    fireEvent.click(screen.getByRole("button", { name: "签发 MCP 令牌" }));

    await waitFor(() => {
      expect(createMcpToken).toHaveBeenCalledWith({
        label: "Claude ReadOnly",
        scope: "read_fenced_only",
        expires_in_days: 30,
      });
    });

    const tokenEl = await screen.findByTestId("mcp-plaintext-token");
    expect(tokenEl).toHaveTextContent(`lumi_mcp_${"f".repeat(48)}`);
    expect(screen.getByLabelText("带新令牌的 HTTP MCP 配置")).toHaveTextContent(
      "https://lumi.example.com/api/v1/mcp",
    );

    // Mint read_and_propose PAT
    fireEvent.change(screen.getByLabelText("令牌标签"), { target: { value: "Cursor Propose" } });
    fireEvent.change(screen.getByLabelText("MCP 权限范围"), {
      target: { value: "read_and_propose" },
    });
    fireEvent.click(screen.getByRole("button", { name: "签发 MCP 令牌" }));

    await waitFor(() => {
      expect(createMcpToken).toHaveBeenCalledWith({
        label: "Cursor Propose",
        scope: "read_and_propose",
        expires_in_days: 30,
      });
    });

    // Revoke single token
    const revokeBtns = await screen.findAllByRole("button", { name: "吊销" });
    fireEvent.click(revokeBtns[0]!);
    await waitFor(() => {
      expect(revokeMcpToken).toHaveBeenCalledTimes(1);
    });

    // Revoke all remaining tokens
    fireEvent.click(screen.getByRole("button", { name: "吊销全部令牌" }));
    await waitFor(() => {
      expect(revokeAllMcpTokens).toHaveBeenCalledTimes(1);
    });

    // Load SKILL.md
    fireEvent.click(screen.getByRole("tab", { name: "SKILL.md 指南" }));
    const skillPreview = await screen.findByLabelText("MCP SKILL.md 预览");
    expect(skillPreview).toHaveTextContent("LumiRSS Spoiler-Fenced MCP Skill");

    // Run backup self-check
    fireEvent.click(screen.getByRole("tab", { name: "在线热备份自检" }));
    fireEvent.click(screen.getByRole("button", { name: "运行热备份自检" }));
    const report = await screen.findByLabelText("热备份校验报告");
    expect(report).toHaveTextContent("OK · 通过");
    expect(report).toHaveTextContent("#88");
    expect(report).toHaveTextContent("42 ms");
  });

  it("shows stdio CLI snippet and local hot backup controls on desktop_local habitat", async () => {
    const createLocalBackup = vi.fn().mockResolvedValue(SAMPLE_BACKUP_MANIFEST);
    const verifyLocalBackup = vi.fn().mockResolvedValue(SAMPLE_BACKUP_REPORT);
    const transport = createBaseTransport({
      kind: "tauri",
      createLocalBackup,
      verifyLocalBackup,
      runBackupSelfCheck: vi.fn().mockResolvedValue(SAMPLE_BACKUP_REPORT),
      getMcpSkillMarkdown: vi.fn().mockResolvedValue("# Desktop Skill"),
    });

    renderWithQuery(
      <McpSettingsModal
        open={true}
        onOpenChange={vi.fn()}
        transport={transport}
        habitat="desktop_local"
      />,
    );

    expect(screen.queryByRole("tab", { name: /MCP 访问令牌/ })).toBeNull();
    expect(screen.getByLabelText("lumi mcp serve 命令")).toHaveTextContent(
      "lumi mcp serve --db /path/to/lumi.sqlite --read-only",
    );

    fireEvent.click(screen.getByRole("tab", { name: "在线热备份自检" }));
    fireEvent.change(screen.getByLabelText("备份目录名称"), {
      target: { value: "my-snap-2026" },
    });
    fireEvent.click(screen.getByRole("button", { name: "创建本地热备份" }));
    await waitFor(() => {
      expect(createLocalBackup).toHaveBeenCalledWith("my-snap-2026");
    });
    fireEvent.click(screen.getByRole("button", { name: "校验本地备份" }));
    await waitFor(() => {
      expect(verifyLocalBackup).toHaveBeenCalledWith("my-snap-2026");
    });
  });
});

describe("PluginSandboxModal M5 signed WASM, secrets, registry & trust roots", () => {
  it("renders WASM32/signature badges, saves scoped secret, displays fuel_consumed, installs signed package, browses registry, and manages trust roots", async () => {
    let roots: PluginTrustRoot[] = [SAMPLE_TRUST_ROOT];
    const putPluginSecret = vi.fn().mockResolvedValue(true);
    const evaluatePlugin = vi.fn().mockResolvedValue({
      plugin_id: "lumi.wasm-glossary",
      contribution_id: "glossary-panel",
      rendered_output: "Extracted 3 fenced terms.",
      manifest: SAMPLE_MANIFEST,
      fuel_consumed: 148_920,
      runtime: "wasm32" as const,
    });
    const installPluginPackage = vi.fn().mockResolvedValue(SAMPLE_WASM_PLUGIN);
    const fetchPluginRegistry = vi.fn().mockResolvedValue(SAMPLE_REGISTRY_INDEX);
    const installPluginFromRegistry = vi.fn().mockResolvedValue({
      ...SAMPLE_WASM_PLUGIN,
      plugin_id: "lumi.wasm-timeline",
      manifest: {
        ...SAMPLE_WASM_PLUGIN.manifest,
        id: "lumi.wasm-timeline",
        name: "WASM 时间线面板",
        version: "2.0.1",
      },
    });
    const addPluginTrustRoot = vi.fn().mockImplementation((req) => {
      const added: PluginTrustRoot = {
        key_id: req.key_id,
        label: req.label,
        pubkey_hex: req.pubkey_hex,
        fingerprint_sha256: "9".repeat(64),
        added_at: Date.now(),
        revoked_at: null,
      };
      roots = [...roots, added];
      return Promise.resolve(added);
    });
    const revokePluginTrustRoot = vi.fn().mockImplementation((keyId: string) => {
      const updated: PluginTrustRoot = {
        ...SAMPLE_TRUST_ROOT,
        key_id: keyId,
        revoked_at: Date.now(),
      };
      roots = roots.map((r) => (r.key_id === keyId ? updated : r));
      return Promise.resolve(updated);
    });

    const transport = createBaseTransport({
      listPlugins: vi.fn().mockResolvedValue([SAMPLE_WASM_PLUGIN]),
      putPluginSecret,
      evaluatePlugin,
      installPluginPackage,
      fetchPluginRegistry,
      installPluginFromRegistry,
      listPluginTrustRoots: vi.fn().mockImplementation(() => Promise.resolve([...roots])),
      addPluginTrustRoot,
      revokePluginTrustRoot,
    });

    renderWithQuery(
      <PluginSandboxModal
        open={true}
        onOpenChange={vi.fn()}
        transport={transport}
        activeDocumentId="doc_m5"
        habitat="server"
        userRole="admin"
      />,
    );

    // Installed signed WASM badges & zero Allow-All invariant
    expect((await screen.findAllByText("WASM32")).length).toBeGreaterThan(0);
    expect(screen.getByText("已验签 (Ed25519)")).toBeInTheDocument();
    expect(screen.getByText("key: pub.lumi.official-2026")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /allow all|全部允许|全选/i })).toBeNull();

    // Scoped plugin secret storage
    fireEvent.click(screen.getByRole("button", { name: "glossary_api_key" }));
    fireEvent.change(screen.getByLabelText("密钥值 (secret_value)"), {
      target: { value: "top-secret-value" },
    });
    fireEvent.click(screen.getByRole("button", { name: "保存插件密钥" }));
    await waitFor(() => {
      expect(putPluginSecret).toHaveBeenCalledWith("lumi.wasm-glossary", {
        secret_key: "glossary_api_key",
        secret_value: "top-secret-value",
      });
    });
    expect(screen.getByLabelText("密钥值 (secret_value)")).toHaveValue("");

    // Evaluate WASM plugin and verify fuel_consumed badge
    fireEvent.change(screen.getByLabelText("Fuel 上限（可选）"), { target: { value: "1000000" } });
    fireEvent.click(screen.getByRole("button", { name: "在沙箱中运行贡献" }));
    expect(await screen.findByText("Extracted 3 fenced terms.")).toBeInTheDocument();
    expect(screen.getByText("fuel_consumed: 148,920")).toBeInTheDocument();

    // Install signed PluginPackageV1 JSON
    fireEvent.click(screen.getByRole("tab", { name: "安装签名包 / 清单" }));
    const samplePkg: PluginPackageV1 = {
      package_version: 1,
      manifest_raw_json: JSON.stringify(SAMPLE_WASM_PLUGIN.manifest),
      manifest_sha256: "4".repeat(64),
      wasm_base64: "AGFzbQEAAAA=",
      signature: SAMPLE_REGISTRY_INDEX.signature,
    };
    fireEvent.change(screen.getByLabelText("PluginPackageV1 JSON"), {
      target: { value: JSON.stringify(samplePkg) },
    });
    fireEvent.click(screen.getByRole("button", { name: "验签并安装签名包" }));
    await waitFor(() => {
      expect(installPluginPackage).toHaveBeenCalledWith({
        package: samplePkg,
        allow_unsigned_dev: false,
        allow_downgrade: false,
        allow_publisher_change: false,
      });
    });

    // Fetch & install from verified HTTPS registry
    fireEvent.click(screen.getByRole("tab", { name: "签名仓库 (Registry)" }));
    fireEvent.change(screen.getByLabelText("签名仓库 HTTPS URL"), {
      target: { value: "https://plugins.example.com/registry-v1.json" },
    });
    fireEvent.click(screen.getByRole("button", { name: "拉取并验签仓库索引" }));
    expect(await screen.findByText("Lumi Official Verified Registry")).toBeInTheDocument();
    expect(screen.getByText("序列号 #17")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "从仓库安装" }));
    await waitFor(() => {
      expect(installPluginFromRegistry).toHaveBeenCalledWith({
        registry_url: "https://plugins.example.com/registry-v1.json",
        plugin_id: "lumi.wasm-timeline",
        allow_downgrade: false,
        allow_publisher_change: false,
      });
    });

    // Publisher Trust Roots: list, add & permanent tombstone revoke
    fireEvent.click(screen.getByRole("tab", { name: "发布者信任根" }));
    expect(await screen.findByText("LumiRSS Official")).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("Key ID"), { target: { value: "pub.community.1" } });
    fireEvent.change(screen.getByLabelText("发布者标签"), { target: { value: "Community Key" } });
    fireEvent.change(screen.getByLabelText("Ed25519 公钥 (64 位 Hex)"), {
      target: { value: "a".repeat(64) },
    });
    fireEvent.click(screen.getByRole("button", { name: "添加信任根" }));
    await waitFor(() => {
      expect(addPluginTrustRoot).toHaveBeenCalledWith({
        key_id: "pub.community.1",
        label: "Community Key",
        pubkey_hex: "a".repeat(64),
      });
    });

    const revokeButtons = await screen.findAllByRole("button", { name: "永久吊销" });
    fireEvent.click(revokeButtons[0]!);
    await waitFor(() => {
      expect(revokePluginTrustRoot).toHaveBeenCalledWith("pub.lumi.official-2026");
    });
    expect(await screen.findByText("已永久吊销 (墓碑)")).toBeInTheDocument();
  });

  it("hides trust-root mutation controls for non-admin server members", async () => {
    const transport = createBaseTransport({
      listPlugins: vi.fn().mockResolvedValue([]),
      listPluginTrustRoots: vi.fn().mockResolvedValue([SAMPLE_TRUST_ROOT]),
      addPluginTrustRoot: vi.fn(),
      revokePluginTrustRoot: vi.fn(),
    });

    renderWithQuery(
      <PluginSandboxModal
        open={true}
        onOpenChange={vi.fn()}
        transport={transport}
        initialTab="trust_roots"
        habitat="server"
        userRole="member"
      />,
    );

    expect(await screen.findByText("LumiRSS Official")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "添加信任根" })).toBeNull();
    expect(screen.queryByRole("button", { name: "永久吊销" })).toBeNull();
  });
});

describe("KnowledgeSynthesisModal M5 attributed ProposedDomainCommand previews", () => {
  it("renders proposer_kind/proposer_id badges and structured previews for all 5 ProposedDomainCommand variants", async () => {
    const snapshot: KnowledgeGraphSnapshot = {
      entities: [
        {
          id: "ent_fence",
          entity_kind: "concept",
          canonical_name: "Spoiler Fence",
          name_norm: "spoiler fence",
          aliases: ["防剧透围栏"],
          description: "Original description",
          updated_hlc: 50,
        },
        {
          id: "ent_mcp",
          entity_kind: "concept",
          canonical_name: "MCP Server",
          name_norm: "mcp server",
          aliases: [],
          description: "Fenced JSON-RPC interface",
          updated_hlc: 60,
        },
      ],
      edges: [],
      notes: [],
      clusters: [],
      proposals: [
        {
          id: "p_ent",
          proposal_kind: "entity",
          payload_json: JSON.stringify({
            op: "propose_knowledge_entity",
            entity_kind: "concept",
            canonical_name: "Spoiler Fence",
            aliases: ["FencedStoreView"],
            description: "Updated strict boundary",
            base_updated_hlc: 50,
          }),
          fence_fingerprint: "fp_111111111111",
          scan_scope: "partial",
          state: "needs_confirmation",
          proposer_kind: "mcp",
          proposer_id: "tok_claude_99",
          created_at: 1000,
          updated_at: 1000,
        },
        {
          id: "p_edge",
          proposal_kind: "edge",
          payload_json: JSON.stringify({
            op: "propose_knowledge_edge",
            relation: "derived_from",
            from_entity_id: "ent_mcp",
            to_entity_id: "ent_fence",
            strength_milli: 880,
            evidence: [SAMPLE_ANCHOR],
            base_updated_hlc: null,
          }),
          fence_fingerprint: "fp_222222222222",
          scan_scope: "partial",
          state: "needs_confirmation",
          proposer_kind: "plugin",
          proposer_id: "lumi.wasm-glossary",
          created_at: 1001,
          updated_at: 1001,
        },
        {
          id: "p_note",
          proposal_kind: "note",
          payload_json: JSON.stringify({
            title: "MCP Envelope Note",
            summary_md: "Short summary from external agent",
            citations: [],
            command: {
              op: "propose_synthesis_note",
              title: "Architecture Digest",
              note_kind: "thesis_card",
              markdown: "Zero privilege by default.",
              entity_ids: ["ent_fence"],
              anchors: [],
            },
          }),
          fence_fingerprint: "fp_333333333333",
          scan_scope: "full",
          state: "needs_confirmation",
          proposer_kind: "mcp",
          proposer_id: "stdio-local",
          created_at: 1002,
          updated_at: 1002,
        },
        {
          id: "p_ann",
          proposal_kind: "annotation",
          payload_json: JSON.stringify({
            op: "propose_annotation",
            document_id: "doc_m5",
            chapter_index: 0,
            start_block: 1,
            start_sentence: 2,
            end_block: 1,
            end_sentence: 2,
            quote_text: "Every capability must be explicitly granted.",
            note_text: "Key security invariant",
            color: "amber",
            revision_id: "rev_m5_1",
          }),
          fence_fingerprint: "fp_444444444444",
          scan_scope: "partial",
          state: "needs_confirmation",
          proposer_kind: "plugin",
          proposer_id: "lumi.annotator",
          created_at: 1003,
          updated_at: 1003,
        },
        {
          id: "p_vocab",
          proposal_kind: "vocab_card",
          payload_json: JSON.stringify({
            op: "propose_vocab_card",
            word: "idempotent",
            normalized_lemma: "idempotent",
            phonetic: "/ˌaɪ.dɛmˈpoʊ.tənt/",
            definition: "Unchanged by repeated application.",
            translation: "幂等的",
            document_id: "doc_m5",
            chapter_index: 0,
            block_index: 0,
            sentence_index: 1,
            context_sentence: "Projection replay is strictly idempotent.",
            source_title: "Systems Engineering Weekly",
          }),
          fence_fingerprint: "fp_555555555555",
          scan_scope: "partial",
          state: "needs_confirmation",
          proposer_kind: "synthesis",
          proposer_id: "lumi-synthesis",
          created_at: 1004,
          updated_at: 1004,
        },
      ],
      head_seq: 20,
    };

    const confirmAgentProposal = vi
      .fn()
      .mockResolvedValue({ head_seq: 21, applied_events: [] });
    const transport = createBaseTransport({
      getKnowledgeGraph: vi.fn().mockResolvedValue(snapshot),
      confirmAgentProposal,
      discardAgentProposal: vi.fn().mockResolvedValue(true),
    });

    renderWithQuery(
      <KnowledgeSynthesisModal
        open={true}
        onOpenChange={vi.fn()}
        transport={transport}
        activeDocumentId="doc_m5"
        onJumpToCitation={vi.fn()}
      />,
    );

    expect(await screen.findByText("ProposeKnowledgeEntity")).toBeInTheDocument();
    expect(screen.getByText("tok_claude_99")).toBeInTheDocument();
    expect(screen.getByText(/对比已有实体/)).toBeInTheDocument();
    expect(screen.getByText("ProposeKnowledgeEdge")).toBeInTheDocument();
    expect(screen.getByText("lumi.wasm-glossary")).toBeInTheDocument();
    expect(screen.getByText("ProposeSynthesisNote")).toBeInTheDocument();
    expect(screen.getByText("Architecture Digest")).toBeInTheDocument();
    expect(screen.getByText("ProposeAnnotation")).toBeInTheDocument();
    expect(screen.getByText("Key security invariant")).toBeInTheDocument();
    expect(screen.getByText("ProposeVocabCard")).toBeInTheDocument();
    expect(screen.getByText("服务端新签发 UUID · FSRS 初始态: New")).toBeInTheDocument();
    expect(screen.getByText("idempotent")).toBeInTheDocument();

    const confirmBtns = screen.getAllByRole("button", { name: "确认入库" });
    fireEvent.click(confirmBtns[0]!);
    await waitFor(() => {
      expect(confirmAgentProposal).toHaveBeenCalledWith("p_ent");
    });
  });
});

describe("Mobile / Touch pane switching & accessible fence/citation primitives", () => {
  it("switches mobile panes via bottom nav & reader back button without auto-marking read, and opens lazy ReadingAgentDrawer via 伴读", async () => {
    resetUi();
    const commitEvents = vi.fn().mockResolvedValue({ head_seq: 21, applied_events: [] });
    const transport = createBaseTransport({
      commitEvents,
      getFenceSettings: vi.fn().mockResolvedValue({
        strictness: "sentence",
        anchor_policy: "follow_cursor",
        pinned_chapter: null,
        pinned_block: null,
        pinned_sentence: null,
        updated_at: 1000,
      }),
      listAiProviders: vi.fn().mockResolvedValue([]),
      summarizeDocument: vi.fn().mockResolvedValue({
        document_id: "doc_m5",
        manifest: SAMPLE_MANIFEST,
        statements: [],
        provider_id: "local_deterministic",
        generated_at: 1000,
      }),
    });

    const { container } = renderWithQuery(<App transport={transport} />);
    await screen.findByRole("heading", { name: "Capability-Based WASM Sandboxing" });

    const shell = container.querySelector(".lumi-shell");
    expect(shell).toHaveAttribute("data-mobile-pane", "stream");

    const bottomNav = screen.getByRole("navigation", { name: "移动端主导航" });
    fireEvent.click(within(bottomNav).getByRole("button", { name: "切换至订阅" }));
    expect(shell).toHaveAttribute("data-mobile-pane", "feeds");

    // Clicking a filter returns mobile focus to stream
    fireEvent.click(screen.getByRole("button", { name: /未读筛选/ }));
    expect(shell).toHaveAttribute("data-mobile-pane", "stream");

    // Switch directly to reader and return via mobile reader header back button
    fireEvent.click(within(bottomNav).getByRole("button", { name: "切换至阅读" }));
    expect(shell).toHaveAttribute("data-mobile-pane", "reader");

    fireEvent.click(screen.getByRole("button", { name: "返回信息流列表" }));
    expect(shell).toHaveAttribute("data-mobile-pane", "stream");

    // Open ReadingAgentDrawer lazily from mobile bottom nav 伴读 button
    fireEvent.click(within(bottomNav).getByRole("button", { name: "打开伴读抽屉" }));
    expect(await screen.findByText("伴读伙伴 · 防剧透阅读助手")).toBeInTheDocument();

    // Navigation alone never mutates honest reading state
    expect(commitEvents).not.toHaveBeenCalled();
  });

  it("discloses SpoilerFenceBadge details on click/tap and CitationChip quote preview on focus without raw HTML injection", () => {
    render(
      <div>
        <SpoilerFenceBadge manifest={SAMPLE_MANIFEST} />
        <CitationChip
          anchor={{
            ...SAMPLE_ANCHOR,
            quote_prefix: "<script>alert(1)</script> Safe quote text.",
          }}
          onSelect={vi.fn()}
        />
      </div>,
    );

    const toggle = screen.getByRole("button", { name: "展开防剧透围栏详情" });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(toggle);
    expect(screen.getByRole("button", { name: "收起防剧透围栏详情" })).toHaveAttribute(
      "aria-expanded",
      "true",
    );
    expect(screen.getByText("fp_m5_deadbeef")).toBeInTheDocument();
    expect(screen.getByText("rev_m5_1")).toBeInTheDocument();

    const chip = screen.getByRole("button", { name: /\[doc_m5#0:1:2\]/ });
    expect(chip).toHaveClass("lumi-citation-chip");
    expect(chip).toHaveStyle({ minHeight: "36px", padding: "6px 12px" });
    fireEvent.focus(chip);
    const preview = screen.getByRole("note");
    expect(preview).toHaveTextContent("<script>alert(1)</script> Safe quote text.");
    expect(document.querySelector("script")).toBeNull();
    fireEvent.blur(chip);
    expect(screen.queryByRole("note")).toBeNull();
  });
});
