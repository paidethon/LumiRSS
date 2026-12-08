import React from "react";
import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  AgentAskResponse,
  AgentCardsResponse,
  AgentSummaryResponse,
  CitationAnchor,
  DailyDigestRecord,
  DocumentChapterView,
  DomainCommand,
  FenceManifest,
  FenceSettings,
  KnowledgeGraphSnapshot,
  LumiTransport,
  PluginCapabilityAuditEntry,
  PluginManifestV1,
  PluginRecord,
  SynthesisExportBundle,
  WorkspaceSnapshot,
} from "@lumi/contracts";
import { CitationChip, SpoilerFenceBadge } from "@lumi/ui";
import { invoke } from "@tauri-apps/api/core";
import { App } from "../App";
import { useUiStore } from "../store/ui-store";
import { HttpTransport } from "../transport/http";
import { TauriIpcTransport } from "../transport/tauri";
import { E2eeVaultModal } from "../views/E2eeVaultModal";
import { KnowledgeSynthesisModal } from "../views/KnowledgeSynthesisModal";
import { PluginSandboxModal } from "../views/PluginSandboxModal";
import { ReadingAgentDrawer } from "../views/ReadingAgentDrawer";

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
  });
}

const SAMPLE_MANIFEST: FenceManifest = {
  schema_version: 1,
  document_id: "doc_book",
  revision_id: "rev_book_42",
  anchor_state: "ready",
  strictness: "sentence",
  cursor_chapter: 1,
  cursor_block: 1,
  cursor_sentence: 2,
  cursor_char_limit: 420,
  visible_chapters: 2,
  total_chapters: 5,
  visible_chars: 1200,
  total_chars: 4000,
  dropped_cross_fence_spans: 3,
  footnote_chapters_included: [4],
  cursor_fingerprint: "fp_abc123",
};

const SAMPLE_ANCHOR: CitationAnchor = {
  document_id: "doc_book",
  revision_id: "rev_book_42",
  chapter_index: 1,
  block_index: 1,
  sentence_index: 2,
  char_start: 16,
  char_end: 42,
  quote_sha256: "a".repeat(64),
  quote_prefix: "The navigator locked the bulkhead before dawn.",
};

const SAMPLE_FENCE_SETTINGS: FenceSettings = {
  strictness: "sentence",
  anchor_policy: "follow_cursor",
  pinned_chapter: null,
  pinned_block: null,
  pinned_sentence: null,
  updated_at: 1_700_000_000,
};

const BOOK_SNAPSHOT: WorkspaceSnapshot = {
  head_seq: 12,
  sources: [],
  subscriptions: [],
  documents: [
    {
      id: "doc_book",
      source_id: null,
      kind: "library_item",
      canonical_url: null,
      title: "Orbital Mechanics",
      author: "Lin",
      summary: "Long-form science fiction reader test fixture.",
      content_html: "<p>第一句。第二句。</p><p>第三句。第四句。</p>",
      plain_text: "第一句。第二句。\n\n第三句。第四句。",
      has_extracted_content: false,
      published_at: 1000,
      created_at: 1000,
      state: {
        document_id: "doc_book",
        is_read: false,
        is_starred: false,
        read_later_at: null,
        progress_observed_at: 1000,
        cursor: {
          chapter_index: 0,
          block_index: 0,
          sentence_index: 0,
          scroll_ratio: 0,
          media_position_ms: null,
          revision_id: "rev_book_42",
        },
      },
      coordinates: {
        chapter_index: 0,
        block_offsets: [0, 10],
        sentence_offsets: [0, 4, 10, 14],
      },
      library_meta: {
        document_id: "doc_book",
        format: "epub",
        blob_sha256: null,
        blob_mime: "application/epub+zip",
        blob_bytes: 1024,
        total_chapters: 2,
        linear_chapters: 2,
        toc: [
          { title: "第一章 启程", chapter_index: 0, block_index: 0, level: 0, href: "ch0.xhtml" },
          { title: "第一章 第二节", chapter_index: 0, block_index: 1, level: 1, href: "ch0.xhtml#b1" },
          { title: "第二章 轨道", chapter_index: 1, block_index: 0, level: 0, href: "ch1.xhtml" },
        ],
        language: "zh",
        isbn: null,
        publisher: null,
        revision_id: "rev_book_42",
        updated_at: 1000,
      },
      chapters: [
        {
          chapter_index: 0,
          title: "第一章 启程",
          is_nonlinear: false,
          char_count: 18,
          block_count: 2,
          sentence_count: 4,
          content_sha256: "1".repeat(64),
        },
        {
          chapter_index: 1,
          title: "第二章 轨道",
          is_nonlinear: false,
          char_count: 48,
          block_count: 2,
          sentence_count: 4,
          content_sha256: "2".repeat(64),
        },
      ],
    },
  ],
  annotations: [],
  library_metas: [],
};

const CHAPTER_ONE_VIEW: DocumentChapterView = {
  document_id: "doc_book",
  chapter_index: 1,
  title: "第二章 轨道",
  content_html: "<p>Alpha one. Alpha two.</p><p>The navigator locked the bulkhead before dawn. Final check.</p>",
  plain_text: "Alpha one. Alpha two.\n\nThe navigator locked the bulkhead before dawn. Final check.",
  content_sha256: "2".repeat(64),
  is_nonlinear: false,
  source_href: "ch1.xhtml",
  coordinates: {
    chapter_index: 1,
    block_offsets: [0, 23],
    sentence_offsets: [0, 11, 23, 70],
  },
};

function createBaseTransport(overrides: Partial<LumiTransport> = {}): LumiTransport {
  return {
    kind: "tauri",
    bootstrap: vi.fn().mockResolvedValue({
      version: "3.0.0-alpha.0",
      protocol_version: 1,
      habitat: "desktop_local",
      needs_setup: false,
      allow_public_registration: false,
      current_user: { id: "local", username: "Local", role: "admin", created_at: 0 },
    }),
    setupInitialAdmin: vi.fn(),
    login: vi.fn(),
    activateInvite: vi.fn(),
    registerPublic: vi.fn(),
    logout: vi.fn().mockResolvedValue(undefined),
    getWorkspace: vi.fn().mockResolvedValue(BOOK_SNAPSHOT),
    getDocumentChapter: vi.fn().mockResolvedValue(CHAPTER_ONE_VIEW),
    commitEvents: vi.fn().mockResolvedValue({ head_seq: 13, applied_events: [] }),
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

describe("@lumi/ui SpoilerFenceBadge & CitationChip", () => {
  it("displays AnchorState, ceiling coordinate, visible/total chars, strictness pill, and footnote count", () => {
    render(<SpoilerFenceBadge manifest={SAMPLE_MANIFEST} />);
    const badge = screen.getByRole("status");
    expect(badge).toHaveAttribute("data-anchor-state", "ready");
    expect(badge).toHaveAttribute("data-fence-strictness", "sentence");
    expect(badge).toHaveTextContent("ready");
    expect(badge).toHaveTextContent("Sentence");
    expect(badge).toHaveTextContent("上限 1:1:2");
    expect(badge).toHaveTextContent("1,200 / 4,000 字 (30%)");
    expect(badge).toHaveTextContent("脚注 1");
    expect(badge).toHaveTextContent("已拦截 3 越界片段");
  });

  it("renders clickable [doc#c:b:s] CitationChip with quote_prefix tooltip and blocks out_of_fence clicks", () => {
    const onSelect = vi.fn();
    render(
      <div>
        <CitationChip anchor={SAMPLE_ANCHOR} state="verified" onSelect={onSelect} />
        <CitationChip
          anchor={{ ...SAMPLE_ANCHOR, sentence_index: 9, quote_prefix: "<img src=x onerror=alert(1)>" }}
          state="out_of_fence"
          onSelect={onSelect}
        />
      </div>,
    );

    const verifiedChip = screen.getByRole("button", { name: /\[doc_book#1:1:2\]/ });
    expect(verifiedChip).toHaveTextContent("[doc_book#1:1:2]");
    expect(verifiedChip).toHaveAttribute("title", expect.stringContaining(SAMPLE_ANCHOR.quote_prefix));
    fireEvent.click(verifiedChip);
    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(onSelect).toHaveBeenCalledWith(SAMPLE_ANCHOR);

    const blockedChip = screen.getByRole("button", { name: /\[doc_book#1:1:9\]/ });
    expect(blockedChip).toBeDisabled();
    expect(document.querySelector("img")).toBeNull();
  });
});

describe("ReadingAgentDrawer", () => {
  it("renders fenced summary, asks a question, and triggers citation jump without commitEvents", async () => {
    const commitEvents = vi.fn().mockResolvedValue({ head_seq: 13, applied_events: [] });
    const summaryRes: AgentSummaryResponse = {
      document_id: "doc_book",
      manifest: SAMPLE_MANIFEST,
      statements: [
        {
          text: "领航员在黎明前封锁了舱壁。",
          anchors: [SAMPLE_ANCHOR],
          state: "verified",
        },
      ],
      provider_id: "local_deterministic",
      generated_at: 1_700_000_010,
    };
    const cardsRes: AgentCardsResponse = {
      document_id: "doc_book",
      manifest: SAMPLE_MANIFEST,
      cards: [
        {
          canonical_name: "领航员",
          entity_kind: "person",
          summary: "负责黎明前舱壁封锁检查。",
          mentions: 4,
          co_occurring_names: ["轨道站"],
          anchors: [SAMPLE_ANCHOR],
        },
      ],
      proposals_created: 1,
    };
    const askRes: AgentAskResponse = {
      thread: {
        id: "thr_1",
        document_id: "doc_book",
        title: "舱壁封锁原因",
        purpose: "spoiler_safe_chat",
        fence_fingerprint: "fp_abc123",
        provider_id: "local_deterministic",
        model_id: null,
        message_count: 2,
        created_at: 1_700_000_020,
        updated_at: 1_700_000_020,
      },
      answer: {
        id: "msg_a1",
        thread_id: "thr_1",
        role: "assistant",
        content: "依据已读片段，领航员在黎明前完成了舱壁封锁。",
        citations: [SAMPLE_ANCHOR],
        statements: [
          {
            text: "依据已读片段，领航员在黎明前完成了舱壁封锁。",
            anchors: [SAMPLE_ANCHOR],
            state: "verified",
          },
        ],
        created_at: 1_700_000_021,
      },
      manifest: { ...SAMPLE_MANIFEST, strictness: "block" },
      matched_spans: 2,
    };

    const transport = createBaseTransport({
      commitEvents,
      getFenceSettings: vi.fn().mockResolvedValue(SAMPLE_FENCE_SETTINGS),
      listAiProviders: vi.fn().mockResolvedValue([]),
      summarizeDocument: vi.fn().mockResolvedValue(summaryRes),
      getCharacterCards: vi.fn().mockResolvedValue(cardsRes),
      listAgentThreads: vi.fn().mockResolvedValue([]),
      askReadingAgent: vi.fn().mockResolvedValue(askRes),
    });

    const onJumpToCitation = vi.fn();

    renderWithQuery(
      <ReadingAgentDrawer
        open={true}
        onOpenChange={vi.fn()}
        transport={transport}
        documentId="doc_book"
        documentTitle="Orbital Mechanics"
        onJumpToCitation={onJumpToCitation}
      />,
    );

    expect(await screen.findByText("领航员在黎明前封锁了舱壁。")).toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveTextContent("上限 1:1:2");

    // Clicking summary citation chip jumps without mutating reading state
    fireEvent.click(screen.getByRole("button", { name: /\[doc_book#1:1:2\]/ }));
    expect(onJumpToCitation).toHaveBeenCalledWith(SAMPLE_ANCHOR);
    expect(commitEvents).not.toHaveBeenCalled();

    // Cards tab
    fireEvent.click(screen.getByRole("tab", { name: /人物\/概念卡/ }));
    expect(await screen.findByText("领航员")).toBeInTheDocument();

    // Ask tab
    fireEvent.click(screen.getByRole("tab", { name: /防剧透问答/ }));
    fireEvent.change(screen.getByLabelText("防剧透提问"), {
      target: { value: "领航员做了什么？" },
    });
    fireEvent.click(screen.getByRole("button", { name: "发送提问" }));

    expect(
      await screen.findByText("依据已读片段，领航员在黎明前完成了舱壁封锁。"),
    ).toBeInTheDocument();
    expect(transport.askReadingAgent).toHaveBeenCalledWith({
      document_id: "doc_book",
      thread_id: null,
      question: "领航员做了什么？",
      include_footnotes: false,
      provider_id: null,
      max_cursor: null,
    });
    expect(screen.getByRole("status")).toHaveTextContent("Block");
    expect(commitEvents).not.toHaveBeenCalled();
  });
});

describe("KnowledgeSynthesisModal", () => {
  it("confirms a pending proposal, views a Daily Digest, and triggers Obsidian export", async () => {
    const graphSnapshot: KnowledgeGraphSnapshot = {
      entities: [
        {
          id: "ent_1",
          entity_kind: "concept",
          canonical_name: "Spoiler Fence",
          name_norm: "spoiler fence",
          aliases: ["防剧透围栏"],
          description: "Cursor-gated retrieval boundary.",
          updated_hlc: 100,
        },
      ],
      edges: [],
      notes: [],
      clusters: [
        {
          cluster_id: "clu_1",
          label: "Core Safety",
          entity_ids: ["ent_1"],
          cohesion: 0.92,
          size: 1,
        },
      ],
      proposals: [
        {
          id: "prop_42",
          proposal_kind: "entity",
          payload_json: JSON.stringify({
            canonical_name: "Orbital Station",
            description: "Primary habitat in Chapter 1",
          }),
          fence_fingerprint: "fp_abc123",
          scan_scope: "partial",
          state: "needs_confirmation",
          proposer_kind: "synthesis",
          proposer_id: "lumi-synthesis",
          created_at: 1_700_000_000,
          updated_at: 1_700_000_000,
        },
      ],
      head_seq: 12,
    };

    const digestRecord: DailyDigestRecord = {
      id: "dig_2026_12_08",
      digest_date: "2026-12-08",
      title: "2026-12-08 每日阅读简报",
      markdown: "# 每日简报\n- 舱壁封锁",
      statements: [
        {
          text: "今日精读要点：舱壁在黎明前封锁。",
          anchors: [SAMPLE_ANCHOR],
          state: "verified",
        },
      ],
      unread_stream_count: 5,
      fenced_book_count: 1,
      due_vocab_count: 3,
      generated_at: 1_700_000_100,
    };

    const exportBundle: SynthesisExportBundle = {
      format: "obsidian_vault",
      files: [
        {
          rel_path: "Entities/Spoiler Fence.md",
          content: "---\nlumi_owned: true\n---\n# Spoiler Fence\n",
          content_sha256: "d".repeat(64),
          spoiler_risk: false,
        },
      ],
      entity_count: 1,
      note_count: 0,
      digest_count: 1,
      generated_at: 1_700_000_200,
    };

    const confirmAgentProposal = vi
      .fn()
      .mockResolvedValue({ head_seq: 15, applied_events: [] });
    const exportSynthesisBundle = vi.fn().mockResolvedValue(exportBundle);
    const downloadSynthesisZip = vi.fn().mockResolvedValue(new Uint8Array([80, 75, 3, 4]));
    const onJumpToCitation = vi.fn();
    const onOpenChange = vi.fn();

    const transport = createBaseTransport({
      getKnowledgeGraph: vi.fn().mockResolvedValue(graphSnapshot),
      confirmAgentProposal,
      discardAgentProposal: vi.fn().mockResolvedValue(true),
      listDailyDigests: vi.fn().mockResolvedValue([digestRecord]),
      generateDailyDigest: vi.fn().mockResolvedValue(digestRecord),
      exportSynthesisBundle,
      downloadSynthesisZip,
    });

    renderWithQuery(
      <KnowledgeSynthesisModal
        open={true}
        onOpenChange={onOpenChange}
        transport={transport}
        activeDocumentId="doc_book"
        onJumpToCitation={onJumpToCitation}
      />,
    );

    expect(await screen.findByText(/Orbital Station/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "确认入库" }));
    await waitFor(() => {
      expect(confirmAgentProposal).toHaveBeenCalledWith("prop_42");
    });

    // Daily Digests tab
    fireEvent.click(screen.getByRole("tab", { name: /每日简报/ }));
    expect(await screen.findByText("2026-12-08 每日阅读简报")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: /\[doc_book#1:1:2\]/ }));
    expect(onJumpToCitation).toHaveBeenCalledWith(SAMPLE_ANCHOR);
    expect(onOpenChange).toHaveBeenCalledWith(false);

    // Export tab
    fireEvent.click(screen.getByRole("tab", { name: /Obsidian \/ Markdown 导出/ }));
    fireEvent.click(screen.getByRole("button", { name: "预览 Markdown 导出包" }));
    expect(await screen.findByText("Entities/Spoiler Fence.md")).toBeInTheDocument();
    expect(exportSynthesisBundle).toHaveBeenCalledWith({
      format: "obsidian_vault",
      include_digests: true,
      overwrite_conflicts: false,
    });

    fireEvent.click(screen.getByRole("button", { name: "下载 Obsidian Vault (.zip)" }));
    await waitFor(() => {
      expect(downloadSynthesisZip).toHaveBeenCalledTimes(1);
    });
  });
});

describe("PluginSandboxModal", () => {
  it("defaults all capabilities to unchecked (zero-privilege, no Allow All), saves per-item grant, and renders audit log", async () => {
    const manifest: PluginManifestV1 = {
      schema_version: 1,
      id: "acme.recap",
      name: "Acme Recap",
      version: "1.0.0",
      runtime: "declarative",
      domains: ["reader"],
      capabilities: [
        {
          capability: { kind: "read_fenced_context", max_spans: 4 },
          rationale: "Read up to 4 spans strictly within the spoiler fence.",
        },
        {
          capability: { kind: "network_fetch_allowlisted", hosts: ["api.example.com"] },
          rationale: "Fetch glossary definitions from allowlisted host.",
        },
      ],
      contributions: [
        {
          kind: "reader_panel",
          id: "panel-1",
          title: "Summary Panel",
          max_spans: 4,
          template_body: "{{spans}}",
        },
      ],
      services: [],
      entry_sha256: null,
      min_core_version: 1,
    };

    const pluginRecord: PluginRecord = {
      plugin_id: "acme.recap",
      manifest,
      manifest_sha256: "e".repeat(64),
      enabled: false,
      granted_capabilities: [],
      signature_verified: false,
      installed_at: 1_700_000_000,
      updated_at: 1_700_000_000,
    };

    const auditEntries: PluginCapabilityAuditEntry[] = [
      {
        id: "aud_1",
        plugin_id: "acme.recap",
        capability: "network_fetch_allowlisted",
        decision: "deny",
        reason: "capability not granted",
        payload_sha256: "f".repeat(64),
        created_at: 1_700_000_050,
      },
    ];

    const grantPluginCapabilities = vi.fn().mockResolvedValue({
      ...pluginRecord,
      enabled: true,
      granted_capabilities: [{ kind: "read_fenced_context", max_spans: 4 }],
    });

    const transport = createBaseTransport({
      listPlugins: vi.fn().mockResolvedValue([pluginRecord]),
      grantPluginCapabilities,
      evaluatePlugin: vi.fn().mockResolvedValue({
        plugin_id: "acme.recap",
        contribution_id: "panel-1",
        rendered_output: "Rendered 2 fenced spans.",
        manifest: SAMPLE_MANIFEST,
      }),
      listPluginAudit: vi.fn().mockResolvedValue(auditEntries),
    });

    renderWithQuery(
      <PluginSandboxModal
        open={true}
        onOpenChange={vi.fn()}
        transport={transport}
        activeDocumentId="doc_book"
      />,
    );

    const fencedCheckbox = await screen.findByRole("checkbox", {
      name: /read_fenced_context/i,
    });
    const networkCheckbox = screen.getByRole("checkbox", {
      name: /network_fetch_allowlisted/i,
    });

    // Zero-privilege default: all unchecked, high-risk badge present, NO "Allow All" button
    expect(fencedCheckbox).not.toBeChecked();
    expect(networkCheckbox).not.toBeChecked();
    expect(screen.getByText("高风险能力")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /allow all|全部允许|全选/i })).toBeNull();

    // Grant only read_fenced_context and enable
    fireEvent.click(fencedCheckbox);
    fireEvent.click(screen.getByRole("checkbox", { name: /启用该插件/ }));
    fireEvent.click(screen.getByRole("button", { name: "保存逐项授权" }));

    await waitFor(() => {
      expect(grantPluginCapabilities).toHaveBeenCalledWith("acme.recap", {
        capabilities: [{ kind: "read_fenced_context", max_spans: 4 }],
        enabled: true,
        expires_in_days: null,
      });
    });

    // Evaluate declarative contribution
    fireEvent.click(screen.getByRole("button", { name: "在沙箱中运行贡献" }));
    expect(await screen.findByText("Rendered 2 fenced spans.")).toBeInTheDocument();

    // Audit log tab
    fireEvent.click(screen.getByRole("tab", { name: "能力审计日志" }));
    const table = await screen.findByRole("table", { name: /plugin_capability_audit/ });
    expect(within(table).getByText("network_fetch_allowlisted")).toBeInTheDocument();
    expect(within(table).getByText("deny")).toBeInTheDocument();
    expect(within(table).getByText("capability not granted")).toBeInTheDocument();
  });
});

describe("App.tsx Gate 1 Blocker A cursor revision_id, block sentence index & non-mutating citation jump", () => {
  it("stamps revision_id on book ReadingCursor updates and resolves chapter-global sentence_index on TOC block select", async () => {
    resetUi();
    const committed: DomainCommand[][] = [];
    const transport = createBaseTransport({
      commitEvents: vi.fn().mockImplementation((commands: DomainCommand[]) => {
        committed.push(commands);
        return Promise.resolve({ head_seq: 12 + committed.length, applied_events: [] });
      }),
    });

    renderWithQuery(<App transport={transport} />);
    expect(await screen.findByRole("heading", { name: "Orbital Mechanics" })).toBeInTheDocument();

    // Open TOC and jump to Chapter 0, block 1 -> sentence_offsets [0, 4, 10, 14], block_offsets [0, 10] => sentence_index = 2
    fireEvent.click(screen.getByRole("button", { name: "章节目录" }));
    fireEvent.click(screen.getByRole("button", { name: "第一章 第二节" }));

    await waitFor(() => {
      expect(committed.length).toBe(1);
    });
    expect(committed[0]?.[0]).toMatchObject({
      op: "set_document_state",
      document_id: "doc_book",
      is_read: null,
      cursor: {
        chapter_index: 0,
        block_index: 1,
        sentence_index: 2,
        revision_id: "rev_book_42",
      },
    });

    // Enter sentence focus mode (resets focus index to 0) and advance to sentence 1 -> revision_id stamped
    fireEvent.click(screen.getByRole("button", { name: "逐句专注模式" }));
    fireEvent.click(screen.getByRole("button", { name: "下一句 →" }));

    await waitFor(() => {
      expect(committed.length).toBe(2);
    });
    expect(committed[1]?.[0]).toMatchObject({
      op: "set_document_state",
      document_id: "doc_book",
      is_read: null,
      cursor: {
        chapter_index: 0,
        block_index: 0,
        sentence_index: 1,
        revision_id: "rev_book_42",
      },
    });
  });

  it("jumps reader via ReadingAgentDrawer CitationChip WITHOUT calling commitEvents or marking read", async () => {
    resetUi();
    const commitEvents = vi.fn().mockResolvedValue({ head_seq: 13, applied_events: [] });
    const transport = createBaseTransport({
      commitEvents,
      getFenceSettings: vi.fn().mockResolvedValue(SAMPLE_FENCE_SETTINGS),
      listAiProviders: vi.fn().mockResolvedValue([]),
      summarizeDocument: vi.fn().mockResolvedValue({
        document_id: "doc_book",
        manifest: SAMPLE_MANIFEST,
        statements: [
          {
            text: "封锁舱壁的原文证据。",
            anchors: [SAMPLE_ANCHOR],
            state: "verified",
          },
        ],
        provider_id: "local_deterministic",
        generated_at: 1_700_000_010,
      }),
    });

    renderWithQuery(<App transport={transport} />);
    expect(await screen.findByRole("heading", { name: "Orbital Mechanics" })).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "伴读伙伴" }));
    const chip = await screen.findByRole("button", { name: /\[doc_book#1:1:2\]/ });
    fireEvent.click(chip);

    const indicator = await screen.findByText(/已跳回原句语境：第 2 章 · 第 2 段 · 第 3 句/);
    const container = indicator.closest("[data-focused-chapter]");
    expect(container).toHaveAttribute("data-focused-chapter", "1");
    expect(container).toHaveAttribute("data-focused-block", "1");
    expect(container).toHaveAttribute("data-focused-sentence", "2");
    expect(commitEvents).not.toHaveBeenCalled();
  });
});

describe("M4 HTTP & Tauri transport parity and E2eeVaultModal cleanup", () => {
  it("routes M4 HTTP calls to exact endpoints and returns Uint8Array for export-zip", async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    const jsonRes = (data: unknown) =>
      ({
        ok: true,
        status: 200,
        json: () => Promise.resolve(data),
      }) as Response;

    const http = new HttpTransport();
    fetchMock.mockResolvedValueOnce(jsonRes(SAMPLE_FENCE_SETTINGS));
    await expect(http.getFenceSettings()).resolves.toEqual(SAMPLE_FENCE_SETTINGS);
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/agent/fence-settings",
      expect.objectContaining({ credentials: "same-origin" }),
    );

    fetchMock.mockResolvedValueOnce(jsonRes({ deleted: true }));
    await expect(http.deleteAiProvider("prov/1")).resolves.toBe(true);
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/ai/providers/prov%2F1",
      expect.objectContaining({ method: "DELETE" }),
    );

    const zipBytes = new Uint8Array([80, 75, 5, 6]);
    fetchMock.mockResolvedValueOnce({
      ok: true,
      status: 200,
      arrayBuffer: () => Promise.resolve(zipBytes.buffer),
    } as Response);
    await expect(http.downloadSynthesisZip()).resolves.toEqual(zipBytes);
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/synthesis/export-zip",
      expect.objectContaining({ method: "POST" }),
    );

    fetchMock.mockResolvedValueOnce(jsonRes([]));
    await http.listPluginAudit("acme.recap", 25);
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/v1/plugins/audit?plugin_id=acme.recap&limit=25",
      expect.objectContaining({ credentials: "same-origin" }),
    );
  });

  it("invokes matching Tauri commands including zip and directory synthesis export", async () => {
    const invokeMock = vi.mocked(invoke);
    const tauri = new TauriIpcTransport();

    invokeMock.mockResolvedValueOnce(SAMPLE_FENCE_SETTINGS);
    await tauri.getFenceSettings();
    expect(invokeMock).toHaveBeenLastCalledWith("lumi_get_fence_settings");

    invokeMock.mockResolvedValueOnce({ bytes_base64: btoa("PK") });
    const bytes = await tauri.downloadSynthesisZip();
    expect(Array.from(bytes)).toEqual([80, 75]);
    expect(invokeMock).toHaveBeenLastCalledWith("lumi_export_synthesis_zip", {
      req: { format: "obsidian_vault", include_digests: true, overwrite_conflicts: false },
    });

    invokeMock.mockResolvedValueOnce({
      root_path: "/vault",
      written_files: 2,
      skipped_unchanged: 0,
      preserved_user_sections: 1,
      conflicts: [],
    });
    await tauri.exportSynthesisDirectory("/vault");
    expect(invokeMock).toHaveBeenLastCalledWith("lumi_export_synthesis_directory", {
      rootPath: "/vault",
      req: { format: "markdown_dir", include_digests: true, overwrite_conflicts: false },
    });
  });

  it("renders only WebDAV and S3 endpoint placeholders in E2eeVaultModal", async () => {
    const transport = createBaseTransport({
      getE2eeStatus: vi.fn().mockResolvedValue({
        enabled: false,
        initialized: false,
        unlocked: false,
        backend: "memory",
        endpoint_url: null,
        bucket_or_root: null,
        region: null,
        allow_private_endpoint: false,
        vault_id: null,
        local_peer_id: null,
        wrap_generation: 0,
        has_credentials: false,
        last_pushed_local_seq: 0,
        peers_known: 0,
        blobs_synced: 0,
        last_synced_at: null,
        last_error: null,
      }),
      configureE2ee: vi.fn(),
    });

    renderWithQuery(
      <E2eeVaultModal open={true} onOpenChange={vi.fn()} transport={transport} />,
    );

    await waitFor(() => {
      expect(screen.queryByText("正在读取 E2EE 保险库状态…")).toBeNull();
    });

    const endpointInput = screen.getByLabelText("端点 URL");
    expect(endpointInput).toHaveAttribute("placeholder", "https://dav.example.com/dav");
    fireEvent.change(screen.getByLabelText("存储后端"), { target: { value: "s3" } });
    expect(endpointInput).toHaveAttribute("placeholder", "https://s3.amazonaws.com");
  });
});
