import React, { useState } from "react";
import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  DiscoveryCandidate,
  DocumentState,
  DocumentStreamItem,
  DocumentStreamPage,
  DocumentStreamQuery,
  DocumentView,
  DomainCommand,
  FilterRule,
  LumiTransport,
  MediaAttachment,
  ReadingCursor,
  SiteCaptureRule,
  SiteCatalogEntry,
  Source,
  StreamSortMode,
  SubscribeSourceResponse,
  Subscription,
  ViewMode,
  WorkspaceSnapshot,
} from "@lumi/contracts";
import { App } from "../App";
import { useUiStore } from "../store/ui-store";
import {
  DiscoveryCaptureModal,
  type DiscoveryCaptureModalProps,
} from "../views/DiscoveryCaptureModal";
import { FilterRulesModal, type FilterRulesModalProps } from "../views/FilterRulesModal";
import {
  MultiModalStreamPane,
  type MultiModalStreamPaneProps,
} from "../views/MultiModalStreamPane";
import {
  STREAM_PAGE_LIMIT,
  dedupeStreamRows,
  documentHasReadableBody,
  galleryImageUrls,
  isPlayableAttachment,
  mediaProgressCursor,
  preferReadableDocument,
  resolveStreamViewMode,
  rowFromDocument,
  rowFromStreamItem,
  toStreamFilterKind,
  formatConfidence,
  formatRerankScore,
  type StreamRow,
} from "../views/stream-model";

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

function renderWithQuery(ui: React.ReactElement): void {
  const client = new QueryClient({
    defaultOptions: {
      queries: { retry: false, refetchOnWindowFocus: false },
      mutations: { retry: false },
    },
  });
  render(<QueryClientProvider client={client}>{ui}</QueryClientProvider>);
}

function attachment(
  kind: MediaAttachment["kind"],
  url: string,
  extras: Partial<MediaAttachment> = {},
): MediaAttachment {
  return {
    url,
    mime_type: null,
    kind,
    title: null,
    duration_secs: null,
    byte_length: null,
    width: null,
    height: null,
    thumbnail_url: null,
    ...extras,
  };
}

function image(url: string): MediaAttachment {
  return attachment("image", url, { mime_type: "image/jpeg", width: 800, height: 600 });
}

function readingState(documentId: string, overrides: Partial<DocumentState> = {}): DocumentState {
  return {
    document_id: documentId,
    is_read: false,
    is_starred: false,
    read_later_at: null,
    progress_observed_at: null,
    cursor: null,
    ...overrides,
  };
}

function captureRule(
  partial: Partial<SiteCaptureRule> & Pick<SiteCaptureRule, "list_url" | "item_selector">,
): SiteCaptureRule {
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
    state: readingState(partial.id),
    coordinates: { chapter_index: 0, block_offsets: [0], sentence_offsets: [0] },
    attachments: [],
    thread_parent_id: null,
    thread_root_id: null,
    view_mode_override: null,
    ...partial,
  };
}

function streamItem(
  partial: Partial<DocumentStreamItem> & Pick<DocumentStreamItem, "id" | "title">,
): DocumentStreamItem {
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
    state: readingState(partial.id),
    attachments: [],
    thread_parent_id: null,
    thread_root_id: null,
    story_cluster: null,
    rerank_score: null,
    ...partial,
  };
}

function streamRow(partial: Partial<StreamRow> & Pick<StreamRow, "id" | "title">): StreamRow {
  return {
    sourceId: "src_1",
    sourceTitle: "Example",
    kind: "stream_item",
    author: "Ada",
    summary: "摘要",
    publishedAt: 100,
    isRead: false,
    isStarred: false,
    readLater: false,
    canonicalUrl: "https://example.com/post",
    attachments: [],
    threadParentId: null,
    storyCluster: null,
    rerankScore: null,
    mediaPositionMs: 0,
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

function subscribed(title: string, sourceId: string): SubscribeSourceResponse {
  return {
    source: source({ id: sourceId, title }),
    subscription: subscription({ id: `sub_${sourceId}`, source_id: sourceId }),
    refresh: {
      source_id: sourceId,
      title,
      outcome: "updated",
      ingested_count: 1,
      http_status: 200,
      backoff_until: null,
      error: null,
    },
    head_seq: 4,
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

function paneProps(overrides: Partial<MultiModalStreamPaneProps> = {}): MultiModalStreamPaneProps {
  return {
    rows: [],
    activeId: null,
    viewMode: "article",
    sortMode: "chronological",
    collapseStories: true,
    hasMore: false,
    loading: false,
    loadingMore: false,
    refreshPending: false,
    refreshAction: null,
    showRefreshAll: false,
    notice: null,
    errorMessage: null,
    onDismissNotice: () => undefined,
    onRefreshCurrent: () => undefined,
    onRefreshAll: () => undefined,
    onSortMode: () => undefined,
    onCollapseStories: () => undefined,
    onViewMode: () => undefined,
    onSelect: () => undefined,
    onLoadMore: () => undefined,
    onPlayMedia: () => undefined,
    ...overrides,
  };
}

function sampleRows(): StreamRow[] {
  return [
    streamRow({
      id: "doc_root",
      title: "楼主帖",
      author: "Ada",
      summary: "根帖摘要",
      sourceTitle: "图集源",
      attachments: [image("https://cdn.example.com/one.jpg"), image("https://cdn.example.com/two.jpg")],
      storyCluster: {
        cluster_id: "cluster_1",
        duplicate_count: 2,
        duplicates: [
          {
            document_id: "doc_peer",
            source_id: "src_b",
            source_title: "其他来源",
            title: "相似报道标题",
            canonical_url: "https://other.example/p",
            published_at: 90,
          },
        ],
      },
      rerankScore: 0.82,
    }),
    streamRow({
      id: "doc_reply",
      title: "回复帖",
      author: "Bea",
      summary: "回复摘要",
      threadParentId: "doc_root",
      publishedAt: 120,
    }),
    streamRow({
      id: "doc_pod",
      title: "播客一集",
      summary: "节目说明",
      mediaPositionMs: 45_000,
      attachments: [
        attachment("hls_stream", "http://127.0.0.1/secret.m3u8", { title: "内网直播" }),
        attachment("audio", "https://cdn.example.com/episode.mp3", {
          title: "Episode 1",
          mime_type: "audio/mpeg",
          duration_secs: 200,
        }),
        attachment("audio", "javascript:alert(1)"),
      ],
    }),
    streamRow({
      id: "doc_bad",
      title: "危险附件",
      attachments: [image("javascript:alert(1)"), attachment("audio", "javascript:alert(2)")],
    }),
  ];
}

function InteractivePane({
  rows,
  hasMore = false,
  onLoadMore,
  onSelect,
  onPlayMedia,
}: {
  rows: readonly StreamRow[];
  hasMore?: boolean;
  onLoadMore: () => void;
  onSelect: (documentId: string) => void;
  onPlayMedia: (row: StreamRow, attachment: MediaAttachment) => void;
}): React.ReactElement {
  const [viewMode, setViewMode] = useState<ViewMode>("article");
  const [sortMode, setSortMode] = useState<StreamSortMode>("chronological");
  const [collapseStories, setCollapseStories] = useState(true);
  return (
    <MultiModalStreamPane
      {...paneProps({
        rows,
        viewMode,
        sortMode,
        collapseStories,
        hasMore,
        onLoadMore,
        onSelect,
        onPlayMedia,
        onSortMode: setSortMode,
        onCollapseStories: setCollapseStories,
        onViewMode: setViewMode,
      })}
    />
  );
}

function renderDiscovery(
  transport: LumiTransport,
  props: Partial<DiscoveryCaptureModalProps> = {},
): { onSubscribed: ReturnType<typeof vi.fn> } {
  const onSubscribed = vi.fn();
  renderWithQuery(
    <DiscoveryCaptureModal
      open
      initialTab="discover"
      onOpenChange={vi.fn()}
      transport={transport}
      nextSortOrder={2}
      onSubscribed={onSubscribed}
      onManualSaved={vi.fn()}
      {...props}
    />,
  );
  return { onSubscribed };
}

function renderFilters(
  transport: LumiTransport,
  props: Partial<FilterRulesModalProps> = {},
): { onChanged: ReturnType<typeof vi.fn> } {
  const onChanged = vi.fn();
  renderWithQuery(
    <FilterRulesModal
      open
      onOpenChange={vi.fn()}
      transport={transport}
      sources={[
        { id: "src_example", title: "Example" },
        { id: "src_other", title: "另一来源" },
      ]}
      fallbackRules={[]}
      onChanged={onChanged}
      {...props}
    />,
  );
  return { onChanged };
}

function submitRuleForm(): void {
  const form = screen.getByLabelText("规则名称").closest("form");
  if (!form) {
    throw new Error("missing rule form");
  }
  fireEvent.submit(form);
}

function upsertNamed(
  batches: readonly DomainCommand[][],
  name: string,
): Extract<DomainCommand, { op: "upsert_filter_rule" }> {
  for (const batch of batches) {
    for (const command of batch) {
      if (command.op === "upsert_filter_rule" && command.name === name) {
        return command;
      }
    }
  }
  throw new Error(`missing rule ${name}`);
}

function focusAndPress(name: string): HTMLElement {
  const button = screen.getByRole("button", { name });
  button.focus();
  expect(button).toHaveFocus();
  fireEvent.click(button);
  return button;
}

beforeEach(() => {
  resetUi();
});

afterEach(() => {
  cleanup();
  resetUi();
  vi.restoreAllMocks();
});

describe("stream-model adapters, cursors, and view mode", () => {
  it("converts documents and stream items without mutating anchors or read flags", () => {
    const anchor: ReadingCursor = {
      chapter_index: 3,
      block_index: 8,
      sentence_index: 12,
      scroll_ratio: 0.4,
      media_position_ms: 12_500,
    };
    const mixed = [
      image("https://cdn.example.com/one.jpg"),
      image("javascript:alert(1)"),
      attachment("audio", "https://cdn.example.com/episode.mp3"),
      attachment("hls_stream", "http://127.0.0.1/secret.m3u8"),
    ];
    const doc = documentView({
      id: "doc_long",
      title: "长文",
      source_id: "src_long",
      author: "Ada",
      summary: "导语",
      canonical_url: "https://example.com/long",
      published_at: 320,
      view_mode_override: "gallery",
      thread_parent_id: "parent_1",
      attachments: mixed,
      state: readingState("doc_long", {
        is_read: false,
        is_starred: true,
        read_later_at: 0,
        progress_observed_at: 90,
        cursor: anchor,
      }),
    });
    const beforeDoc = JSON.stringify(doc);
    const fromDoc = rowFromDocument(doc, "长文源");
    expect(JSON.stringify(doc)).toBe(beforeDoc);
    expect(fromDoc).toMatchObject({
      id: "doc_long",
      sourceId: "src_long",
      sourceTitle: "长文源",
      title: "长文",
      isRead: false,
      isStarred: true,
      readLater: true,
      threadParentId: "parent_1",
      storyCluster: null,
      rerankScore: null,
      mediaPositionMs: 12_500,
    });
    expect(fromDoc.attachments).toBe(doc.attachments);
    expect(doc.view_mode_override).toBe("gallery");
    expect(doc.state.cursor).toEqual(anchor);
    expect(doc.state.is_read).toBe(false);
    expect(galleryImageUrls(fromDoc.attachments)).toEqual(["https://cdn.example.com/one.jpg"]);
    expect(fromDoc.attachments.filter(isPlayableAttachment).map((item) => item.url)).toEqual([
      "https://cdn.example.com/episode.mp3",
    ]);

    const bare = documentView({ id: "doc_bare", title: "Bare" });
    const loose = { ...bare, attachments: undefined, thread_parent_id: undefined };
    const bareRow = rowFromDocument(loose, null);
    expect(bareRow.attachments).toEqual([]);
    expect(bareRow.threadParentId).toBeNull();
    expect(bareRow.sourceTitle).toBeNull();
    expect(bareRow.mediaPositionMs).toBe(0);
    expect(bareRow.isRead).toBe(false);
    expect(bareRow.readLater).toBe(false);

    const item = streamItem({
      id: "doc_row",
      title: "流条目",
      source_title: "源流",
      author: "Bea",
      summary: "流摘要",
      canonical_url: "https://example.com/row",
      published_at: 400,
      thread_parent_id: "parent_9",
      attachments: mixed,
      story_cluster: {
        cluster_id: "cluster_9",
        duplicate_count: 2,
        duplicates: [
          {
            document_id: "doc_peer",
            source_id: "src_b",
            source_title: "其他来源",
            title: "相似报道标题",
            canonical_url: "https://other.example/p",
            published_at: 90,
          },
        ],
      },
      rerank_score: 0.82,
      state: readingState("doc_row", {
        is_read: false,
        is_starred: true,
        read_later_at: 42,
        cursor: anchor,
      }),
    });
    const beforeItem = JSON.stringify(item);
    const fromItem = rowFromStreamItem(item);
    expect(JSON.stringify(item)).toBe(beforeItem);
    expect(fromItem).toMatchObject({
      id: "doc_row",
      sourceTitle: "源流",
      isRead: false,
      isStarred: true,
      readLater: true,
      threadParentId: "parent_9",
      rerankScore: 0.82,
      mediaPositionMs: 12_500,
    });
    expect(fromItem.storyCluster?.cluster_id).toBe("cluster_9");
    expect(fromItem.attachments).toBe(item.attachments);
    expect(item.state.cursor?.block_index).toBe(8);
    expect(item.state.cursor?.sentence_index).toBe(12);
    expect(item.state.is_read).toBe(false);

    const readRow = rowFromStreamItem(
      streamItem({
        id: "doc_read",
        title: "已读条目",
        state: readingState("doc_read", {
          is_read: true,
          cursor: { chapter_index: 1, block_index: 2, sentence_index: 3, scroll_ratio: 0.1, media_position_ms: null },
        }),
      }),
    );
    expect(readRow.isRead).toBe(true);
    expect(readRow.mediaPositionMs).toBe(0);
    expect(rowFromStreamItem(streamItem({ id: "doc_zero", title: "零" })).mediaPositionMs).toBe(0);
  });

  it("keeps safe gallery images and public playable media", () => {
    const attachments = [
      image("https://cdn.example/a.jpg"),
      image("javascript:alert(1)"),
      attachment("audio", "https://cdn.example/a.mp3"),
      image("http://cdn.example/b.jpg"),
      image("https://user:pass@cdn.example/c.jpg"),
      image("data:image/png;base64,aaaa"),
      image("https://cdn.example/d.jpg"),
      attachment("attachment", "https://cdn.example/file.pdf"),
      image("   "),
    ];
    const before = attachments.map((item) => item.url);
    expect(galleryImageUrls(attachments)).toEqual([
      "https://cdn.example/a.jpg",
      "http://cdn.example/b.jpg",
      "https://cdn.example/d.jpg",
    ]);
    expect(attachments.map((item) => item.url)).toEqual(before);

    expect(isPlayableAttachment(attachment("audio", "https://cdn.example/a.mp3"))).toBe(true);
    expect(isPlayableAttachment(attachment("video", "https://cdn.example/a.mp4"))).toBe(true);
    expect(isPlayableAttachment(attachment("hls_stream", "https://cdn.example/a.m3u8"))).toBe(true);
    expect(isPlayableAttachment(attachment("hls_stream", "http://127.0.0.1/a.m3u8"))).toBe(false);
    expect(isPlayableAttachment(attachment("hls_stream", "http://10.0.0.8/a.m3u8"))).toBe(false);
    expect(isPlayableAttachment(attachment("hls_stream", "https://localhost/a.m3u8"))).toBe(false);
    expect(isPlayableAttachment(attachment("hls_stream", "http://192.168.1.9/a.m3u8"))).toBe(false);
    expect(isPlayableAttachment(attachment("audio", "http://127.0.0.1/a.mp3"))).toBe(false);
    expect(isPlayableAttachment(attachment("video", "http://10.0.0.8/a.mp4"))).toBe(false);
    expect(isPlayableAttachment(attachment("audio", "javascript:alert(1)"))).toBe(false);
    expect(isPlayableAttachment(attachment("audio", "https://user:pass@cdn.example/a.mp3"))).toBe(false);
    expect(isPlayableAttachment(attachment("audio", "   "))).toBe(false);
    expect(isPlayableAttachment(attachment("image", "https://cdn.example/a.jpg"))).toBe(false);
    expect(isPlayableAttachment(attachment("attachment", "https://cdn.example/a.pdf"))).toBe(false);
    expect(isPlayableAttachment(attachment("video", "ftp://cdn.example/a.mp4"))).toBe(false);
  });

  it("preserves media_position_ms and snapshot read anchors when merging a body", () => {
    const anchor: ReadingCursor = {
      chapter_index: 3,
      block_index: 8,
      sentence_index: 12,
      scroll_ratio: 0.4,
      media_position_ms: 1_500,
    };
    const anchorBefore = { ...anchor };
    const built = mediaProgressCursor(anchor.media_position_ms ?? 0, 4_000);
    expect(anchor).toEqual(anchorBefore);
    expect(built).not.toBe(anchor);
    expect(built).toEqual({
      chapter_index: 0,
      block_index: 0,
      sentence_index: 0,
      scroll_ratio: 0.375,
      media_position_ms: 1_500,
    });
    expect(mediaProgressCursor(9_250, 20_000, anchor)).toEqual({
      chapter_index: 3,
      block_index: 8,
      sentence_index: 12,
      scroll_ratio: 0.4,
      media_position_ms: 9_250,
    });
    expect(anchor.block_index).toBe(8);
    expect(anchor.sentence_index).toBe(12);
    expect(mediaProgressCursor(90_123.9, 200_000)).toEqual({
      chapter_index: 0,
      block_index: 0,
      sentence_index: 0,
      scroll_ratio: 90_123 / 200_000,
      media_position_ms: 90_123,
    });
    expect(mediaProgressCursor(5_000, 1_000).scroll_ratio).toBe(1);
    expect(mediaProgressCursor(5_000, 1_000).media_position_ms).toBe(5_000);
    expect(mediaProgressCursor(-10, -4)).toEqual({
      chapter_index: 0,
      block_index: 0,
      sentence_index: 0,
      scroll_ratio: 0,
      media_position_ms: 0,
    });

    const snapshot = documentView({
      id: "doc_merge",
      title: "Snapshot",
      content_html: "<p>local</p>",
      plain_text: "local",
      state: readingState("doc_merge", {
        is_read: false,
        is_starred: true,
        read_later_at: 9,
        progress_observed_at: 50,
        cursor: anchor,
      }),
    });
    const fetched = documentView({
      id: "doc_merge",
      title: "Fetched",
      content_html: "<p>remote</p>",
      plain_text: "remote",
      state: readingState("doc_merge", {
        is_read: true,
        progress_observed_at: 80,
        cursor: {
          chapter_index: 0,
          block_index: 0,
          sentence_index: 0,
          scroll_ratio: 0,
          media_position_ms: 1,
        },
      }),
    });
    expect(documentHasReadableBody(snapshot)).toBe(true);
    expect(preferReadableDocument(snapshot, fetched)).toBe(snapshot);
    expect(snapshot.state.is_read).toBe(false);
    expect(snapshot.state.cursor).toEqual(anchorBefore);
    expect(fetched.state.is_read).toBe(true);
    expect(fetched.state.cursor?.block_index).toBe(0);

    const emptySnap = documentView({
      id: "doc_empty",
      title: "Empty",
      content_html: "   ",
      plain_text: "\n",
      state: readingState("doc_empty", {
        is_read: false,
        progress_observed_at: 50,
        cursor: anchor,
      }),
    });
    const sameStamp = documentView({
      id: "doc_empty",
      title: "Body",
      content_html: "<p>merged body</p>",
      plain_text: "merged body",
      state: readingState("doc_empty", {
        is_read: true,
        progress_observed_at: 50,
        cursor: {
          chapter_index: 9,
          block_index: 9,
          sentence_index: 9,
          scroll_ratio: 1,
          media_position_ms: 9,
        },
      }),
    });
    expect(documentHasReadableBody(emptySnap)).toBe(false);
    expect(documentHasReadableBody(null)).toBe(false);
    expect(documentHasReadableBody(undefined)).toBe(false);
    const merged = preferReadableDocument(emptySnap, sameStamp);
    expect(merged?.content_html).toBe("<p>merged body</p>");
    expect(merged?.state).toBe(emptySnap.state);
    expect(merged?.state.is_read).toBe(false);
    expect(merged?.state.cursor?.media_position_ms).toBe(1_500);
    expect(merged?.state.cursor?.block_index).toBe(8);
    expect(merged?.state.cursor?.sentence_index).toBe(12);
    expect(sameStamp.state.is_read).toBe(true);

    const newer = documentView({
      id: "doc_empty",
      title: "Newer",
      content_html: "<p>newer</p>",
      plain_text: "newer",
      state: readingState("doc_empty", { is_read: true, progress_observed_at: 51 }),
    });
    expect(preferReadableDocument(emptySnap, newer)).toBe(newer);
    expect(emptySnap.state.cursor).toEqual(anchorBefore);
    expect(emptySnap.state.is_read).toBe(false);
    expect(preferReadableDocument(null, null)).toBeNull();
    expect(preferReadableDocument(null, fetched)).toBe(fetched);
  });

  it("derives view mode as view_mode_override, then subscription.view_mode, then article", () => {
    const sub = subscription({ id: "sub_1", source_id: "src_1", view_mode: "gallery" });
    const overridden = documentView({ id: "doc_1", title: "Override", view_mode_override: "media" });
    const inherited = documentView({ id: "doc_2", title: "Inherited", view_mode_override: null });

    expect(resolveStreamViewMode(overridden.view_mode_override ?? null, sub.view_mode)).toBe("media");
    expect(resolveStreamViewMode(inherited.view_mode_override ?? null, sub.view_mode)).toBe("gallery");
    expect(resolveStreamViewMode(null, sub.view_mode)).toBe("gallery");
    expect(resolveStreamViewMode("article", "social")).toBe("article");
    expect(resolveStreamViewMode("briefing", undefined)).toBe("briefing");
    expect(resolveStreamViewMode(null, null)).toBe("article");
    expect(resolveStreamViewMode(null, undefined)).toBe("article");
    expect(overridden.state.is_read).toBe(false);
    expect(inherited.state.is_read).toBe(false);
  });

  it("dedupes stream pages, maps filters, and formats rank and confidence", () => {
    expect(STREAM_PAGE_LIMIT).toBe(40);
    const first = streamRow({ id: "a", title: "A" });
    const second = streamRow({ id: "b", title: "B" });
    const repeated = streamRow({ id: "a", title: "A later" });
    expect(dedupeStreamRows([first, second, repeated]).map((row) => row.title)).toEqual(["A", "B"]);
    expect(dedupeStreamRows([]).map((row) => row.id)).toEqual([]);
    expect(toStreamFilterKind("all")).toBe("all");
    expect(toStreamFilterKind("unread")).toBe("unread");
    expect(toStreamFilterKind("starred")).toBe("starred");
    expect(toStreamFilterKind("later")).toBe("read_later");
    expect(toStreamFilterKind("library")).toBe("library");
    expect(formatRerankScore(0.82)).toBe("重排 0.82");
    expect(formatRerankScore(1)).toBe("重排 1.00");
    expect(formatRerankScore(Number.NaN)).toBe("重排 —");
    expect(formatRerankScore(Number.POSITIVE_INFINITY)).toBe("重排 —");
    expect(formatConfidence(0.5)).toBe("50%");
    expect(formatConfidence(1)).toBe("100%");
    expect(formatConfidence(72)).toBe("72%");
    expect(formatConfidence(Number.NaN)).toBe("—");
  });
});

describe("MultiModalStreamPane views, folding, and keyboard access", () => {
  it("switches views, reranks, folds stories, and keeps gallery, forum, and playback callbacks free of read flags", async () => {
    const onSelect = vi.fn<(documentId: string) => void>();
    const onPlayMedia = vi.fn<(row: StreamRow, attachment: MediaAttachment) => void>();
    const onLoadMore = vi.fn();
    renderWithQuery(
      <InteractivePane rows={sampleRows()} hasMore onLoadMore={onLoadMore} onSelect={onSelect} onPlayMedia={onPlayMedia} />,
    );

    const viewGroup = screen.getByRole("group", { name: "视图模式" });
    for (const label of ["列表", "画廊", "串贴", "播客/媒体"]) {
      expect(within(viewGroup).getByRole("button", { name: label }).tagName).toBe("BUTTON");
    }
    expect(screen.getByRole("button", { name: "列表", pressed: true })).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "信息流列表" })).toBeInTheDocument();
    expect(screen.getAllByLabelText("未读")).toHaveLength(4);
    expect(screen.queryByText("重排 0.82")).not.toBeInTheDocument();
    expect(document.querySelector(".lumi-gallery-masonry")).toBeNull();

    focusAndPress("抗茧房重排");
    expect(screen.getByRole("button", { name: "抗茧房重排", pressed: true })).toBeInTheDocument();
    expect(screen.getByText("重排 0.82")).toBeInTheDocument();
    focusAndPress("时间序");
    expect(screen.getByRole("button", { name: "时间序", pressed: true })).toBeInTheDocument();
    expect(screen.queryByText("重排 0.82")).not.toBeInTheDocument();

    const collapseStories = screen.getByRole("button", { name: "折叠相似故事" });
    expect(collapseStories).toHaveAttribute("aria-pressed", "true");
    fireEvent.click(collapseStories);
    expect(collapseStories).toHaveAttribute("aria-pressed", "false");
    expect(screen.queryByRole("button", { name: "折叠相似报道 (+2 个来源)" })).not.toBeInTheDocument();
    fireEvent.click(collapseStories);
    expect(collapseStories).toHaveAttribute("aria-pressed", "true");

    const fold = screen.getByRole("button", { name: "折叠相似报道 (+2 个来源)" });
    fold.focus();
    expect(fold).toHaveFocus();
    expect(fold).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(fold);
    expect(fold).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByText("其他来源")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "阅读此报道" }));
    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(onSelect).toHaveBeenCalledWith("doc_peer");

    focusAndPress("画廊");
    expect(screen.getByRole("button", { name: "画廊", pressed: true })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "列表", pressed: false })).toBeInTheDocument();
    expect(document.querySelectorAll(".lumi-gallery-masonry img")).toHaveLength(1);
    expect(screen.getByText("+1 图")).toBeInTheDocument();
    for (const img of document.querySelectorAll(".lumi-gallery-masonry img")) {
      expect(img).toHaveAttribute("referrerpolicy", "no-referrer");
      expect(img.getAttribute("src") ?? "").toBe("https://cdn.example.com/one.jpg");
    }
    expect(screen.getAllByText("无预览图")).toHaveLength(3);

    fireEvent.click(screen.getByRole("button", { name: /楼主帖/ }));
    expect(await screen.findByText("图集预览")).toBeInTheDocument();
    expect(screen.getByText("1 / 2")).toBeInTheDocument();
    expect(screen.getByRole("img", { name: "楼主帖" })).toHaveAttribute("src", "https://cdn.example.com/one.jpg");
    fireEvent.keyDown(window, { key: "ArrowRight" });
    expect(screen.getByText("2 / 2")).toBeInTheDocument();
    expect(screen.getByRole("img", { name: "楼主帖" })).toHaveAttribute("src", "https://cdn.example.com/two.jpg");
    expect(screen.getByRole("img", { name: "楼主帖" })).toHaveAttribute("referrerpolicy", "no-referrer");
    fireEvent.keyDown(window, { key: "ArrowLeft" });
    expect(screen.getByText("1 / 2")).toBeInTheDocument();
    expect(onSelect).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "关闭图集" }));
    await waitFor(() => {
      expect(screen.queryByText("图集预览")).not.toBeInTheDocument();
    });
    expect(onSelect).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: /楼主帖/ }));
    fireEvent.click(await screen.findByRole("button", { name: "在精读视图打开" }));
    expect(onSelect).toHaveBeenCalledTimes(2);
    expect(onSelect).toHaveBeenLastCalledWith("doc_root");
    await waitFor(() => {
      expect(screen.queryByText("图集预览")).not.toBeInTheDocument();
    });

    focusAndPress("串贴");
    expect(screen.getByRole("button", { name: "串贴", pressed: true })).toBeInTheDocument();
    const collapseReplies = screen.getByRole("button", { name: "折叠回复" });
    collapseReplies.focus();
    expect(collapseReplies).toHaveFocus();
    expect(collapseReplies).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByText("回复摘要")).toBeInTheDocument();
    fireEvent.click(collapseReplies);
    expect(screen.getByRole("button", { name: "展开回复" })).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText("回复摘要")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "展开回复" }));
    expect(screen.getByText("回复摘要")).toBeInTheDocument();
    expect(onSelect).toHaveBeenCalledTimes(2);
    fireEvent.click(screen.getByRole("button", { name: /回复帖/ }));
    expect(onSelect).toHaveBeenLastCalledWith("doc_reply");

    focusAndPress("播客/媒体");
    expect(screen.getByRole("button", { name: "播客/媒体", pressed: true })).toBeInTheDocument();
    expect(screen.getByText("Episode 1")).toBeInTheDocument();
    expect(screen.queryByText("内网直播")).not.toBeInTheDocument();
    expect(screen.getAllByRole("button", { name: "播放音频/视频" })).toHaveLength(1);
    const selectsBeforePlay = onSelect.mock.calls.length;
    fireEvent.click(screen.getByRole("button", { name: "播放音频/视频" }));
    expect(onSelect).toHaveBeenCalledTimes(selectsBeforePlay);
    const play = onPlayMedia.mock.calls[0];
    expect(play?.[0]?.id).toBe("doc_pod");
    expect(play?.[0]?.isRead).toBe(false);
    expect(play?.[0]?.mediaPositionMs).toBe(45_000);
    expect(play?.[1]?.kind).toBe("audio");
    expect(play?.[1]?.url).toBe("https://cdn.example.com/episode.mp3");

    const more = screen.getByRole("button", { name: "加载更多" });
    more.focus();
    expect(more).toHaveFocus();
    fireEvent.click(more);
    expect(onLoadMore).toHaveBeenCalledTimes(1);
  });

  it("exposes loading, empty, and error states and a busy 加载更多 control", () => {
    const onLoadMore = vi.fn();
    const { rerender } = render(
      <MultiModalStreamPane {...paneProps({ loading: true, rows: sampleRows(), hasMore: true, onLoadMore })} />,
    );
    expect(screen.getByRole("status")).toHaveTextContent("正在加载信息流…");
    expect(screen.queryByText("楼主帖")).not.toBeInTheDocument();
    expect(screen.queryByText("当前筛选条件下暂无条目。")).not.toBeInTheDocument();

    rerender(
      <MultiModalStreamPane
        {...paneProps({
          rows: [],
          errorMessage: "信息流加载失败",
          hasMore: true,
          loadingMore: true,
          onLoadMore,
        })}
      />,
    );
    expect(screen.getByRole("alert")).toHaveTextContent("信息流加载失败");
    expect(screen.getByText("当前筛选条件下暂无条目。")).toBeInTheDocument();
    const busy = screen.getByRole("button", { name: "加载更多" });
    expect(busy).toBeDisabled();
    expect(busy).toHaveAttribute("aria-busy", "true");

    rerender(<MultiModalStreamPane {...paneProps({ rows: [], hasMore: true, onLoadMore })} />);
    const ready = screen.getByRole("button", { name: "加载更多" });
    expect(ready).toBeEnabled();
    ready.focus();
    expect(ready).toHaveFocus();
    fireEvent.click(ready);
    expect(onLoadMore).toHaveBeenCalledTimes(1);
  });
});

describe("DiscoveryCaptureModal catalog, validation, and subscribe methods", () => {
  it("loads built-in site catalog templates into the declarative rule form", async () => {
    const sspaiRule = captureRule({
      list_url: "https://sspai.com",
      item_selector: ".article-card",
      title_selector: ".title",
      image_selector: "img",
      max_items: 12,
    });
    const v2exRule = captureRule({
      list_url: "https://v2ex.com",
      item_selector: ".cell",
      title_selector: ".title",
      link_selector: "a",
      use_json_ld: true,
      max_items: 18,
    });
    const catalog: SiteCatalogEntry[] = [
      {
        id: "tpl_sspai",
        name: "少数派",
        domain_pattern: "sspai.com",
        description: "少数派首页",
        recommended_view_mode: "article",
        default_rule: sspaiRule,
      },
      {
        id: "tpl_v2ex",
        name: "V2EX",
        domain_pattern: "v2ex.com",
        description: "V2EX 主题",
        recommended_view_mode: "social",
        default_rule: v2exRule,
      },
    ];
    const subscribeCapture = vi.fn().mockResolvedValue(subscribed("V2EX", "src_v2ex"));
    const { onSubscribed } = renderDiscovery(
      createTransport({
        listSiteCatalog: vi.fn().mockResolvedValue(catalog),
        subscribeCapture,
      }),
      { initialTab: "capture" },
    );

    fireEvent.click(await screen.findByRole("button", { name: "少数派" }));
    expect(screen.getByLabelText("列表页 URL")).toHaveValue("https://sspai.com");
    expect(screen.getByLabelText("条目选择器")).toHaveValue(".article-card");
    expect(screen.getByLabelText("标题选择器")).toHaveValue(".title");
    expect(screen.getByLabelText("抓取源名称（选填）")).toHaveValue("少数派");
    expect(screen.getByLabelText("最大条目数")).toHaveProperty("value", "12");
    expect(screen.getByRole("checkbox", { name: "使用 JSON-LD" })).not.toBeChecked();

    fireEvent.click(screen.getByRole("button", { name: "V2EX" }));
    expect(screen.getByLabelText("列表页 URL")).toHaveValue("https://v2ex.com");
    expect(screen.getByLabelText("条目选择器")).toHaveValue(".cell");
    expect(screen.getByLabelText("链接选择器")).toHaveValue("a");
    expect(screen.getByLabelText("抓取源名称（选填）")).toHaveValue("V2EX");
    expect(screen.getByLabelText("最大条目数")).toHaveProperty("value", "18");
    expect(screen.getByRole("checkbox", { name: "使用 JSON-LD" })).toBeChecked();

    fireEvent.click(screen.getByRole("button", { name: "订阅网页抓取源" }));
    await waitFor(() => {
      expect(subscribeCapture).toHaveBeenCalledWith({
        rule: v2exRule,
        catalog_id: "tpl_v2ex",
        title: "V2EX",
        folder: "默认分组",
        view_mode: "social",
      });
    });
    expect(onSubscribed).toHaveBeenCalledTimes(1);
  });

  it("shows accessible alerts when discovery, preview, or the catalog fails", async () => {
    const discoverSite = vi
      .fn()
      .mockRejectedValueOnce(new Error("站点探测失败"))
      .mockRejectedValueOnce("offline");
    const previewCapture = vi.fn().mockRejectedValue(new Error("预览抓取失败"));
    renderDiscovery(createTransport({ discoverSite, previewCapture }));

    const discoverTab = await screen.findByRole("tab", { name: "智能探测站点" });
    expect(discoverTab).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("tablist", { name: "订阅方式" })).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("站点 URL"), { target: { value: "https://news.example" } });
    fireEvent.click(screen.getByRole("button", { name: "智能探测站点" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("站点探测失败");
    expect(screen.queryByText("rsshub_bridge")).not.toBeInTheDocument();
    expect(screen.getByText("新增订阅源与视图绑定")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "智能探测站点" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("未知错误");
    expect(screen.getByRole("button", { name: "智能探测站点" })).toBeEnabled();

    fireEvent.click(screen.getByRole("tab", { name: "声明式 CSS 网页抓取" }));
    fireEvent.change(await screen.findByLabelText("列表页 URL"), {
      target: { value: "https://news.example/list" },
    });
    fireEvent.click(screen.getByRole("button", { name: "在线预览抓取" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("预览抓取失败");
    expect(screen.getByLabelText("列表页 URL")).toHaveValue("https://news.example/list");
    expect(screen.getByLabelText("条目选择器")).toHaveValue("article");
    expect(screen.getByText("新增订阅源与视图绑定")).toBeInTheDocument();

    cleanup();
    renderDiscovery(
      createTransport({
        listSiteCatalog: vi.fn().mockRejectedValue(new Error("模板目录不可用")),
      }),
      { initialTab: "capture" },
    );
    expect(await screen.findByRole("alert")).toHaveTextContent("模板目录不可用");
    expect(screen.getByLabelText("条目选择器")).toHaveValue("article");
    expect(screen.getByText("新增订阅源与视图绑定")).toBeInTheDocument();
  });

  it("shows accessible alerts when discovery or preview is unavailable", async () => {
    renderDiscovery(createTransport());
    fireEvent.change(await screen.findByLabelText("站点 URL"), {
      target: { value: "https://news.example" },
    });
    fireEvent.click(screen.getByRole("button", { name: "智能探测站点" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("当前环境未提供站点探测");
    expect(screen.getByText("新增订阅源与视图绑定")).toBeInTheDocument();

    cleanup();
    renderDiscovery(createTransport(), { initialTab: "capture" });
    fireEvent.change(await screen.findByLabelText("列表页 URL"), {
      target: { value: "https://news.example/list" },
    });
    fireEvent.click(screen.getByRole("button", { name: "在线预览抓取" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("当前环境未提供抓取预览");
    expect(screen.getByLabelText("列表页 URL")).toHaveValue("https://news.example/list");
    expect(screen.getByLabelText("条目选择器")).toHaveValue("article");
  });

  it("blocks invalid declarative rules before calling preview", async () => {
    const previewCapture = vi.fn();
    renderDiscovery(createTransport({ previewCapture }), { initialTab: "capture" });

    fireEvent.click(await screen.findByRole("button", { name: "在线预览抓取" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("请填写列表页 URL 和条目选择器");

    fireEvent.change(screen.getByLabelText("列表页 URL"), { target: { value: "https://news.example/list" } });
    fireEvent.change(screen.getByLabelText("最大条目数"), { target: { value: "0" } });
    fireEvent.click(screen.getByRole("button", { name: "在线预览抓取" }));
    expect(screen.getByRole("alert")).toHaveTextContent("最大条目数需在 1 到 100 之间");

    fireEvent.change(screen.getByLabelText("最大条目数"), { target: { value: "101" } });
    fireEvent.click(screen.getByRole("button", { name: "在线预览抓取" }));
    expect(screen.getByRole("alert")).toHaveTextContent("最大条目数需在 1 到 100 之间");

    fireEvent.change(screen.getByLabelText("最大条目数"), { target: { value: "10" } });
    fireEvent.change(screen.getByLabelText("条目选择器"), { target: { value: "   " } });
    fireEvent.click(screen.getByRole("button", { name: "在线预览抓取" }));
    expect(screen.getByRole("alert")).toHaveTextContent("请填写列表页 URL 和条目选择器");
    expect(previewCapture).not.toHaveBeenCalled();
    expect(screen.getByText("新增订阅源与视图绑定")).toBeInTheDocument();
  });

  it("subscribes an rsshub_bridge candidate and a declarative_heuristic capture candidate", async () => {
    const heuristicRule = captureRule({
      list_url: "https://forum.example/latest",
      item_selector: "article.thread",
      title_selector: "h2",
      link_selector: "a",
      max_items: 16,
    });
    const rsshub: DiscoveryCandidate = {
      id: "cand_rsshub",
      method: "rsshub_bridge",
      title: "桥接时间线",
      description: "RSSHub 桥接",
      confidence: 1,
      recommended_view_mode: "media",
      source_kind: "website_cms",
      feed_url: "https://rsshub.example.com/twitter/user/nasa",
      site_url: "https://news.example/portal",
      capture_rule: null,
      catalog_id: null,
      sample_count: 8,
    };
    const heuristic: DiscoveryCandidate = {
      id: "cand_heuristic",
      method: "declarative_heuristic",
      title: "启发式论坛",
      description: "声明式列表",
      confidence: 0.5,
      recommended_view_mode: "social",
      source_kind: "web_capture",
      feed_url: null,
      site_url: "https://forum.example",
      capture_rule: heuristicRule,
      catalog_id: "catalog_forum",
      sample_count: 5,
    };
    const discoverSite = vi.fn().mockResolvedValue({
      normalized_site_url: "https://news.example/portal",
      page_title: "News",
      candidates: [rsshub, heuristic],
    });
    const subscribeSource = vi.fn().mockResolvedValue(subscribed("桥接时间线", "src_bridge"));
    const subscribeCapture = vi.fn().mockResolvedValue(subscribed("启发式论坛", "src_forum"));
    const { onSubscribed } = renderDiscovery(
      createTransport({ discoverSite, subscribeSource, subscribeCapture }),
    );

    expect(await screen.findByRole("button", { name: "智能探测站点" })).toBeDisabled();
    fireEvent.change(screen.getByLabelText("站点 URL"), {
      target: { value: "  https://news.example/portal  " },
    });
    fireEvent.change(screen.getByLabelText("RSSHub 基址（可选）"), {
      target: { value: "  https://rsshub.example.com  " },
    });
    expect(screen.getByRole("button", { name: "智能探测站点" })).toBeEnabled();
    fireEvent.click(screen.getByRole("button", { name: "智能探测站点" }));

    expect(await screen.findByText("已探测 《News》，找到 2 个候选")).toBeInTheDocument();
    await waitFor(() => {
      expect(discoverSite).toHaveBeenCalledWith({
        url: "https://news.example/portal",
        rsshub_base_url: "https://rsshub.example.com",
      });
    });
    expect(screen.getByText("rsshub_bridge")).toBeInTheDocument();
    expect(screen.getByText("declarative_heuristic")).toBeInTheDocument();
    expect(screen.getByText("置信度 100%")).toBeInTheDocument();
    expect(screen.getByText("置信度 50%")).toBeInTheDocument();
    expect(screen.getByText("样本 8")).toBeInTheDocument();
    expect(screen.getByText("样本 5")).toBeInTheDocument();
    expect(screen.getByText("推荐视图 media")).toBeInTheDocument();
    expect(screen.getByText("推荐视图 social")).toBeInTheDocument();

    fireEvent.change(screen.getByLabelText("所属分组目录"), { target: { value: "桥接分组" } });
    fireEvent.click(screen.getByRole("button", { name: "直接订阅此源" }));
    await waitFor(() => {
      expect(subscribeSource).toHaveBeenCalledWith({
        feed_url: "https://rsshub.example.com/twitter/user/nasa",
        title: "桥接时间线",
        folder: "桥接分组",
        view_mode: "media",
      });
    });

    fireEvent.click(screen.getByRole("button", { name: "载入抓取规则" }));
    expect(await screen.findByLabelText("条目选择器")).toHaveValue("article.thread");
    expect(screen.getByLabelText("列表页 URL")).toHaveValue("https://forum.example/latest");
    expect(screen.getByLabelText("抓取源名称（选填）")).toHaveValue("启发式论坛");

    const discoverTab = screen.getByRole("tab", { name: "智能探测站点" });
    discoverTab.focus();
    expect(discoverTab).toHaveFocus();
    fireEvent.click(discoverTab);
    expect(discoverTab).toHaveAttribute("aria-selected", "true");
    fireEvent.change(screen.getByLabelText("所属分组目录"), { target: { value: "抓取分组" } });
    fireEvent.click(screen.getByRole("button", { name: "直接订阅网页规则" }));
    await waitFor(() => {
      expect(subscribeCapture).toHaveBeenCalledWith({
        rule: heuristicRule,
        catalog_id: "catalog_forum",
        title: "启发式论坛",
        folder: "抓取分组",
        view_mode: "social",
      });
    });
    expect(subscribeSource).toHaveBeenCalledTimes(1);
    expect(onSubscribed).toHaveBeenCalledTimes(2);
  });
});

describe("FilterRulesModal quarantine, multi-condition builder, and apply", () => {
  it("renders quarantined remote rules, deletes one, and applies rules to existing articles", async () => {
    const committed: DomainCommand[][] = [];
    const rules = [
      filterRule({ id: "rule_mute", name: "静音广告" }),
      filterRule({
        id: "rule_bad",
        name: "坏正则",
        priority: 4,
        scope: { kind: "folder", folder: "隔离区" },
        match_mode: "any",
        validation_state: "invalid",
        invalid_reason: "正则未通过隔离校验",
        conditions: [{ field: "title", operator: "matches_regex", value: "(", case_sensitive: false }],
        actions: { mark_read: null, star: null, read_later: null, override_view_mode: null },
      }),
    ];
    const applyFilterRules = vi.fn().mockResolvedValue({
      evaluated_documents: 8,
      matched_documents: 3,
      applied_commands: 5,
      head_seq: 12,
    });
    const commitEvents = vi.fn(async (commands: DomainCommand[]) => {
      committed.push(commands);
      return { head_seq: 9, applied_events: [] };
    });
    const { onChanged } = renderFilters(
      createTransport({
        commitEvents,
        listFilterRules: vi.fn().mockResolvedValue(rules),
        applyFilterRules,
      }),
      { fallbackRules: [filterRule({ id: "rule_local", name: "仅本地回退" })] },
    );

    expect(await screen.findByText("坏正则")).toBeInTheDocument();
    expect(screen.queryByText("仅本地回退")).not.toBeInTheDocument();
    expect(screen.getByText("静音广告")).toBeInTheDocument();
    expect(screen.getByText("valid")).toBeInTheDocument();
    expect(screen.getByText("invalid")).toHaveAttribute("title", "正则未通过隔离校验");
    expect(screen.getByText("正则未通过隔离校验")).toBeInTheDocument();
    expect(screen.getByText("优先级 4 · 范围 分组：隔离区 · 匹配 任一条件")).toBeInTheDocument();
    expect(screen.getByText(/title matches_regex/)).toBeInTheDocument();
    expect(screen.getByText("动作：无动作")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "删除规则 坏正则" }));
    await waitFor(() => {
      expect(committed.flat()).toContainEqual({ op: "delete_filter_rule", id: "rule_bad" });
    });

    fireEvent.click(screen.getByRole("button", { name: "立即对现有文章执行规则" }));
    await waitFor(() => {
      expect(applyFilterRules).toHaveBeenCalledWith({ rule_ids: null });
    });
    expect(await screen.findByText("已评估 8 篇，匹配 3 篇，已应用 5 条")).toBeInTheDocument();
    expect(onChanged).toHaveBeenCalledTimes(2);
    expect(screen.getByText("过滤规则")).toBeInTheDocument();
  });

  it("builds an any-match rule for a folder and another for selected sources", async () => {
    const committed: DomainCommand[][] = [];
    const commitEvents = vi.fn(async (commands: DomainCommand[]) => {
      committed.push(commands);
      return { head_seq: 8, applied_events: [] };
    });
    const { onChanged } = renderFilters(createTransport({ commitEvents }));

    expect(await screen.findByText("还没有过滤规则")).toBeInTheDocument();
    submitRuleForm();
    expect(await screen.findByRole("alert")).toHaveTextContent("请填写规则名称");

    fireEvent.change(screen.getByLabelText("规则名称"), { target: { value: "  跨源稍后读  " } });
    fireEvent.change(screen.getByLabelText("优先级"), { target: { value: "nope" } });
    submitRuleForm();
    expect(screen.getByRole("alert")).toHaveTextContent("请填写数字优先级");

    fireEvent.change(screen.getByLabelText("优先级"), { target: { value: "15" } });
    submitRuleForm();
    expect(screen.getByRole("alert")).toHaveTextContent("请填写条件值");
    expect(commitEvents).not.toHaveBeenCalled();

    fireEvent.change(screen.getByLabelText("作用范围"), { target: { value: "folder" } });
    fireEvent.change(screen.getByLabelText("分组名称"), { target: { value: "  技术周报  " } });
    fireEvent.change(screen.getByLabelText("匹配模式"), { target: { value: "any" } });
    fireEvent.change(screen.getByLabelText("匹配字段"), { target: { value: "title" } });
    fireEvent.change(screen.getByLabelText("匹配运算符"), { target: { value: "contains" } });
    fireEvent.change(screen.getByLabelText("条件值"), { target: { value: "周报" } });
    fireEvent.click(screen.getByRole("button", { name: "添加条件" }));
    fireEvent.change(screen.getByLabelText("匹配字段 2"), { target: { value: "summary" } });
    fireEvent.change(screen.getByLabelText("匹配运算符 2"), { target: { value: "matches_regex" } });
    fireEvent.change(screen.getByLabelText("条件值 2"), { target: { value: "rust|go" } });
    fireEvent.click(screen.getByRole("checkbox", { name: "区分大小写 2" }));
    fireEvent.change(screen.getByLabelText("星标动作"), { target: { value: "yes" } });
    fireEvent.change(screen.getByLabelText("稍后读动作"), { target: { value: "yes" } });
    fireEvent.change(screen.getByLabelText("覆盖视图"), { target: { value: "media" } });
    submitRuleForm();

    await waitFor(() => {
      expect(screen.getByLabelText("规则名称")).toHaveValue("");
    });
    const folderRule = upsertNamed(committed, "跨源稍后读");
    expect(folderRule.id).toMatch(/^rule_/);
    expect(folderRule.enabled).toBe(true);
    expect(folderRule.priority).toBe(15);
    expect(folderRule.scope).toEqual({ kind: "folder", folder: "技术周报" });
    expect(folderRule.match_mode).toBe("any");
    expect(folderRule.conditions).toEqual([
      { field: "title", operator: "contains", value: "周报", case_sensitive: false },
      { field: "summary", operator: "matches_regex", value: "rust|go", case_sensitive: true },
    ]);
    expect(folderRule.actions).toEqual({
      mark_read: null,
      star: true,
      read_later: true,
      override_view_mode: "media",
    });

    fireEvent.change(screen.getByLabelText("作用范围"), { target: { value: "sources" } });
    fireEvent.change(screen.getByLabelText("规则名称"), { target: { value: "指定源星标" } });
    submitRuleForm();
    expect(screen.getByRole("alert")).toHaveTextContent("请选择至少一个订阅源");
    fireEvent.click(screen.getByRole("checkbox", { name: "源 Example" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "源 另一来源" }));
    submitRuleForm();
    expect(screen.getByRole("alert")).toHaveTextContent("请填写条件值");

    fireEvent.change(screen.getByLabelText("匹配字段"), { target: { value: "title" } });
    fireEvent.change(screen.getByLabelText("匹配运算符"), { target: { value: "contains" } });
    fireEvent.change(screen.getByLabelText("条件值"), { target: { value: "赞助" } });
    fireEvent.click(screen.getByRole("button", { name: "添加条件" }));
    fireEvent.change(screen.getByLabelText("匹配字段 2"), { target: { value: "url" } });
    fireEvent.change(screen.getByLabelText("匹配运算符 2"), { target: { value: "matches_regex" } });
    fireEvent.change(screen.getByLabelText("条件值 2"), { target: { value: "tracker" } });
    fireEvent.click(screen.getByRole("checkbox", { name: "区分大小写 2" }));
    submitRuleForm();

    await waitFor(() => {
      expect(upsertNamed(committed, "指定源星标").scope).toEqual({
        kind: "sources",
        source_ids: ["src_example", "src_other"],
      });
    });
    const sourceRule = upsertNamed(committed, "指定源星标");
    expect(sourceRule.id).toMatch(/^rule_/);
    expect(sourceRule.priority).toBe(15);
    expect(sourceRule.match_mode).toBe("any");
    expect(sourceRule.conditions).toEqual([
      { field: "title", operator: "contains", value: "赞助", case_sensitive: false },
      { field: "url", operator: "matches_regex", value: "tracker", case_sensitive: true },
    ]);
    expect(sourceRule.actions).toEqual({
      mark_read: null,
      star: true,
      read_later: true,
      override_view_mode: "media",
    });
    expect(onChanged).toHaveBeenCalledTimes(2);
  });

  it("shows an accessible alert when applyFilterRules is unavailable", async () => {
    renderFilters(createTransport());
    expect(await screen.findByText("还没有过滤规则")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "立即对现有文章执行规则" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("当前环境未提供规则执行");
    expect(screen.getByText("过滤规则")).toBeInTheDocument();
  });
});

describe("useUiStore M2 slices", () => {
  it("transitions sort, story folding, view mode, and media playback without a read flag", () => {
    expect(useUiStore.getState().sortMode).toBe("chronological");
    expect(useUiStore.getState().collapseStories).toBe(true);
    expect(useUiStore.getState().viewModeFilter).toBeNull();
    expect(useUiStore.getState().activeMedia).toBeNull();

    const playback = {
      documentId: "doc_pod",
      documentTitle: "播客一集",
      sourceTitle: "Pod",
      attachment: attachment("audio", "https://cdn.example.com/episode.mp3", { title: "Episode 1" }),
      initialPositionMs: 45_000,
    };
    useUiStore.getState().setSortMode("anti_bubble");
    useUiStore.getState().setCollapseStories(false);
    useUiStore.getState().setViewModeFilter("gallery");
    useUiStore.getState().setActiveMedia(playback);
    useUiStore.getState().setActiveSentenceIndex(4);
    useUiStore.getState().selectDocument("doc_keep");

    const state = useUiStore.getState();
    expect(state.sortMode).toBe("anti_bubble");
    expect(state.collapseStories).toBe(false);
    expect(state.viewModeFilter).toBe("gallery");
    expect(state.activeMedia).toEqual(playback);
    expect(state.selectedDocId).toBe("doc_keep");
    expect(state.activeSentenceIndex).toBe(0);
    expect(state).not.toHaveProperty("is_read");
    expect(state).not.toHaveProperty("isRead");

    useUiStore.getState().setActiveMedia(null);
    expect(useUiStore.getState().activeMedia).toBeNull();
    useUiStore.getState().setActiveMedia(playback);
    expect(useUiStore.getState().activeMedia?.initialPositionMs).toBe(45_000);
    expect(useUiStore.getState().sortMode).toBe("anti_bubble");
  });

  it("resets stream sort, collapse, view mode, and playback between tests", () => {
    expect(useUiStore.getState().sortMode).toBe("chronological");
    expect(useUiStore.getState().collapseStories).toBe(true);
    expect(useUiStore.getState().viewModeFilter).toBeNull();
    expect(useUiStore.getState().activeMedia).toBeNull();
    expect(useUiStore.getState().selectedDocId).toBeNull();

    useUiStore.getState().setSortMode("anti_bubble");
    useUiStore.getState().setCollapseStories(false);
    useUiStore.getState().setViewModeFilter("social");
    useUiStore.getState().setActiveMedia({
      documentId: "doc_pod",
      documentTitle: "播客一集",
      sourceTitle: null,
      attachment: attachment("audio", "https://cdn.example.com/episode.mp3"),
      initialPositionMs: 1_000,
    });
    resetUi();
    expect(useUiStore.getState().sortMode).toBe("chronological");
    expect(useUiStore.getState().collapseStories).toBe(true);
    expect(useUiStore.getState().viewModeFilter).toBeNull();
    expect(useUiStore.getState().activeMedia).toBeNull();
    expect(useUiStore.getState().filter).toBe("all");
  });
});

describe("App multi-modal reading and honest state", () => {
  it("pages with a stream cursor, switches views, and never marks gallery, forum, or playback reads", async () => {
    const podCursor: ReadingCursor = {
      chapter_index: 2,
      block_index: 6,
      sentence_index: 11,
      scroll_ratio: 0.2,
      media_position_ms: 45_000,
    };
    const podCursorBefore = { ...podCursor };
    const galleryImages = [image("https://cdn.example.com/one.jpg"), image("https://cdn.example.com/two.jpg")];
    const episode = attachment("audio", "https://cdn.example.com/episode.mp3", {
      title: "Episode 1",
      mime_type: "audio/mpeg",
      duration_secs: 200,
    });
    const rootDoc = documentView({
      id: "doc_root",
      title: "楼主帖",
      author: "Ada",
      summary: "根帖摘要",
      content_html: "<p>楼主正文</p>",
      plain_text: "楼主正文",
      published_at: 300,
      attachments: galleryImages,
    });
    const replyDoc = documentView({
      id: "doc_reply",
      title: "回复帖",
      author: "Bea",
      summary: "回复摘要",
      content_html: "<p>回复正文</p>",
      plain_text: "回复正文",
      published_at: 280,
      thread_parent_id: "doc_root",
    });
    const podDoc = documentView({
      id: "doc_pod",
      title: "播客一集",
      summary: "节目说明",
      content_html: "<p>节目说明</p>",
      plain_text: "节目说明",
      published_at: 200,
      attachments: [episode],
      state: readingState("doc_pod", { progress_observed_at: 80, cursor: podCursor }),
    });
    const peer = documentView({
      id: "doc_peer",
      title: "相似报道标题",
      source_id: "src_b",
      author: "Bea",
      summary: "跨来源摘要",
      content_html: "<p>跨来源正文</p>",
      plain_text: "跨来源正文",
      canonical_url: "https://other.example/p",
    });
    const snapshot = workspace({ documents: [rootDoc, replyDoc, podDoc] });
    const cluster = {
      cluster_id: "cluster_1",
      duplicate_count: 2,
      duplicates: [
        {
          document_id: "doc_peer",
          source_id: "src_b",
          source_title: "其他来源",
          title: "相似报道标题",
          canonical_url: "https://other.example/p",
          published_at: 90,
        },
      ],
    };
    const queryDocumentStream = vi.fn(async (req: DocumentStreamQuery): Promise<DocumentStreamPage> => {
      const score = req.sort_mode === "anti_bubble" ? 0.82 : null;
      if (req.cursor) {
        return {
          items: [
            streamItem({ id: "doc_root", title: "楼主帖重复标题", published_at: 300 }),
            streamItem({ id: "doc_extra", title: "第二页独有", published_at: 100 }),
          ],
          next_cursor: null,
          total_matching: 4,
          head_seq: 4,
        };
      }
      return {
        items: [
          streamItem({
            id: "doc_root",
            title: "楼主帖",
            author: "Ada",
            summary: "根帖摘要",
            source_title: "图集源",
            published_at: 300,
            attachments: galleryImages,
            story_cluster: cluster,
            rerank_score: score,
          }),
          streamItem({
            id: "doc_reply",
            title: "回复帖",
            author: "Bea",
            summary: "回复摘要",
            published_at: 280,
            thread_parent_id: "doc_root",
          }),
          streamItem({
            id: "doc_pod",
            title: "播客一集",
            summary: "节目说明",
            published_at: 200,
            attachments: [episode],
            state: readingState("doc_pod", { progress_observed_at: 80, cursor: podCursor }),
          }),
        ],
        next_cursor: { published_at: 280, document_id: "doc_reply", offset: null },
        total_matching: 4,
        head_seq: 4,
      };
    });
    const getDocument = vi.fn(async (documentId: string) => (documentId === "doc_peer" ? peer : null));
    const commitEvents = vi.fn(async (_commands: DomainCommand[]) => ({ head_seq: 6, applied_events: [] }));

    const expectStillUnread = (allowHidden = false): void => {
      const reader = screen.getByRole("main", { name: "精读阅读器", hidden: allowHidden });
      expect(within(reader).getByRole("button", { name: "标为已读", hidden: allowHidden })).toBeInTheDocument();
      expect(
        within(reader).queryByRole("button", { name: "✓ 已读（设为未读）", hidden: allowHidden }),
      ).not.toBeInTheDocument();
      expect(commitEvents).not.toHaveBeenCalled();
    };

    renderWithQuery(
      <App
        transport={createTransport({
          commitEvents,
          queryDocumentStream,
          getDocument,
          getWorkspace: vi.fn().mockResolvedValue(snapshot),
        })}
      />,
    );

    expect(await screen.findByRole("heading", { name: "楼主帖" })).toBeInTheDocument();
    expect(await screen.findByText("快流筛选 (3)")).toBeInTheDocument();
    expect(screen.getAllByLabelText("未读")).toHaveLength(3);
    expectStillUnread();
    expect(getDocument).not.toHaveBeenCalled();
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

    fireEvent.click(screen.getByRole("button", { name: "加载更多" }));
    expect(await screen.findByRole("button", { name: /第二页独有/ })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /楼主帖重复标题/ })).not.toBeInTheDocument();
    expect(screen.getAllByRole("button", { name: /楼主帖/ })).toHaveLength(1);
    expect(screen.getAllByLabelText("未读")).toHaveLength(4);
    expect(screen.getByText("快流筛选 (4)")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "加载更多" })).not.toBeInTheDocument();
    expect(queryDocumentStream).toHaveBeenCalledWith(
      expect.objectContaining({
        cursor: { published_at: 280, document_id: "doc_reply", offset: null },
        limit: 40,
      }),
    );
    expectStillUnread();

    fireEvent.click(screen.getByRole("button", { name: "抗茧房重排" }));
    expect(await screen.findByText("重排 0.82")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /第二页独有/ })).not.toBeInTheDocument();
    expect(screen.getByText("快流筛选 (3)")).toBeInTheDocument();
    expect(queryDocumentStream).toHaveBeenCalledWith(expect.objectContaining({ sort_mode: "anti_bubble" }));

    fireEvent.click(screen.getByRole("button", { name: "时间序" }));
    await waitFor(() => {
      expect(queryDocumentStream).toHaveBeenCalledWith(
        expect.objectContaining({ sort_mode: "chronological", collapse_stories: true }),
      );
      expect(screen.getByRole("button", { name: /楼主帖/ })).toBeInTheDocument();
      expect(screen.queryByText("重排 0.82")).not.toBeInTheDocument();
    });
    expect(screen.getByRole("button", { name: "时间序", pressed: true })).toBeInTheDocument();

    const fold = screen.getByRole("button", { name: "折叠相似报道 (+2 个来源)" });
    fold.focus();
    expect(fold).toHaveFocus();
    expect(fold).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(fold);
    expect(fold).toHaveAttribute("aria-expanded", "true");
    fireEvent.click(screen.getByRole("button", { name: "阅读此报道" }));
    expect(await screen.findByRole("heading", { name: "相似报道标题" })).toBeInTheDocument();
    expect(screen.getByText("跨来源正文")).toBeInTheDocument();
    expect(getDocument).toHaveBeenCalledWith("doc_peer");
    expect(peer.state.is_read).toBe(false);
    expectStillUnread();

    fireEvent.click(screen.getByRole("button", { name: "折叠相似故事" }));
    await waitFor(() => {
      expect(queryDocumentStream).toHaveBeenCalledWith(expect.objectContaining({ collapse_stories: false }));
      expect(screen.getByRole("button", { name: /楼主帖/ })).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: /折叠相似报道/ })).not.toBeInTheDocument();
    });
    expect(screen.getByRole("button", { name: "折叠相似故事", pressed: false })).toBeInTheDocument();

    const gallery = screen.getByRole("button", { name: "画廊" });
    gallery.focus();
    expect(gallery).toHaveFocus();
    fireEvent.click(gallery);
    await waitFor(() => {
      expect(document.querySelector(".lumi-gallery-masonry")).not.toBeNull();
    });
    expect(screen.getByRole("button", { name: "画廊", pressed: true })).toBeInTheDocument();
    expect(document.querySelectorAll(".lumi-gallery-masonry img")).toHaveLength(1);
    expect(screen.getByText("+1 图")).toBeInTheDocument();
    for (const img of document.querySelectorAll(".lumi-gallery-masonry img")) {
      expect(img).toHaveAttribute("referrerpolicy", "no-referrer");
      expect(img.getAttribute("src") ?? "").toBe("https://cdn.example.com/one.jpg");
    }

    fireEvent.click(screen.getByRole("button", { name: /楼主帖/ }));
    expect(await screen.findByText("图集预览")).toBeInTheDocument();
    expect(screen.getByText("1 / 2")).toBeInTheDocument();
    fireEvent.keyDown(window, { key: "ArrowRight" });
    expect(screen.getByText("2 / 2")).toBeInTheDocument();
    expect(screen.getByRole("img", { name: "楼主帖" })).toHaveAttribute("src", "https://cdn.example.com/two.jpg");
    fireEvent.keyDown(window, { key: "ArrowLeft" });
    expect(screen.getByText("1 / 2")).toBeInTheDocument();
    expectStillUnread(true);
    expect(screen.getByRole("heading", { name: "相似报道标题", hidden: true })).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "关闭图集" }));
    await waitFor(() => {
      expect(screen.queryByText("图集预览")).not.toBeInTheDocument();
    });
    expectStillUnread();

    fireEvent.click(screen.getByRole("button", { name: /楼主帖/ }));
    fireEvent.click(await screen.findByRole("button", { name: "在精读视图打开" }));
    expect(await screen.findByRole("heading", { name: "楼主帖" })).toBeInTheDocument();
    expectStillUnread();

    fireEvent.click(screen.getByRole("button", { name: "串贴" }));
    const collapseReplies = await screen.findByRole("button", { name: "折叠回复" });
    expect(collapseReplies).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByText("回复摘要")).toBeInTheDocument();
    collapseReplies.focus();
    fireEvent.click(collapseReplies);
    expect(screen.getByRole("button", { name: "展开回复" })).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText("回复摘要")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "展开回复" }));
    expect(screen.getByText("回复摘要")).toBeInTheDocument();
    expectStillUnread();
    fireEvent.click(screen.getByRole("button", { name: /回复帖/ }));
    expect(await screen.findByRole("heading", { name: "回复帖" })).toBeInTheDocument();
    expectStillUnread();

    fireEvent.click(screen.getByRole("button", { name: "播客/媒体" }));
    const stream = screen.getByRole("region", { name: "信息流列表" });
    fireEvent.click(await within(stream).findByRole("button", { name: "播放音频/视频" }));
    const player = await screen.findByRole("region", { name: "媒体播放栏" });
    expect(within(player).getByText(/00:45/)).toBeInTheDocument();
    expect(await screen.findByRole("heading", { name: "播客一集" })).toBeInTheDocument();
    expectStillUnread();
    expect(useUiStore.getState().activeMedia?.documentId).toBe("doc_pod");
    expect(useUiStore.getState().activeMedia?.initialPositionMs).toBe(45_000);
    expect(useUiStore.getState().selectedDocId).toBe("doc_pod");
    expect(podDoc.state.is_read).toBe(false);
    expect(podDoc.state.cursor).toEqual(podCursorBefore);
    expect(podCursor).toEqual(podCursorBefore);
    expect(rootDoc.state.is_read).toBe(false);
    expect(replyDoc.state.is_read).toBe(false);
    expect(peer.state.is_read).toBe(false);
    expect(commitEvents).not.toHaveBeenCalled();
  });

  it("prefers the subscription view mode until an explicit view override", async () => {
    const commitEvents = vi.fn().mockResolvedValue({ head_seq: 4, applied_events: [] });
    const queryDocumentStream = vi.fn(async (): Promise<DocumentStreamPage> => ({
      items: [
        streamItem({
          id: "doc_forum",
          title: "社区帖",
          effective_view_mode: "article",
        }),
      ],
      next_cursor: null,
      total_matching: 1,
      head_seq: 2,
    }));
    renderWithQuery(
      <App
        transport={createTransport({
          commitEvents,
          queryDocumentStream,
          getWorkspace: vi.fn().mockResolvedValue(
            workspace({
              sources: [source({ id: "src_forum", title: "社区论坛" })],
              subscriptions: [
                subscription({ id: "sub_forum", source_id: "src_forum", view_mode: "social" }),
              ],
              documents: [
                documentView({
                  id: "doc_forum",
                  source_id: "src_forum",
                  title: "社区帖",
                  content_html: "<p>社区正文</p>",
                  plain_text: "社区正文",
                  view_mode_override: null,
                }),
              ],
            }),
          ),
        })}
      />,
    );

    expect(await screen.findByRole("button", { name: "列表", pressed: true })).toBeInTheDocument();
    fireEvent.click(await screen.findByRole("button", { name: /社区论坛/ }));
    expect(await screen.findByRole("button", { name: "串贴", pressed: true })).toBeInTheDocument();
    await waitFor(() => {
      expect(queryDocumentStream).toHaveBeenCalledWith(
        expect.objectContaining({ subscription_id: "sub_forum", view_mode: null }),
      );
    });
    expect(screen.getByRole("button", { name: "列表", pressed: false })).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "画廊" }));
    expect(screen.getByRole("button", { name: "画廊", pressed: true })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "串贴", pressed: false })).toBeInTheDocument();
    await waitFor(() => {
      expect(queryDocumentStream).toHaveBeenCalledWith(
        expect.objectContaining({ subscription_id: "sub_forum", view_mode: "gallery" }),
      );
    });
    expect(useUiStore.getState().viewModeFilter).toBe("gallery");
    expect(commitEvents).not.toHaveBeenCalled();
  });

  it("toggles discovery, filter, and search modals without writing stream or playback state", async () => {
    const commitEvents = vi.fn().mockResolvedValue({ head_seq: 4, applied_events: [] });
    renderWithQuery(
      <App
        transport={createTransport({
          commitEvents,
          getWorkspace: vi.fn().mockResolvedValue(workspace()),
        })}
      />,
    );

    const expectIdle = (): void => {
      const state = useUiStore.getState();
      expect(state.sortMode).toBe("chronological");
      expect(state.collapseStories).toBe(true);
      expect(state.viewModeFilter).toBeNull();
      expect(state.activeMedia).toBeNull();
      expect(state.selectedDocId).toBeNull();
      expect(state.filter).toBe("all");
      expect(commitEvents).not.toHaveBeenCalled();
    };

    fireEvent.click(await screen.findByRole("button", { name: "过滤规则" }));
    expect(await screen.findByText("IF-THEN 规则在入库时展开为显式阅读状态，也可立即套用到现有文章")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "关闭窗口" }));
    await waitFor(() => {
      expect(screen.queryByText("IF-THEN 规则在入库时展开为显式阅读状态，也可立即套用到现有文章")).not.toBeInTheDocument();
    });
    expectIdle();

    fireEvent.click(screen.getByRole("button", { name: "智能发现 / 网页抓取" }));
    expect(await screen.findByText("rss / atom / json_feed 会立即验证并拉取；其余类型只写入本地订阅关系")).toBeInTheDocument();
    expect(screen.getByRole("tab", { name: "智能探测站点" })).toHaveAttribute("aria-selected", "true");
    fireEvent.click(screen.getByRole("button", { name: "关闭窗口" }));
    await waitFor(() => {
      expect(
        screen.queryByText("rss / atom / json_feed 会立即验证并拉取；其余类型只写入本地订阅关系"),
      ).not.toBeInTheDocument();
    });
    expectIdle();

    fireEvent.click(screen.getByRole("button", { name: "全局全文搜索" }));
    expect(await screen.findByText("支持中英文任意片段毫秒级倒排检索与短词兜底")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "关闭窗口" }));
    await waitFor(() => {
      expect(screen.queryByText("支持中英文任意片段毫秒级倒排检索与短词兜底")).not.toBeInTheDocument();
    });
    expectIdle();
  });
});
