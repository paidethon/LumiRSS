import React from "react";
import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  ConfigureSyncRequest,
  DocumentView,
  LumiTransport,
  RefreshSourcesRequest,
  RefreshSourcesResponse,
  Source,
  SourceFetchStatus,
  SubscribeSourceResponse,
  Subscription,
  SyncStatusSnapshot,
  WorkspaceSnapshot,
} from "@lumi/contracts";
import { App } from "../App";
import { useUiStore } from "../store/ui-store";

const BACKOFF_UNTIL = Date.now() + 120_000;

function resetUi(): void {
  useUiStore.setState({
    filter: "all",
    selectedSubscriptionId: null,
    selectedDocId: null,
    sentenceFocusMode: false,
    activeSentenceIndex: 0,
    theme: "stone-light",
    einkMode: false,
  });
}

function fetchStatus(partial: Partial<SourceFetchStatus> = {}): SourceFetchStatus {
  return {
    etag: null,
    last_modified: null,
    effective_url: null,
    backoff_until: null,
    consecutive_failures: 0,
    last_fetched_at: null,
    last_http_status: null,
    last_error: null,
    next_poll_at: null,
    ...partial,
  } as SourceFetchStatus;
}

function source(partial: Partial<Source> & Pick<Source, "id" | "title">): Source {
  return {
    kind: "rss",
    site_url: null,
    feed_url: "https://example.com/feed.xml",
    etag: null,
    last_modified: null,
    backoff_until: null,
    fetch_status: null,
    created_at: 1,
    updated_at: 1,
    ...partial,
  } as Source;
}

function subscription(partial: Partial<Subscription> & Pick<Subscription, "id" | "source_id">): Subscription {
  return {
    folder: "默认分组",
    title_override: null,
    view_mode: "article",
    is_muted: false,
    is_paused: false,
    sort_order: 0,
    created_at: 1,
    updated_at: 1,
    ...partial,
  } as Subscription;
}

function documentView(partial: Partial<DocumentView> & Pick<DocumentView, "id" | "title">): DocumentView {
  return {
    source_id: "src_cached",
    kind: "stream_item",
    canonical_url: "https://example.com/post",
    author: "Ada",
    summary: "A sample entry",
    content_html: "<p>First sentence. Second sentence.</p>",
    plain_text: "First sentence. Second sentence.",
    has_extracted_content: false,
    published_at: 100,
    created_at: 100,
    state: {
      document_id: partial.id,
      is_read: false,
      is_starred: false,
      read_later_at: null,
      progress_observed_at: null,
      cursor: null,
    },
    coordinates: {
      chapter_index: 0,
      block_offsets: [0, 16],
      sentence_offsets: [0, 16],
    },
    ...partial,
  } as DocumentView;
}

function workspaceFixture(): WorkspaceSnapshot {
  return {
    head_seq: 3,
    sources: [
      source({
        id: "src_cached",
        title: "Cached Feed",
        fetch_status: fetchStatus({ last_http_status: 304, last_fetched_at: 10 }),
      }),
      source({
        id: "src_bad",
        title: "Flaky Feed",
        feed_url: "https://flaky.example/rss.xml",
        backoff_until: BACKOFF_UNTIL,
        fetch_status: fetchStatus({
          backoff_until: BACKOFF_UNTIL,
          consecutive_failures: 2,
          last_http_status: 503,
          last_error: "upstream timeout",
          last_fetched_at: 10,
        }),
      }),
    ],
    subscriptions: [
      subscription({ id: "sub_cached", source_id: "src_cached", sort_order: 0 }),
      subscription({ id: "sub_bad", source_id: "src_bad", sort_order: 1 }),
    ],
    documents: [documentView({ id: "doc_1", title: "Sample Article" })],
    annotations: [],
  };
}

function disabledSync(): SyncStatusSnapshot {
  return {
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
}

function createTransport(overrides: Partial<LumiTransport> = {}): LumiTransport {
  const base: LumiTransport = {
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
    logout: vi.fn(),
    getWorkspace: vi.fn().mockResolvedValue(workspaceFixture()),
    commitEvents: vi.fn().mockResolvedValue({ head_seq: 4, applied_events: [] }),
    subscribeSource: vi.fn(),
    refreshSources: vi.fn(),
    extractDocument: vi.fn(),
    importOpml: vi.fn(),
    exportOpml: vi.fn(),
    getSyncStatus: vi.fn().mockResolvedValue(disabledSync()),
    configureSync: vi.fn(),
    triggerSync: vi.fn(),
    search: vi.fn().mockResolvedValue([]),
    rebuildProjections: vi.fn(),
    listUsers: vi.fn().mockResolvedValue([]),
    listInvites: vi.fn().mockResolvedValue([]),
    createInvite: vi.fn(),
    setRegistrationPolicy: vi.fn(),
  };
  return { ...base, ...overrides } as LumiTransport;
}

function renderApp(transport: LumiTransport): void {
  const client = new QueryClient({
    defaultOptions: {
      queries: { retry: false, refetchOnWindowFocus: false },
      mutations: { retry: false },
    },
  });
  render(
    <QueryClientProvider client={client}>
      <App transport={transport} />
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  resetUi();
});

afterEach(() => {
  cleanup();
  resetUi();
});

describe("m1 ingestion, refresh, OPML, and desktop sync", () => {
  it("subscribes a feed URL and shows the ingest success banner", async () => {
    const subscribeResolvers: Array<(value: SubscribeSourceResponse) => void> = [];
    const getWorkspace = vi.fn().mockResolvedValue(workspaceFixture());
    const subscribeSource = vi.fn(
      () =>
        new Promise<SubscribeSourceResponse>((resolve) => {
          subscribeResolvers.push(resolve);
        }),
    );
    renderApp(createTransport({ getWorkspace, subscribeSource }));

    await screen.findByRole("button", { name: "新增订阅源" });
    fireEvent.click(screen.getByRole("button", { name: "新增订阅源" }));
    const urlInput = await screen.findByLabelText(/源地址/);
    fireEvent.change(urlInput, {
      target: { value: "https://example.com/rss.xml" },
    });
    const form = urlInput.closest("form");
    expect(form).not.toBeNull();
    fireEvent.submit(form!);

    await waitFor(() => {
      expect(subscribeSource).toHaveBeenCalledWith({
        feed_url: "https://example.com/rss.xml",
        title: null,
        folder: "默认分组",
        view_mode: "article",
      });
    });
    expect(screen.getByRole("button", { name: "正在验证并拉取订阅源…" })).toBeDisabled();

    const callsBeforeRefresh = getWorkspace.mock.calls.length;
    subscribeResolvers[0]?.({
      source: source({ id: "src_new", title: "Detected Feed", feed_url: "https://example.com/rss.xml" }),
      subscription: subscription({ id: "sub_new", source_id: "src_new" }),
      refresh: {
        source_id: "src_new",
        title: "Detected Feed",
        outcome: "updated",
        ingested_count: 3,
        http_status: 200,
        backoff_until: null,
        error: null,
      },
      head_seq: 8,
    });

    expect(
      await screen.findByText("已订阅《Detected Feed》，拉取入库 3 篇文章"),
    ).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.queryByText("新增订阅源与视图绑定")).not.toBeInTheDocument();
      expect(getWorkspace.mock.calls.length).toBeGreaterThan(callsBeforeRefresh);
    });
  });

  it("refreshes feeds and surfaces 304 hits, failures, and backoff badges", async () => {
    const refreshResult: RefreshSourcesResponse = {
      outcomes: [
        {
          source_id: "src_cached",
          title: "Cached Feed",
          outcome: "not_modified",
          ingested_count: 0,
          http_status: 304,
          backoff_until: null,
          error: null,
        },
        {
          source_id: "src_bad",
          title: "Flaky Feed",
          outcome: "failed",
          ingested_count: 0,
          http_status: 503,
          backoff_until: BACKOFF_UNTIL,
          error: "upstream timeout",
        },
      ],
      total_ingested: 4,
      head_seq: 9,
    };
    const resolvers: Array<(value: RefreshSourcesResponse) => void> = [];
    const refreshSources = vi.fn(
      (_req?: RefreshSourcesRequest) =>
        new Promise<RefreshSourcesResponse>((resolve) => {
          resolvers.push(resolve);
        }),
    );
    const getWorkspace = vi.fn().mockResolvedValue(workspaceFixture());
    renderApp(createTransport({ getWorkspace, refreshSources }));

    await screen.findAllByText("Sample Article");
    expect(screen.getByTitle("upstream timeout")).toHaveTextContent("退避");
    expect(screen.getByTitle("条件请求返回 304")).toHaveTextContent("304");

    fireEvent.click(screen.getByRole("button", { name: "刷新订阅" }));
    await waitFor(() => {
      expect(refreshSources).toHaveBeenCalledWith({ source_ids: null, force: false });
    });
    expect(screen.getByRole("button", { name: "刷新中…" })).toBeDisabled();

    const callsBefore = getWorkspace.mock.calls.length;
    resolvers[0]?.(refreshResult);

    const banner = await screen.findByRole("alert");
    expect(banner).toHaveTextContent("新增文章 4 篇");
    expect(banner).toHaveTextContent("304 命中 1 个源");
    expect(banner).toHaveTextContent("失败 1 个");
    expect(banner).toHaveTextContent("upstream timeout");
    expect(banner).toHaveTextContent("退避");
    await waitFor(() => {
      expect(getWorkspace.mock.calls.length).toBeGreaterThan(callsBefore);
      expect(screen.getByRole("button", { name: "刷新订阅" })).toBeEnabled();
    });

    fireEvent.click(screen.getByRole("button", { name: /Cached Feed/ }));
    expect(screen.getByRole("button", { name: "刷新全部" })).toBeEnabled();
    fireEvent.click(screen.getByRole("button", { name: "刷新订阅" }));
    await waitFor(() => {
      expect(refreshSources).toHaveBeenLastCalledWith({
        source_ids: ["src_cached"],
        force: false,
      });
    });
    resolvers[1]?.(refreshResult);
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "刷新全部" })).toBeEnabled();
    });

    fireEvent.click(screen.getByRole("button", { name: "刷新全部" }));
    await waitFor(() => {
      expect(refreshSources).toHaveBeenLastCalledWith({ source_ids: null, force: false });
    });
    resolvers[2]?.(refreshResult);
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "刷新全部" })).toBeEnabled();
    });
  });

  it("imports pasted OPML and exports a downloadable outline", async () => {
    const opmlXml = `<?xml version="1.0" encoding="UTF-8"?><opml version="2.0"><body><outline text="A" xmlUrl="https://a.example/feed.xml"/></body></opml>`;
    const exportedXml = `<?xml version="1.0" encoding="UTF-8"?><opml version="2.0"><head/><body/></opml>`;
    const getWorkspace = vi.fn().mockResolvedValue(workspaceFixture());
    const importOpml = vi.fn().mockResolvedValue({
      imported_sources: 2,
      skipped_existing: 1,
      skipped_invalid: 1,
      ingested_documents: 6,
      errors: ["bad outline"],
      head_seq: 11,
    });
    const exportOpml = vi.fn().mockResolvedValue({
      filename: "lumirss.opml",
      opml_xml: exportedXml,
      subscription_count: 3,
    });
    renderApp(createTransport({ getWorkspace, importOpml, exportOpml }));

    await screen.findByRole("button", { name: "OPML 导入/导出" });
    fireEvent.click(screen.getByRole("button", { name: "OPML 导入/导出" }));

    expect(await screen.findByLabelText("选择 OPML 文件")).toHaveAttribute(
      "accept",
      ".opml,.xml,text/xml,application/xml",
    );
    fireEvent.change(screen.getByLabelText("OPML XML 内容"), { target: { value: opmlXml } });
    fireEvent.change(screen.getByLabelText("默认分组"), { target: { value: "技术" } });
    const refreshSwitch = screen.getByRole("checkbox", { name: "导入后立即拉取文章" });
    expect(refreshSwitch).toBeChecked();
    fireEvent.click(refreshSwitch);
    expect(refreshSwitch).not.toBeChecked();

    const callsBefore = getWorkspace.mock.calls.length;
    fireEvent.click(screen.getByRole("button", { name: "执行 OPML 导入" }));

    await waitFor(() => {
      expect(importOpml).toHaveBeenCalledWith({
        opml_xml: opmlXml,
        default_folder: "技术",
        refresh_after_import: false,
      });
    });
    const summary = await screen.findByRole("status");
    expect(summary).toHaveTextContent("导入完成：新增订阅源 2");
    expect(summary).toHaveTextContent("已存在跳过 1");
    expect(summary).toHaveTextContent("无效跳过 1");
    expect(summary).toHaveTextContent("入库文章 6");
    expect(summary).toHaveTextContent("bad outline");
    await waitFor(() => {
      expect(getWorkspace.mock.calls.length).toBeGreaterThan(callsBefore);
    });

    fireEvent.click(screen.getByRole("button", { name: "导出 OPML 文件" }));
    await waitFor(() => {
      expect(exportOpml).toHaveBeenCalledTimes(1);
    });
    expect(await screen.findByText("已导出 3 个订阅源（lumirss.opml）")).toBeInTheDocument();
    expect(screen.getByLabelText("导出的 OPML XML")).toHaveValue(exportedXml);
  });

  it("configures a remote lumid from the desktop shell and triggers sync", async () => {
    let syncState = disabledSync();
    const getWorkspace = vi.fn().mockResolvedValue(workspaceFixture());
    const getSyncStatus = vi.fn(async () => ({ ...syncState }));
    const configureSync = vi.fn(async (req: ConfigureSyncRequest) => {
      syncState = {
        ...syncState,
        enabled: req.enabled,
        state: req.enabled ? "idle" : "disabled",
        server_url: req.server_url,
        remote_username: req.username,
        last_pulled_remote_seq: 12,
        last_pushed_local_seq: 7,
        remote_head_seq: 40,
        last_error: null,
      };
      return { ...syncState };
    });
    const triggerSync = vi.fn(async () => {
      syncState = {
        ...syncState,
        enabled: true,
        state: "idle",
        last_pulled_remote_seq: 21,
      };
      return { ...syncState };
    });
    renderApp(
      createTransport({
        kind: "tauri",
        getWorkspace,
        getSyncStatus,
        configureSync,
        triggerSync,
      }),
    );

    expect(await screen.findByText("纯本地离线")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "立即同步" })).toBeDisabled();

    fireEvent.click(screen.getByRole("button", { name: "远端同步设置" }));
    const serverInput = await screen.findByLabelText("远端 lumid 地址");
    fireEvent.change(serverInput, {
      target: { value: "https://rss.example.com" },
    });
    fireEvent.change(screen.getByLabelText("用户名"), { target: { value: "ada" } });
    fireEvent.change(screen.getByLabelText("密码"), { target: { value: "secret-pass" } });
    fireEvent.click(screen.getByRole("checkbox", { name: "启用远端同步" }));
    const syncForm = serverInput.closest("form");
    expect(syncForm).not.toBeNull();
    fireEvent.submit(syncForm!);

    await waitFor(() => {
      expect(configureSync).toHaveBeenCalledWith({
        server_url: "https://rss.example.com",
        username: "ada",
        password: "secret-pass",
        session_token: null,
        enabled: true,
      });
    });
    expect(await screen.findByText("远端同步配置已保存")).toBeInTheDocument();
    expect(screen.getByText("远端账号：ada")).toBeInTheDocument();
    expect(screen.getByText("已拉取远端序号：12")).toBeInTheDocument();
    expect(screen.getByText("已推送本地序号：7")).toBeInTheDocument();
    expect(screen.getByText("远端头序号：40")).toBeInTheDocument();
    expect(screen.getByText("最近错误：无")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "关闭窗口" }));
    const syncButton = await screen.findByRole("button", { name: "立即同步" });
    await waitFor(() => {
      expect(syncButton).toBeEnabled();
    });

    const callsBefore = getWorkspace.mock.calls.length;
    fireEvent.click(syncButton);
    await waitFor(() => {
      expect(triggerSync).toHaveBeenCalledTimes(1);
      expect(getWorkspace.mock.calls.length).toBeGreaterThan(callsBefore);
    });
    expect(await screen.findByText("已同步 #21")).toBeInTheDocument();
  });
});
