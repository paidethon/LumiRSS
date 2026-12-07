import React, { useMemo, useState } from "react";
import type { MediaAttachment, StreamSortMode, ViewMode } from "@lumi/contracts";
import {
  Badge,
  Button,
  GalleryLightboxModal,
  GalleryMasonryGrid,
  StatusBanner,
  StoryClusterDrawer,
  ThreadedForumTree,
  buildForumThreadTree,
  type ForumThreadItem,
  type GalleryCardItem,
  type GalleryLightboxImage,
} from "@lumi/ui";
import {
  formatRerankScore,
  galleryImageUrls,
  isPlayableAttachment,
  type StreamRow,
} from "./stream-model";

export interface StreamNotice {
  tone: "success" | "warning" | "danger" | "info";
  message: string;
}

const VIEW_CHOICES: readonly { mode: ViewMode; label: string }[] = [
  { mode: "article", label: "列表" },
  { mode: "gallery", label: "画廊" },
  { mode: "social", label: "串贴" },
  { mode: "media", label: "播客/媒体" },
];

export interface MultiModalStreamPaneProps {
  rows: readonly StreamRow[];
  activeId: string | null;
  viewMode: ViewMode;
  sortMode: StreamSortMode;
  collapseStories: boolean;
  hasMore: boolean;
  loading: boolean;
  loadingMore: boolean;
  refreshPending: boolean;
  refreshAction: "current" | "all" | null;
  showRefreshAll: boolean;
  notice: StreamNotice | null;
  errorMessage: string | null;
  onDismissNotice: () => void;
  onRefreshCurrent: () => void;
  onRefreshAll: () => void;
  onSortMode: (mode: StreamSortMode) => void;
  onCollapseStories: (collapse: boolean) => void;
  onViewMode: (mode: ViewMode) => void;
  onSelect: (documentId: string) => void;
  onLoadMore: () => void;
  onPlayMedia: (row: StreamRow, attachment: MediaAttachment) => void;
}

export function MultiModalStreamPane({
  rows,
  activeId,
  viewMode,
  sortMode,
  collapseStories,
  hasMore,
  loading,
  loadingMore,
  refreshPending,
  refreshAction,
  showRefreshAll,
  notice,
  errorMessage,
  onDismissNotice,
  onRefreshCurrent,
  onRefreshAll,
  onSortMode,
  onCollapseStories,
  onViewMode,
  onSelect,
  onLoadMore,
  onPlayMedia,
}: MultiModalStreamPaneProps): React.ReactElement {
  const [lightbox, setLightbox] = useState<{
    documentId: string;
    images: GalleryLightboxImage[];
    index: number;
  } | null>(null);

  const galleryItems = useMemo<GalleryCardItem[]>(
    () =>
      rows.map((row) => ({
        id: row.id,
        title: row.title,
        source_title: row.sourceTitle,
        is_read: row.isRead,
        image_urls: galleryImageUrls(row.attachments),
        caption: row.summary,
      })),
    [rows],
  );

  const forumNodes = useMemo(() => {
    const items: ForumThreadItem[] = rows.map((row) => ({
      id: row.id,
      thread_parent_id: row.threadParentId,
      author: row.author,
      published_at: row.publishedAt,
      title: row.title,
      summary: row.summary,
    }));
    return buildForumThreadTree(items);
  }, [rows]);

  const showScores = sortMode === "anti_bubble";
  const listLike = viewMode === "article" || viewMode === "briefing";

  return (
    <section
      aria-label="信息流列表"
      className="lumi-pane-stream"
      style={{
        background: "var(--lumi-bg-surface)",
        borderRight: "1px solid var(--lumi-border)",
        overflowY: "auto",
        display: "flex",
        flexDirection: "column",
      }}
    >
      <header
        style={{
          padding: "12px 14px",
          borderBottom: "1px solid var(--lumi-border)",
          display: "flex",
          flexDirection: "column",
          gap: 8,
        }}
      >
        <div
          style={{
            display: "flex",
            justifyContent: "space-between",
            alignItems: "center",
            gap: 8,
            flexWrap: "wrap",
          }}
        >
          <span style={{ fontSize: 13, fontWeight: 700 }}>快流筛选 ({rows.length})</span>
          <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
            <Button
              size="sm"
              disabled={refreshPending}
              aria-busy={refreshPending && refreshAction !== "all"}
              onClick={onRefreshCurrent}
            >
              {refreshPending && refreshAction !== "all" ? "刷新中…" : "刷新订阅"}
            </Button>
            {showRefreshAll ? (
              <Button
                size="sm"
                disabled={refreshPending}
                aria-busy={refreshPending && refreshAction === "all"}
                onClick={onRefreshAll}
              >
                {refreshPending && refreshAction === "all" ? "刷新中…" : "刷新全部"}
              </Button>
            ) : null}
          </div>
        </div>
        <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
          <Button
            size="sm"
            variant={sortMode === "chronological" ? "primary" : "secondary"}
            aria-pressed={sortMode === "chronological"}
            onClick={() => onSortMode("chronological")}
          >
            时间序
          </Button>
          <Button
            size="sm"
            variant={sortMode === "anti_bubble" ? "primary" : "secondary"}
            aria-pressed={sortMode === "anti_bubble"}
            onClick={() => onSortMode("anti_bubble")}
          >
            抗茧房重排
          </Button>
          <Button
            size="sm"
            variant={collapseStories ? "primary" : "secondary"}
            aria-pressed={collapseStories}
            onClick={() => onCollapseStories(!collapseStories)}
          >
            折叠相似故事
          </Button>
        </div>
        <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }} role="group" aria-label="视图模式">
          {VIEW_CHOICES.map((choice) => (
            <Button
              key={choice.mode}
              size="sm"
              variant={viewMode === choice.mode ? "primary" : "secondary"}
              aria-pressed={viewMode === choice.mode}
              onClick={() => onViewMode(choice.mode)}
            >
              {choice.label}
            </Button>
          ))}
        </div>
        {notice ? (
          <StatusBanner tone={notice.tone} message={notice.message} onDismiss={onDismissNotice} />
        ) : null}
        {errorMessage ? <StatusBanner tone="danger" message={errorMessage} /> : null}
      </header>

      {loading ? (
        <div role="status" style={{ padding: 24, fontSize: 13, color: "var(--lumi-fg-muted)" }}>
          正在加载信息流…
        </div>
      ) : null}

      {!loading && rows.length === 0 ? (
        <div style={{ padding: 24, fontSize: 13, color: "var(--lumi-fg-muted)" }}>
          当前筛选条件下暂无条目。
        </div>
      ) : null}

      {!loading && listLike
        ? rows.map((row) => (
            <StreamListRow
              key={row.id}
              row={row}
              selected={activeId === row.id}
              showScore={showScores}
              collapseStories={collapseStories}
              onSelect={onSelect}
              onPlayMedia={onPlayMedia}
            />
          ))
        : null}

      {!loading && viewMode === "gallery" && rows.length > 0 ? (
        <div style={{ padding: 12, display: "flex", flexDirection: "column", gap: 12 }}>
          <GalleryMasonryGrid
            items={galleryItems}
            onOpenLightbox={(item) => {
              const images = item.image_urls.map((url) => ({ url, caption: item.title }));
              setLightbox({ documentId: item.id, images, index: 0 });
            }}
          />
          {collapseStories ? <ClusterList rows={rows} onSelect={onSelect} /> : null}
        </div>
      ) : null}

      {!loading && viewMode === "social" && rows.length > 0 ? (
        <div style={{ padding: 12, display: "flex", flexDirection: "column", gap: 12 }}>
          <ThreadedForumTree nodes={forumNodes} onFocusPost={(item) => onSelect(item.id)} />
          {collapseStories ? <ClusterList rows={rows} onSelect={onSelect} /> : null}
        </div>
      ) : null}

      {!loading && viewMode === "media" && rows.length > 0
        ? rows.map((row) => (
            <StreamListRow
              key={row.id}
              row={row}
              selected={activeId === row.id}
              showScore={showScores}
              collapseStories={collapseStories}
              onSelect={onSelect}
              onPlayMedia={onPlayMedia}
              emphasizeMedia
            />
          ))
        : null}

      {hasMore ? (
        <div style={{ padding: 14 }}>
          <Button
            style={{ width: "100%" }}
            disabled={loadingMore}
            aria-busy={loadingMore}
            onClick={onLoadMore}
          >
            加载更多
          </Button>
        </div>
      ) : null}

      <GalleryLightboxModal
        open={lightbox !== null}
        onOpenChange={(next) => {
          if (!next) setLightbox(null);
        }}
        images={lightbox?.images ?? []}
        index={lightbox?.index ?? 0}
        onIndexChange={(index) => {
          setLightbox((current) => (current ? { ...current, index } : current));
        }}
        onOpenInReader={() => {
          if (!lightbox) return;
          const documentId = lightbox.documentId;
          setLightbox(null);
          onSelect(documentId);
        }}
      />
    </section>
  );
}

function ClusterList({
  rows,
  onSelect,
}: {
  rows: readonly StreamRow[];
  onSelect: (documentId: string) => void;
}): React.ReactElement | null {
  const clustered = rows.filter((row) => row.storyCluster !== null);
  if (clustered.length === 0) return null;
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
      {clustered.map((row) =>
        row.storyCluster ? (
          <div key={row.id}>
            <div style={{ fontSize: 12, fontWeight: 600 }}>{row.title}</div>
            <StoryClusterDrawer cluster={row.storyCluster} onSelectDuplicate={onSelect} />
          </div>
        ) : null,
      )}
    </div>
  );
}

function StreamListRow({
  row,
  selected,
  showScore,
  collapseStories,
  emphasizeMedia = false,
  onSelect,
  onPlayMedia,
}: {
  row: StreamRow;
  selected: boolean;
  showScore: boolean;
  collapseStories: boolean;
  emphasizeMedia?: boolean;
  onSelect: (documentId: string) => void;
  onPlayMedia: (row: StreamRow, attachment: MediaAttachment) => void;
}): React.ReactElement {
  const playable = row.attachments.filter(isPlayableAttachment);
  return (
    <div
      style={{
        padding: "14px",
        borderBottom: "1px solid var(--lumi-border)",
        background: selected ? "var(--lumi-accent-soft)" : "transparent",
        display: "flex",
        flexDirection: "column",
        gap: 6,
      }}
    >
      <button
        type="button"
        className="lumi-focusable"
        onClick={() => onSelect(row.id)}
        style={{
          textAlign: "left",
          padding: 0,
          border: "none",
          background: "transparent",
          color: "var(--lumi-fg-primary)",
          cursor: "pointer",
          display: "flex",
          flexDirection: "column",
          gap: 6,
        }}
      >
        <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
          {!row.isRead ? (
            <span
              aria-label="未读"
              style={{
                width: 8,
                height: 8,
                borderRadius: "50%",
                background: "var(--lumi-accent)",
                flexShrink: 0,
              }}
            />
          ) : null}
          <span style={{ fontWeight: row.isRead ? 500 : 700, fontSize: 14 }}>{row.title}</span>
        </div>
        <div
          style={{
            fontSize: 12,
            color: "var(--lumi-fg-secondary)",
            display: "-webkit-box",
            WebkitLineClamp: 2,
            WebkitBoxOrient: "vertical",
            overflow: "hidden",
          }}
        >
          {row.summary}
        </div>
        <div style={{ fontSize: 11, color: "var(--lumi-fg-muted)", display: "flex", gap: 8, flexWrap: "wrap" }}>
          <span>{row.kind === "library_item" ? "📚 书架馆藏" : "⚡ 快流条目"}</span>
          {row.isStarred ? <span>★ 已星标</span> : null}
          {row.readLater ? <span>⏳ 稍后读</span> : null}
          {showScore && row.rerankScore !== null ? (
            <Badge tone="accent">{formatRerankScore(row.rerankScore)}</Badge>
          ) : null}
        </div>
      </button>
      {playable.length > 0 ? (
        <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
          {playable.map((attachment) => (
            <div
              key={`${attachment.kind}:${attachment.url}`}
              style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}
            >
              {emphasizeMedia && attachment.title ? (
                <span style={{ fontSize: 12, color: "var(--lumi-fg-secondary)" }}>{attachment.title}</span>
              ) : null}
              <Button size="sm" onClick={() => onPlayMedia(row, attachment)}>
                播放音频/视频
              </Button>
            </div>
          ))}
        </div>
      ) : null}
      {collapseStories && row.storyCluster ? (
        <StoryClusterDrawer cluster={row.storyCluster} onSelectDuplicate={onSelect} />
      ) : null}
    </div>
  );
}

export function ReaderMediaActions({
  attachments,
  onPlay,
}: {
  attachments: readonly MediaAttachment[];
  onPlay: (attachment: MediaAttachment) => void;
}): React.ReactElement | null {
  const playable = attachments.filter(isPlayableAttachment);
  if (playable.length === 0) return null;
  return (
    <>
      {playable.map((attachment) => (
        <Button
          key={`${attachment.kind}:${attachment.url}`}
          size="sm"
          onClick={() => onPlay(attachment)}
        >
          播放音频/视频
        </Button>
      ))}
    </>
  );
}
