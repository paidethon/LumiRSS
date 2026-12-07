import React from "react";
import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  DiscoveryCandidate,
  DocumentStreamItem,
  DocumentStreamPage,
  DocumentStreamQuery,
  DocumentView,
  DomainCommand,
  FilterRule,
  LumiTransport,
  MediaAttachment,
  SiteCaptureRule,
  SiteCatalogEntry,
  Source,
  Subscription,
  WorkspaceSnapshot,
} from "@lumi/contracts";
import { App } from "../App";
import { useUiStore } from "../store/ui-store";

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

function captureRule(partial: Partial<SiteCaptureRule> & Pick<SiteCaptureRule, "list_url" | "item_selector">): SiteCaptureRule {
  return {
    title_selector: null,
    title_attr: null,
    link_selector: null,
    link_attr: null,
    summary_selector: null,
    summary_attr: null,
    content_selector: null,
    author_selector: null,
    author_attr: null,
    published_selector: null,
    published_attr: null,
    image_selector: null,
    image_attr: null,
    media_selector: null,
    media_attr: null,
    thread_parent_selector: null,
    thread_parent_attr: null,
    use_json_ld: false,
    max_items: 30,
    ...partial,
  };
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
  };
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
  };
}

function documentView(partial: Partial<DocumentView> & Pick<DocumentView, "id" | "title">): DocumentView {
  return {
    source_id: "src_1",
    kind: "stream_item",
    canonical_url: "https://example.com/post",
    author: "Ada",
    summary: "摘要",
    content_html: `<p>${partial.title}</p>`,
    plain_text: partial.title,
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
    coordinates: { chapter_index: 0, block_offsets: [0], sentence_offsets: [0] },
    attachments: [],
    thread_parent_id: null,
    thread_root_id: null,
    view_mode_override: null,
    ...partial,
  };
}

function streamItem(partial: Partial<DocumentStreamItem> & Pick<DocumentStreamItem, "id" | "title">): DocumentStreamItem {
  return {
    source_id: "src_1",
    source_title: "Example",
    kind: "stream_item",
    effective_view_mode: "article",
    canonical_url: "https://example.com/post",
    author: "Ada",
    summary: "摘要",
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
    attachments: [],
    thread_parent_id: null,
    thread_root_id: null,
    story_cluster: null,
    rerank_score: null,
    ...partial,
  };
}

function filterRule(partial: Partial<FilterRule> & Pick<FilterRule, "id" | "name">): FilterRule {
  return {
    enabled: true,
    priority: 10,
    scope: { kind: "all" },
    match_mode: "all",
    conditions: [{ field: "title", operator: "contains", value: "ad", case_sensitive: false }],
    actions: { mark_read: true, star: null, read_later: null, override_view_mode: null },
    validation_state: "valid",
    invalid_reason: null,
    created_at: 1,
    updated_at: 1,
    ...partial,
  };
}

function workspace(partial: Partial<WorkspaceSnapshot> = {}): WorkspaceSnapshot {
  return {
    head_seq: 3,
    sources: [],
    subscriptions: [],
    documents: [],
    annotations: [],
    filter_rules: [],
    ...partial,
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
    getWorkspace: vi.fn().mockResolvedValue(workspace()),
    commitEvents: vi.fn().mockResolvedValue({ head_seq: 4, applied_events: [] }),
    subscribeSource: vi.fn(),
    refreshSources: vi.fn().mockResolvedValue({ outcomes: [], total_ingested: 0, head_seq: 4 }),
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
    setRegistrationPolicy: vi.fn(),
  };
  return { ...base, ...overrides };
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
  vi.restoreAllMocks();
});

describe("m2 discovery, capture, and filter rules", () => {
  it("discovers a site, previews a declarative rule, and subscribes the capture", async () => {
    const newsRule = captureRule({
      list_url: "https://news.example/list",
      item_selector: "article h2",
      title_selector: "h2",
      link_selector: "a",
      use_json_ld: true,
      max_items: 12,
    });
    const templateRule = captureRule({
      list_url: "https://sspai.com",
      item_selector: ".article-card",
      title_selector: ".title",
      image_selector: "img",
    });
    const catalog: SiteCatalogEntry = {
      id: "tpl_sspai",
      name: "少数派",
      domain_pattern: "sspai.com",
      description: "少数派首页",
      recommended_view_mode: "article",
      default_rule: templateRule,
    };
    const feedCandidate: DiscoveryCandidate = {
      id: "cand_feed",
      method: "direct_feed",
      title: "Example Feed",
      description: "站点自带 RSS",
      confidence: 0.95,
      recommended_view_mode: "article",
      source_kind: "rss",
      feed_url: "https://example.com/rss.xml",
      site_url: "https://example.com",
      capture_rule: null,
      catalog_id: null,
      sample_count: 3,
    };
    const captureCandidate: DiscoveryCandidate = {
      id: "cand_web",
      method: "declarative_heuristic",
      title: "Example News",
      description: "声明式列表",
      confidence: 0.72,
      recommended_view_mode: "gallery",
      source_kind: "web_capture",
      feed_url: null,
      site_url: "https://news.example",
      capture_rule: newsRule,
      catalog_id: "catalog_news",
      sample_count: 4,
    };
    const discoverSite = vi.fn().mockResolvedValue({
      normalized_site_url: "https://news.example",
      page_title: "News",
      candidates: [feedCandidate, captureCandidate],
    });
    const previewCapture = vi.fn().mockResolvedValue({
      resolved_url: "https://sspai.com",
      page_title: "少数派",
      items: [
        {
          title: "预览样本",
          canonical_url: "https://sspai.com/post/1",
          author: "Ada",
          summary: "样本摘要",
          published_at: 10,
          attachments: [],
          thread_parent_id: null,
        },
      ],
    });
    const subscribeCapture = vi.fn().mockResolvedValue({
      source: source({ id: "src_cap", title: "少数派", kind: "web_capture", feed_url: null }),
      subscription: subscription({ id: "sub_cap", source_id: "src_cap" }),
      refresh: {
        source_id: "src_cap",
        title: "少数派",
        outcome: "updated",
        ingested_count: 2,
        http_status: 200,
        backoff_until: null,
        error: null,
      },
      head_seq: 9,
    });
    const subscribeSource = vi.fn().mockResolvedValue({
      source: source({ id: "src_feed", title: "Example Feed", feed_url: "https://example.com/rss.xml" }),
      subscription: subscription({ id: "sub_feed", source_id: "src_feed" }),
      refresh: {
        source_id: "src_feed",
        title: "Example Feed",
        outcome: "updated",
        ingested_count: 5,
        http_status: 200,
        backoff_until: null,
        error: null,
      },
      head_seq: 10,
    });

    renderApp(
      createTransport({
        discoverSite,
        previewCapture,
        subscribeCapture,
        subscribeSource,
        listSiteCatalog: vi.fn().mockResolvedValue([catalog]),
        getWorkspace: vi.fn().mockResolvedValue(workspace()),
      }),
    );

    fireEvent.click(await screen.findByRole("button", { name: "智能发现 / 网页抓取" }));
    fireEvent.change(await screen.findByLabelText("站点 URL"), {
      target: { value: "https://news.example" },
    });
    fireEvent.change(screen.getByLabelText("RSSHub 基址（可选）"), {
      target: { value: "https://rsshub.example.com" },
    });
    fireEvent.click(screen.getByRole("button", { name: "智能探测站点" }));

    await waitFor(() => {
      expect(discoverSite).toHaveBeenCalledWith({
        url: "https://news.example",
        rsshub_base_url: "https://rsshub.example.com",
      });
    });
    expect(screen.getByText("direct_feed")).toBeInTheDocument();
    expect(screen.getByText("declarative_heuristic")).toBeInTheDocument();
    expect(screen.getByText("置信度 95%")).toBeInTheDocument();
    expect(screen.getByText("置信度 72%")).toBeInTheDocument();
    expect(screen.getByText("样本 3")).toBeInTheDocument();
    expect(screen.getByText("样本 4")).toBeInTheDocument();
    expect(screen.getByText("推荐视图 article")).toBeInTheDocument();
    expect(screen.getByText("推荐视图 gallery")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "直接订阅此源" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "直接订阅网页规则" })).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "载入抓取规则" }));
    expect(await screen.findByLabelText("条目选择器")).toHaveValue("article h2");
    expect(screen.getByLabelText("列表页 URL")).toHaveValue("https://news.example/list");

    fireEvent.click(await screen.findByRole("button", { name: "少数派" }));
    await waitFor(() => {
      expect(screen.getByLabelText("条目选择器")).toHaveValue(".article-card");
    });
    expect(screen.getByLabelText("列表页 URL")).toHaveValue("https://sspai.com");

    fireEvent.click(screen.getByRole("button", { name: "在线预览抓取" }));
    await waitFor(() => {
      expect(previewCapture).toHaveBeenCalledWith({ rule: templateRule });
    });
    expect(await screen.findByText("预览样本")).toBeInTheDocument();
    expect(screen.getByText("样本摘要")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "订阅网页抓取源" }));
    await waitFor(() => {
      expect(subscribeCapture).toHaveBeenCalledWith({
        rule: templateRule,
        catalog_id: "tpl_sspai",
        title: "少数派",
        folder: "默认分组",
        view_mode: "article",
      });
    });
    expect(await screen.findByText("已订阅《少数派》，拉取入库 2 篇文章")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "智能发现 / 网页抓取" }));
    fireEvent.change(await screen.findByLabelText("站点 URL"), {
      target: { value: "https://news.example" },
    });
    fireEvent.click(screen.getByRole("button", { name: "智能探测站点" }));
    fireEvent.click(await screen.findByRole("button", { name: "直接订阅此源" }));
    await waitFor(() => {
      expect(subscribeSource).toHaveBeenCalledWith({
        feed_url: "https://example.com/rss.xml",
        title: "Example Feed",
        folder: "默认分组",
        view_mode: "article",
      });
    });
  });

  it("creates, toggles, and applies an IF-THEN filter rule", async () => {
    const committed: DomainCommand[][] = [];
    const rules = [
      filterRule({ id: "rule_mute", name: "静音广告" }),
      filterRule({
        id: "rule_bad",
        name: "坏正则",
        validation_state: "invalid",
        invalid_reason: "正则表达式无效",
        conditions: [{ field: "title", operator: "matches_regex", value: "(", case_sensitive: false }],
      }),
    ];
    const listFilterRules = vi.fn().mockResolvedValue(rules);
    const applyFilterRules = vi.fn().mockResolvedValue({
      evaluated_documents: 10,
      matched_documents: 4,
      applied_commands: 4,
      head_seq: 12,
    });
    const commitEvents = vi.fn(async (commands: DomainCommand[]) => {
      committed.push(commands);
      return { head_seq: 8, applied_events: [] };
    });
    renderApp(
      createTransport({
        commitEvents,
        listFilterRules,
        applyFilterRules,
        getWorkspace: vi.fn().mockResolvedValue(
          workspace({
            sources: [source({ id: "src_example", title: "Example" })],
            filter_rules: rules,
          }),
        ),
      }),
    );

    fireEvent.click(await screen.findByRole("button", { name: "过滤规则" }));
    expect(await screen.findByText("静音广告")).toBeInTheDocument();
    expect(screen.getByText("坏正则")).toBeInTheDocument();
    expect(screen.getByText("valid")).toBeInTheDocument();
    expect(screen.getByText("invalid")).toBeInTheDocument();
    expect(screen.getByText("正则表达式无效")).toBeInTheDocument();
    expect(screen.getAllByText(/优先级 10/).length).toBeGreaterThan(0);

    for (const label of [
      "全部 (All)",
      "分组 (Folder)",
      "指定源 (Sources)",
      "全部条件 (All)",
      "任一条件 (Any)",
      "标题 title",
      "正文 plain_text",
      "作者 author",
      "链接 url",
      "任意文本 any_text",
      "包含 contains",
      "不包含 not_contains",
      "域名是 domain_is",
      "正则匹配 matches_regex",
    ]) {
      expect(screen.getByRole("option", { name: label })).toBeInTheDocument();
    }

    fireEvent.change(screen.getByLabelText("规则名称"), { target: { value: "稍后读示例" } });
    fireEvent.change(screen.getByLabelText("优先级"), { target: { value: "20" } });
    fireEvent.change(screen.getByLabelText("作用范围"), { target: { value: "sources" } });
    fireEvent.click(screen.getByLabelText("源 Example"));
    fireEvent.change(screen.getByLabelText("匹配模式"), { target: { value: "any" } });
    fireEvent.change(screen.getByLabelText("匹配字段"), { target: { value: "url" } });
    fireEvent.change(screen.getByLabelText("匹配运算符"), { target: { value: "matches_regex" } });
    fireEvent.change(screen.getByLabelText("条件值"), { target: { value: "weekly" } });
    fireEvent.change(screen.getByLabelText("稍后读动作"), { target: { value: "yes" } });
    fireEvent.change(screen.getByLabelText("覆盖视图"), { target: { value: "gallery" } });
    const form = screen.getByLabelText("规则名称").closest("form");
    expect(form).not.toBeNull();
    fireEvent.submit(form!);

    await waitFor(() => {
      expect(committed.length).toBeGreaterThan(0);
    });
    const created = committed[0]?.[0];
    expect(created).toMatchObject({
      op: "upsert_filter_rule",
      name: "稍后读示例",
      enabled: true,
      priority: 20,
      scope: { kind: "sources", source_ids: ["src_example"] },
      match_mode: "any",
      conditions: [{ field: "url", operator: "matches_regex", value: "weekly", case_sensitive: false }],
      actions: {
        mark_read: null,
        star: null,
        read_later: true,
        override_view_mode: "gallery",
      },
    });
    if (created?.op === "upsert_filter_rule") {
      expect(created.id).toMatch(/^rule_/);
    }

    fireEvent.click(screen.getByRole("button", { name: "停用规则 静音广告" }));
    await waitFor(() => {
      expect(committed.some((batch) => batch[0]?.op === "upsert_filter_rule" && batch[0].id === "rule_mute" && batch[0].enabled === false)).toBe(true);
    });

    fireEvent.click(screen.getByRole("button", { name: "删除规则 坏正则" }));
    await waitFor(() => {
      expect(committed.some((batch) => batch[0]?.op === "delete_filter_rule" && batch[0].id === "rule_bad")).toBe(true);
    });

    fireEvent.click(screen.getByRole("button", { name: "立即对现有文章执行规则" }));
    await waitFor(() => {
      expect(applyFilterRules).toHaveBeenCalledWith({ rule_ids: null });
    });
    expect(await screen.findByText(/匹配 4 篇，已应用 4 条/)).toBeInTheDocument();
  });
});

describe("m2 multi-modal stream", () => {
  it("renders a gallery with no-referrer images and opens the reader without marking read", async () => {
    const commitEvents = vi.fn().mockResolvedValue({ head_seq: 4, applied_events: [] });
    const image = (url: string): MediaAttachment => ({
      url,
      mime_type: "image/jpeg",
      kind: "image",
      title: null,
      duration_secs: null,
      byte_length: null,
      width: 800,
      height: 600,
      thumbnail_url: null,
    });
    renderApp(
      createTransport({
        commitEvents,
        getWorkspace: vi.fn().mockResolvedValue(
          workspace({
            sources: [source({ id: "src_photos", title: "Photos" })],
            subscriptions: [
              subscription({ id: "sub_photos", source_id: "src_photos", view_mode: "gallery" }),
            ],
            documents: [
              documentView({
                id: "doc_photo_1",
                source_id: "src_photos",
                title: "First Photo",
                attachments: [image("https://cdn.example.com/one.jpg")],
              }),
              documentView({
                id: "doc_photo_2",
                source_id: "src_photos",
                title: "Second Photo",
                attachments: [image("https://cdn.example.com/two.jpg")],
              }),
            ],
          }),
        ),
      }),
    );

    fireEvent.click(await screen.findByRole("button", { name: /Photos/ }));
    expect(await screen.findByRole("button", { name: "画廊", pressed: true })).toBeInTheDocument();
    await waitFor(() => {
      expect(document.querySelectorAll(".lumi-gallery-masonry img").length).toBe(2);
    });
    for (const imageEl of document.querySelectorAll(".lumi-gallery-masonry img")) {
      expect(imageEl).toHaveAttribute("referrerpolicy", "no-referrer");
    }

    fireEvent.click(screen.getByRole("button", { name: /Second Photo/ }));
    fireEvent.click(await screen.findByRole("button", { name: "在精读视图打开" }));
    expect(await screen.findByRole("heading", { name: "Second Photo" })).toBeInTheDocument();
    expect(commitEvents).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "列表" }));
    await waitFor(() => {
      expect(document.querySelector(".lumi-gallery-masonry")).toBeNull();
    });
    expect(screen.getByRole("button", { name: /Second Photo/ })).toBeInTheDocument();
    expect(commitEvents).not.toHaveBeenCalled();
  });

  it("focuses a forum reply in CalmReader without auto-marking it read", async () => {
    const commitEvents = vi.fn().mockResolvedValue({ head_seq: 4, applied_events: [] });
    renderApp(
      createTransport({
        commitEvents,
        getWorkspace: vi.fn().mockResolvedValue(
          workspace({
            sources: [source({ id: "src_forum", title: "Forum" })],
            subscriptions: [subscription({ id: "sub_forum", source_id: "src_forum", view_mode: "social" })],
            documents: [
              documentView({
                id: "post_root",
                source_id: "src_forum",
                title: "楼主帖",
                author: "Ada",
                summary: "根帖摘要",
                thread_parent_id: null,
                published_at: 100,
              }),
              documentView({
                id: "post_reply",
                source_id: "src_forum",
                title: "回复帖",
                author: "Bea",
                summary: "回复摘要",
                thread_parent_id: "post_root",
                published_at: 120,
              }),
            ],
          }),
        ),
      }),
    );

    fireEvent.click(await screen.findByRole("button", { name: /Forum/ }));
    expect(await screen.findByRole("button", { name: "串贴", pressed: true })).toBeInTheDocument();
    expect(await screen.findByRole("button", { name: "折叠回复" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "楼主帖" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: /回复帖/ }));
    expect(await screen.findByRole("heading", { name: "回复帖" })).toBeInTheDocument();
    expect(commitEvents).not.toHaveBeenCalled();
  });

  it("resumes the media player from media_position_ms and saves pause progress unread", async () => {
    const committed: DomainCommand[][] = [];
    const commitEvents = vi.fn(async (commands: DomainCommand[]) => {
      committed.push(commands);
      return { head_seq: 6, applied_events: [] };
    });
    const audio: MediaAttachment = {
      url: "https://cdn.example.com/episode.mp3",
      mime_type: "audio/mpeg",
      kind: "audio",
      title: "Episode 1",
      duration_secs: 200,
      byte_length: 1024,
      width: null,
      height: null,
      thumbnail_url: null,
    };
    vi.spyOn(HTMLMediaElement.prototype, "play").mockImplementation(function play(this: HTMLMediaElement) {
      Object.defineProperty(this, "paused", { configurable: true, get: () => false });
      this.dispatchEvent(new Event("play"));
      return Promise.resolve();
    });
    vi.spyOn(HTMLMediaElement.prototype, "pause").mockImplementation(function pause(this: HTMLMediaElement) {
      Object.defineProperty(this, "paused", { configurable: true, get: () => true });
      this.dispatchEvent(new Event("pause"));
    });

    renderApp(
      createTransport({
        commitEvents,
        getWorkspace: vi.fn().mockResolvedValue(
          workspace({
            sources: [source({ id: "src_pod", title: "Pod Feed" })],
            subscriptions: [subscription({ id: "sub_pod", source_id: "src_pod", view_mode: "media" })],
            documents: [
              documentView({
                id: "doc_pod",
                source_id: "src_pod",
                title: "Podcast Episode",
                attachments: [audio],
                state: {
                  document_id: "doc_pod",
                  is_read: false,
                  is_starred: false,
                  read_later_at: null,
                  progress_observed_at: 50,
                  cursor: {
                    chapter_index: 0,
                    block_index: 1,
                    sentence_index: 1,
                    scroll_ratio: 0.1,
                    media_position_ms: 90_000,
                  },
                },
              }),
            ],
          }),
        ),
      }),
    );

    fireEvent.click(await screen.findByRole("button", { name: /Pod Feed/ }));
    expect(await screen.findByRole("button", { name: "播客/媒体", pressed: true })).toBeInTheDocument();
    const playButtons = await screen.findAllByRole("button", { name: "播放音频/视频" });
    expect(committed).toHaveLength(0);
    fireEvent.click(playButtons[0]!);
    expect(await screen.findByRole("region", { name: "媒体播放栏" })).toBeInTheDocument();
    expect(screen.getByText(/01:30/)).toBeInTheDocument();

    const media = await waitFor(() => {
      const element = document.querySelector("audio");
      if (!(element instanceof HTMLMediaElement) || !element.src.includes("cdn.example.com")) {
        throw new Error("audio source is not ready");
      }
      return element;
    });
    let currentTime = 0;
    Object.defineProperty(media, "duration", { configurable: true, get: () => 200 });
    Object.defineProperty(media, "currentTime", {
      configurable: true,
      get: () => currentTime,
      set: (value: number) => {
        currentTime = value;
      },
    });
    act(() => {
      media.dispatchEvent(new Event("loadedmetadata"));
    });
    expect(media.currentTime).toBe(90);

    fireEvent.click(screen.getByRole("button", { name: "播放" }));
    fireEvent.click(screen.getByRole("button", { name: "暂停" }));

    await waitFor(() => {
      expect(committed.length).toBeGreaterThan(0);
    });
    const mediaCommands = committed.flat().filter((command) => command.op === "set_document_state");
    expect(mediaCommands.length).toBeGreaterThan(0);
    for (const command of mediaCommands) {
      expect(command).toMatchObject({
        op: "set_document_state",
        document_id: "doc_pod",
        is_read: null,
        is_starred: null,
        read_later: null,
        cursor: {
          chapter_index: 0,
          block_index: 0,
          sentence_index: 0,
          scroll_ratio: 0.45,
          media_position_ms: 90_000,
        },
      });
    }
  });

  it("reranks, expands story clusters, and pages with a keyset cursor", async () => {
    const committed: DomainCommand[][] = [];
    const clusterItem = streamItem({
      id: "doc_1",
      title: "First Story",
      published_at: 100,
      story_cluster: {
        cluster_id: "cluster_1",
        duplicate_count: 2,
        duplicates: [
          {
            document_id: "doc_dup",
            source_id: "src_b",
            source_title: "其他来源",
            title: "相似报道标题",
            canonical_url: "https://other.example/p",
            published_at: 90,
          },
        ],
      },
    });
    const secondItem = streamItem({
      id: "doc_2",
      title: "Second Story",
      published_at: 80,
      story_cluster: null,
      rerank_score: null,
    });
    const queryDocumentStream = vi.fn(async (req: DocumentStreamQuery): Promise<DocumentStreamPage> => {
      if (req.cursor) {
        return {
          items: [clusterItem, secondItem],
          next_cursor: null,
          total_matching: 2,
          head_seq: 4,
        };
      }
      return {
        items: [{ ...clusterItem, rerank_score: req.sort_mode === "anti_bubble" ? 0.82 : null }],
        next_cursor: { published_at: 100, document_id: "doc_1", offset: null },
        total_matching: 2,
        head_seq: 4,
      };
    });
    const getDocument = vi.fn(async (documentId: string) => {
      if (documentId !== "doc_dup") return null;
      return documentView({
        id: "doc_dup",
        title: "相似报道标题",
        content_html: "<p>跨来源正文</p>",
        plain_text: "跨来源正文",
        source_id: "src_b",
      });
    });
    renderApp(
      createTransport({
        queryDocumentStream,
        getDocument,
        commitEvents: vi.fn(async (commands: DomainCommand[]) => {
          committed.push(commands);
          return { head_seq: 5, applied_events: [] };
        }),
        getWorkspace: vi.fn().mockResolvedValue(
          workspace({
            sources: [source({ id: "src_1", title: "Cached Feed" })],
            subscriptions: [subscription({ id: "sub_cached", source_id: "src_1" })],
            documents: [documentView({ id: "doc_1", title: "First Story", source_id: "src_1" })],
          }),
        ),
      }),
    );

    expect(await screen.findByRole("button", { name: /First Story/ })).toBeInTheDocument();
    await waitFor(() => {
      expect(queryDocumentStream).toHaveBeenCalledWith({
        source_id: null,
        subscription_id: null,
        folder: null,
        view_mode: null,
        filter: "all",
        sort_mode: "chronological",
        collapse_stories: true,
        limit: 40,
        cursor: null,
      });
    });
    expect(getDocument).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "折叠相似报道 (+2 个来源)" }));
    fireEvent.click(screen.getByRole("button", { name: "阅读此报道" }));
    expect(await screen.findByRole("heading", { name: "相似报道标题" })).toBeInTheDocument();
    expect(screen.getByText("跨来源正文")).toBeInTheDocument();
    await waitFor(() => {
      expect(getDocument).toHaveBeenCalledWith("doc_dup");
    });
    expect(committed).toHaveLength(0);

    fireEvent.click(screen.getByRole("button", { name: "加载更多" }));
    await waitFor(() => {
      expect(queryDocumentStream).toHaveBeenCalledWith(
        expect.objectContaining({
          cursor: { published_at: 100, document_id: "doc_1", offset: null },
        }),
      );
    });
    expect(await screen.findByRole("button", { name: /Second Story/ })).toBeInTheDocument();
    expect(screen.getAllByRole("button", { name: /First Story/ })).toHaveLength(1);

    fireEvent.click(screen.getByRole("button", { name: "抗茧房重排" }));
    expect(await screen.findByText("重排 0.82")).toBeInTheDocument();
    expect(queryDocumentStream).toHaveBeenCalledWith(expect.objectContaining({ sort_mode: "anti_bubble" }));

    fireEvent.click(screen.getByRole("button", { name: "折叠相似故事" }));
    await waitFor(() => {
      expect(queryDocumentStream).toHaveBeenCalledWith(expect.objectContaining({ collapse_stories: false }));
    });
    expect(screen.queryByRole("button", { name: /折叠相似报道/ })).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "时间序" }));
    await waitFor(() => {
      expect(queryDocumentStream).toHaveBeenCalledWith(
        expect.objectContaining({ sort_mode: "chronological", collapse_stories: false }),
      );
    });

    fireEvent.click(screen.getByRole("button", { name: /Cached Feed/ }));
    await waitFor(() => {
      expect(queryDocumentStream).toHaveBeenCalledWith(
        expect.objectContaining({ subscription_id: "sub_cached", view_mode: null }),
      );
    });
    fireEvent.click(screen.getByRole("button", { name: /未读筛选/ }));
    await waitFor(() => {
      expect(queryDocumentStream).toHaveBeenCalledWith(expect.objectContaining({ filter: "unread" }));
    });
    expect(committed).toHaveLength(0);
  });
});
