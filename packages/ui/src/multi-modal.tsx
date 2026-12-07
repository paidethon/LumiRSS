import React from "react";
import { Dialog } from "@base-ui/react/dialog";

// Structural types assignable from `@lumi/contracts` DTOs (no contracts dependency here).

export type MediaKindLike = "image" | "audio" | "video" | "hls_stream" | "attachment";

export interface MediaAttachmentLike {
  url: string;
  mime_type: string | null;
  kind: MediaKindLike;
  title: string | null;
  duration_secs: number | null;
  byte_length: number | null;
  width: number | null;
  height: number | null;
  thumbnail_url: string | null;
}

export interface GalleryCardItem {
  id: string;
  title: string;
  source_title: string | null;
  is_read: boolean;
  image_urls: string[];
  caption?: string | null;
}

export interface GalleryLightboxImage {
  url: string;
  caption?: string | null;
}

export interface ForumThreadItem {
  id: string;
  thread_parent_id: string | null;
  author: string | null;
  published_at: number;
  title: string;
  summary: string;
}

export interface ForumThreadNode {
  item: ForumThreadItem;
  children: ForumThreadNode[];
  orphaned: boolean;
}

export interface StoryDuplicateLike {
  document_id: string;
  source_title: string | null;
  title: string;
  published_at: number;
}

export interface StoryClusterLike {
  duplicate_count: number;
  duplicates: StoryDuplicateLike[];
}

const PROGRESS_SAVE_INTERVAL_MS = 15_000;
const FORUM_MAX_DEPTH = 16;
const PLAYBACK_SPEEDS = [0.75, 1, 1.25, 1.5, 2] as const;

function isReservedIpv4Octets(a: number, b: number): boolean {
  if (a === 0 || a === 10 || a === 127 || a >= 224) {
    return true;
  }
  if (a === 100 && b >= 64 && b <= 127) {
    return true;
  }
  if (a === 169 && b === 254) {
    return true;
  }
  if (a === 172 && b >= 16 && b <= 31) {
    return true;
  }
  if (a === 192 && (b === 0 || b === 168)) {
    return true;
  }
  if (a === 198 && (b === 18 || b === 19)) {
    return true;
  }
  return false;
}

function isReservedHexIpv4Pair(hiHex: string, loHex?: string): boolean {
  const hi = Number.parseInt(hiHex, 16);
  if (Number.isNaN(hi)) return false;
  const a = (hi >> 8) & 0xff;
  const b = hi & 0xff;
  if (loHex !== undefined && Number.isNaN(Number.parseInt(loHex, 16))) {
    return false;
  }
  return isReservedIpv4Octets(a, b);
}

function isPrivateOrLocalHostname(hostname: string): boolean {
  const host = hostname.trim().replace(/^\[|\]$/g, "").replace(/\.$/, "").toLowerCase();
  if (
    !host ||
    host === "localhost" ||
    host.endsWith(".localhost") ||
    host.endsWith(".local") ||
    host.endsWith(".internal") ||
    host.endsWith(".lan") ||
    host.endsWith(".home.arpa")
  ) {
    return true;
  }

  if (host.includes(":")) {
    if (host === "::" || host === "::1" || host === "0:0:0:0:0:0:0:1" || host === "0:0:0:0:0:0:0:0") {
      return true;
    }
    if (
      host.startsWith("fc") ||
      host.startsWith("fd") ||
      host.startsWith("fe8") ||
      host.startsWith("fe9") ||
      host.startsWith("fea") ||
      host.startsWith("feb") ||
      host.startsWith("ff") ||
      host.startsWith("64:ff9b:1:") ||
      host === "2001::" ||
      host.startsWith("2001:0:") ||
      host.startsWith("2001:0000:")
    ) {
      return true;
    }
    if (host.startsWith("::ffff:")) {
      const tail = host.slice("::ffff:".length);
      const hexPair = /^([0-9a-f]{1,4}):([0-9a-f]{1,4})$/.exec(tail);
      if (hexPair) {
        return isReservedHexIpv4Pair(hexPair[1] ?? "0", hexPair[2]);
      }
      return isPrivateOrLocalHostname(tail);
    }
    if (host.startsWith("64:ff9b::")) {
      const tail = host.slice("64:ff9b::".length);
      const hexPair = /^([0-9a-f]{1,4}):([0-9a-f]{1,4})$/.exec(tail);
      if (hexPair) {
        return isReservedHexIpv4Pair(hexPair[1] ?? "0", hexPair[2]);
      }
      if (/^\d+\.\d+\.\d+\.\d+$/.test(tail)) {
        return isPrivateOrLocalHostname(tail);
      }
      if (/^[0-9a-f]{1,4}$/.test(tail)) {
        return isReservedIpv4Octets(0, 0);
      }
    }
    if (host.startsWith("2002:")) {
      const parts = host.split(":");
      if (parts[1] && /^[0-9a-f]{1,4}$/.test(parts[1])) {
        return isReservedHexIpv4Pair(parts[1]);
      }
    }
    if (host.startsWith("::") && host.length > 2) {
      const tail = host.slice(2);
      const hexPair = /^([0-9a-f]{1,4}):([0-9a-f]{1,4})$/.exec(tail);
      if (hexPair) {
        return isReservedHexIpv4Pair(hexPair[1] ?? "0", hexPair[2]);
      }
      if (/^[0-9a-f]{1,4}$/.test(tail)) {
        return isReservedIpv4Octets(0, 0);
      }
      if (/^\d+\.\d+\.\d+\.\d+$/.test(tail)) {
        return isPrivateOrLocalHostname(tail);
      }
    }
    return false;
  }

  const match = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(host);
  if (match) {
    const octets = match.slice(1).map((part) => Number.parseInt(part, 10));
    if (octets.some((n) => Number.isNaN(n) || n < 0 || n > 255)) {
      return false;
    }
    const [a = -1, b = -1] = octets;
    return isReservedIpv4Octets(a, b);
  }

  // Single-label intranet hostnames without a public TLD dot (e.g. `http://router/a.jpg`)
  if (!host.includes(".")) {
    return true;
  }
  return false;
}

export function isSafeMediaHttpUrl(
  raw: string | null | undefined,
  options?: { blockPrivateIpLiterals?: boolean },
): boolean {
  if (!raw || !raw.trim()) {
    return false;
  }
  let parsed: URL;
  try {
    parsed = new URL(raw);
  } catch {
    return false;
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return false;
  }
  if (parsed.username || parsed.password) {
    return false;
  }
  if (options?.blockPrivateIpLiterals && isPrivateOrLocalHostname(parsed.hostname)) {
    return false;
  }
  return true;
}

function formatClockMs(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) {
    return "00:00";
  }
  const totalSec = Math.floor(ms / 1000);
  const min = Math.floor(totalSec / 60);
  const sec = totalSec % 60;
  return `${String(min).padStart(2, "0")}:${String(sec).padStart(2, "0")}`;
}

function formatPublishedAt(epoch: number): string {
  const ms = epoch > 1_000_000_000_000 ? epoch : epoch * 1000;
  return new Date(ms).toLocaleString("zh-CN", {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function resolvePlaylistUrl(baseUrl: string, line: string): string | null {
  const trimmed = line.trim();
  if (!trimmed || trimmed.startsWith("#")) {
    return null;
  }
  try {
    return new URL(trimmed, baseUrl).href;
  } catch {
    return null;
  }
}

function isProgressiveMediaUrl(url: string): boolean {
  return /\.(mp4|webm|m4v|m4a|mp3|ogg)(\?|$)/i.test(url);
}

async function fetchM3u8Text(url: string): Promise<string | null> {
  if (!isSafeMediaHttpUrl(url, { blockPrivateIpLiterals: true })) {
    return null;
  }
  try {
    const response = await fetch(url, {
      redirect: "manual",
      referrerPolicy: "no-referrer",
    });
    if (
      response.type === "opaqueredirect" ||
      (typeof response.status === "number" && response.status >= 300 && response.status < 400) ||
      !response.ok
    ) {
      return null;
    }
    if (response.url && !isSafeMediaHttpUrl(response.url, { blockPrivateIpLiterals: true })) {
      return null;
    }
    return await response.text();
  } catch {
    return null;
  }
}

async function resolveHlsFallbackPlaybackUrl(
  m3u8Url: string,
): Promise<{ playbackUrl: string | null; notice: string | null }> {
  const masterText = await fetchM3u8Text(m3u8Url);
  if (!masterText) {
    return {
      playbackUrl: null,
      notice: "无法加载 HLS 播放列表，请稍后重试。",
    };
  }

  const lines = masterText.split(/\r?\n/);
  const isMaster = lines.some((line) => line.includes("#EXT-X-STREAM-INF"));
  let mediaPlaylistUrl = m3u8Url;

  if (isMaster) {
    let chosen: string | null = null;
    for (let i = 0; i < lines.length; i += 1) {
      if (!lines[i]?.includes("#EXT-X-STREAM-INF")) {
        continue;
      }
      const nextLine = lines[i + 1];
      const candidate = nextLine ? resolvePlaylistUrl(m3u8Url, nextLine) : null;
      if (candidate && isSafeMediaHttpUrl(candidate, { blockPrivateIpLiterals: true })) {
        chosen = candidate;
        break;
      }
    }
    if (!chosen) {
      return { playbackUrl: null, notice: "未找到可安全访问的 HLS 子流。" };
    }
    mediaPlaylistUrl = chosen;
  }

  const mediaText = isMaster ? await fetchM3u8Text(mediaPlaylistUrl) : masterText;
  if (!mediaText) {
    return { playbackUrl: null, notice: "无法解析 HLS 媒体列表。" };
  }

  const mediaLines = mediaText.split(/\r?\n/);
  for (const line of mediaLines) {
    const resolved = resolvePlaylistUrl(mediaPlaylistUrl, line);
    if (!resolved || !isSafeMediaHttpUrl(resolved, { blockPrivateIpLiterals: true })) {
      continue;
    }
    if (isProgressiveMediaUrl(resolved)) {
      return { playbackUrl: resolved, notice: null };
    }
  }

  const hasTsSegments = mediaLines.some((line) => {
    const resolved = resolvePlaylistUrl(mediaPlaylistUrl, line);
    return resolved !== null && /\.ts(\?|$)/i.test(resolved);
  });

  if (hasTsSegments) {
    return {
      playbackUrl: null,
      notice: "当前浏览器不支持此 HLS 分段流（需要原生 HLS 或 Safari）。",
    };
  }

  return {
    playbackUrl: null,
    notice: "未找到可播放的安全媒体地址。",
  };
}

export interface GalleryMasonryGridProps {
  items: GalleryCardItem[];
  columnCount?: number;
  onOpenLightbox: (item: GalleryCardItem) => void;
  onSelectItem?: (item: GalleryCardItem) => void;
}

export function GalleryMasonryGrid({
  items,
  columnCount = 3,
  onOpenLightbox,
  onSelectItem,
}: GalleryMasonryGridProps): React.ReactElement {
  return (
    <div className="lumi-gallery-masonry">
      <style>{`
        .lumi-gallery-masonry {
          column-count: 1;
          column-gap: 12px;
        }
        @media (min-width: 640px) {
          .lumi-gallery-masonry { column-count: ${Math.min(2, columnCount)}; }
        }
        @media (min-width: 960px) {
          .lumi-gallery-masonry { column-count: ${columnCount}; }
        }
        .lumi-gallery-card {
          break-inside: avoid;
          margin-bottom: 12px;
        }
      `}</style>
      {items.map((item) => {
        const cover = item.image_urls[0];
        const extra = Math.max(0, item.image_urls.length - 1);
        const safeCover =
          cover && isSafeMediaHttpUrl(cover, { blockPrivateIpLiterals: true }) ? cover : null;
        return (
          <article key={item.id} className="lumi-gallery-card">
            <button
              type="button"
              className="lumi-focusable"
              onClick={() => onOpenLightbox(item)}
              style={{
                display: "block",
                width: "100%",
                padding: 0,
                border: "1px solid var(--lumi-border)",
                borderRadius: "var(--lumi-radius-md)",
                background: "var(--lumi-bg-surface)",
                cursor: "pointer",
                textAlign: "left",
                overflow: "hidden",
              }}
            >
              <div style={{ position: "relative", background: "var(--lumi-bg-subtle)" }}>
                {safeCover ? (
                  <img
                    src={safeCover}
                    alt=""
                    referrerPolicy="no-referrer"
                    loading="lazy"
                    style={{ width: "100%", display: "block", verticalAlign: "middle" }}
                  />
                ) : (
                  <div
                    style={{
                      minHeight: 120,
                      display: "flex",
                      alignItems: "center",
                      justifyContent: "center",
                      color: "var(--lumi-fg-muted)",
                      fontSize: 13,
                    }}
                  >
                    无预览图
                  </div>
                )}
                {extra > 0 ? (
                  <span
                    style={{
                      position: "absolute",
                      right: 8,
                      bottom: 8,
                      fontSize: 11,
                      fontWeight: 600,
                      padding: "2px 8px",
                      borderRadius: "999px",
                      background: "var(--lumi-bg-elevated)",
                      color: "var(--lumi-fg-primary)",
                      border: "1px solid var(--lumi-border)",
                    }}
                  >
                    +{extra} 图
                  </span>
                ) : null}
                {!item.is_read ? (
                  <span
                    aria-hidden
                    style={{
                      position: "absolute",
                      left: 8,
                      top: 8,
                      width: 10,
                      height: 10,
                      borderRadius: "50%",
                      background: "var(--lumi-accent)",
                    }}
                  />
                ) : null}
              </div>
              <div style={{ padding: "10px 12px" }}>
                {item.source_title ? (
                  <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)", marginBottom: 4 }}>
                    {item.source_title}
                  </div>
                ) : null}
                <div
                  style={{
                    fontSize: 14,
                    fontWeight: 600,
                    color: "var(--lumi-fg-primary)",
                    lineHeight: 1.35,
                  }}
                >
                  {item.title}
                </div>
              </div>
            </button>
            {onSelectItem ? (
              <button
                type="button"
                className="lumi-focusable"
                onClick={() => onSelectItem(item)}
                style={{
                  marginTop: 6,
                  fontSize: 12,
                  color: "var(--lumi-accent)",
                  background: "transparent",
                  border: "none",
                  cursor: "pointer",
                  padding: "4px 0",
                }}
              >
                在列表中选中（不标记已读）
              </button>
            ) : null}
          </article>
        );
      })}
    </div>
  );
}

export interface GalleryLightboxModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  images: GalleryLightboxImage[];
  index: number;
  onIndexChange: (index: number) => void;
  onOpenInReader: () => void;
}

export function GalleryLightboxModal({
  open,
  onOpenChange,
  images,
  index,
  onIndexChange,
  onOpenInReader,
}: GalleryLightboxModalProps): React.ReactElement {
  const safeImages = images.filter((img) =>
    isSafeMediaHttpUrl(img.url, { blockPrivateIpLiterals: true }),
  );
  const clampedIndex = safeImages.length === 0 ? 0 : Math.min(index, safeImages.length - 1);
  const current = safeImages[clampedIndex];

  React.useEffect(() => {
    if (!open) {
      return;
    }
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.key === "ArrowLeft") {
        event.preventDefault();
        onIndexChange(clampedIndex <= 0 ? safeImages.length - 1 : clampedIndex - 1);
      } else if (event.key === "ArrowRight") {
        event.preventDefault();
        onIndexChange(clampedIndex >= safeImages.length - 1 ? 0 : clampedIndex + 1);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, clampedIndex, safeImages.length, onIndexChange]);

  return (
    <Dialog.Root open={open} onOpenChange={onOpenChange}>
      <Dialog.Portal>
        <Dialog.Backdrop
          style={{
            position: "fixed",
            inset: 0,
            background: "rgba(0, 0, 0, 0.55)",
            zIndex: 60,
          }}
        />
        <Dialog.Popup
          style={{
            position: "fixed",
            top: "50%",
            left: "50%",
            transform: "translate(-50%, -50%)",
            width: "min(920px, calc(100vw - 24px))",
            maxHeight: "calc(100vh - 32px)",
            display: "flex",
            flexDirection: "column",
            gap: 12,
            background: "var(--lumi-bg-elevated)",
            color: "var(--lumi-fg-primary)",
            border: "1px solid var(--lumi-border)",
            borderRadius: "var(--lumi-radius-lg)",
            padding: "16px",
            zIndex: 61,
          }}
        >
          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 12,
            }}
          >
            <Dialog.Title style={{ margin: 0, fontSize: 16, fontWeight: 700 }}>
              图集预览
            </Dialog.Title>
            <span aria-live="polite" style={{ fontSize: 13, color: "var(--lumi-fg-secondary)" }}>
              {safeImages.length > 0 ? `${clampedIndex + 1} / ${safeImages.length}` : "0 / 0"}
            </span>
            {safeImages.length > 1 ? (
              <div style={{ display: "inline-flex", gap: 6 }}>
                <button
                  type="button"
                  aria-label="上一张"
                  className="lumi-focusable"
                  onClick={() =>
                    onIndexChange(clampedIndex <= 0 ? safeImages.length - 1 : clampedIndex - 1)
                  }
                  style={{
                    minHeight: 36,
                    padding: "4px 10px",
                    borderRadius: "var(--lumi-radius-md)",
                    border: "1px solid var(--lumi-border)",
                    background: "var(--lumi-bg-surface)",
                    color: "var(--lumi-fg-primary)",
                    cursor: "pointer",
                  }}
                >
                  上一张
                </button>
                <button
                  type="button"
                  aria-label="下一张"
                  className="lumi-focusable"
                  onClick={() =>
                    onIndexChange(clampedIndex >= safeImages.length - 1 ? 0 : clampedIndex + 1)
                  }
                  style={{
                    minHeight: 36,
                    padding: "4px 10px",
                    borderRadius: "var(--lumi-radius-md)",
                    border: "1px solid var(--lumi-border)",
                    background: "var(--lumi-bg-surface)",
                    color: "var(--lumi-fg-primary)",
                    cursor: "pointer",
                  }}
                >
                  下一张
                </button>
              </div>
            ) : null}
            <Dialog.Close
              aria-label="关闭图集"
              className="lumi-focusable"
              style={{
                minWidth: 40,
                minHeight: 40,
                borderRadius: "var(--lumi-radius-md)",
                border: "1px solid var(--lumi-border)",
                background: "transparent",
                cursor: "pointer",
              }}
            >
              ✕
            </Dialog.Close>
          </div>
          <MotionLightboxBody
            imageUrl={current?.url ?? null}
            caption={current?.caption ?? null}
            onOpenInReader={onOpenInReader}
          />
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

function MotionLightboxBody({
  imageUrl,
  caption,
  onOpenInReader,
}: {
  imageUrl: string | null;
  caption: string | null;
  onOpenInReader: () => void;
}): React.ReactElement {
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 12, minHeight: 0 }}>
      <div
        style={{
          flex: 1,
          minHeight: 200,
          maxHeight: "min(70vh, 640px)",
          display: "flex",
          alignItems: "center",
          justifyContent: "center",
          background: "var(--lumi-bg-subtle)",
          borderRadius: "var(--lumi-radius-md)",
          overflow: "hidden",
        }}
      >
        {imageUrl ? (
          <img
            src={imageUrl}
            alt={caption ?? ""}
            referrerPolicy="no-referrer"
            style={{ maxWidth: "100%", maxHeight: "100%", objectFit: "contain" }}
          />
        ) : (
          <span style={{ color: "var(--lumi-fg-muted)" }}>无可显示图片</span>
        )}
      </div>
      {caption ? (
        <p style={{ margin: 0, fontSize: 13, color: "var(--lumi-fg-secondary)" }}>{caption}</p>
      ) : null}
      <button
        type="button"
        className="lumi-focusable"
        onClick={onOpenInReader}
        style={{
          alignSelf: "flex-start",
          minHeight: 40,
          padding: "8px 14px",
          borderRadius: "var(--lumi-radius-md)",
          border: "1px solid var(--lumi-border)",
          background: "var(--lumi-accent)",
          color: "var(--lumi-accent-fg)",
          fontWeight: 600,
          cursor: "pointer",
        }}
      >
        在精读视图打开
      </button>
    </div>
  );
}

export function buildForumThreadTree(
  items: ForumThreadItem[],
  maxDepth: number = FORUM_MAX_DEPTH,
): ForumThreadNode[] {
  const byId = new Map<string, ForumThreadItem>();
  for (const item of items) {
    byId.set(item.id, item);
  }

  const childMap = new Map<string | null, ForumThreadItem[]>();
  for (const item of items) {
    const parentId = item.thread_parent_id;
    const bucket = childMap.get(parentId) ?? [];
    bucket.push(item);
    childMap.set(parentId, bucket);
  }

  const visiting = new Set<string>();
  const visited = new Set<string>();

  function buildNode(item: ForumThreadItem, depth: number, orphaned: boolean): ForumThreadNode {
    if (visiting.has(item.id)) {
      return { item, children: [], orphaned: true };
    }
    visiting.add(item.id);
    const rawChildren = childMap.get(item.id) ?? [];
    const children: ForumThreadNode[] = [];
    if (depth < maxDepth) {
      for (const child of rawChildren) {
        if (visited.has(child.id)) {
          continue;
        }
        children.push(buildNode(child, depth + 1, false));
      }
    }
    visiting.delete(item.id);
    visited.add(item.id);
    return { item, children, orphaned };
  }

  const roots: ForumThreadNode[] = [];
  const rootCandidates = childMap.get(null) ?? [];

  for (const root of rootCandidates) {
    roots.push(buildNode(root, 0, false));
  }

  for (const item of items) {
    const parentId = item.thread_parent_id;
    if (parentId === null) {
      continue;
    }
    if (!byId.has(parentId)) {
      if (!visited.has(item.id)) {
        roots.push(buildNode(item, 0, true));
      }
    }
  }

  return roots;
}

export interface ThreadedForumTreeProps {
  nodes: ForumThreadNode[];
  onFocusPost: (item: ForumThreadItem) => void;
}

export function ThreadedForumTree({
  nodes,
  onFocusPost,
}: ThreadedForumTreeProps): React.ReactElement {
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
      {nodes.map((node) => (
        <ForumThreadBranch key={node.item.id} node={node} depth={0} onFocusPost={onFocusPost} />
      ))}
    </div>
  );
}

function ForumThreadBranch({
  node,
  depth,
  onFocusPost,
}: {
  node: ForumThreadNode;
  depth: number;
  onFocusPost: (item: ForumThreadItem) => void;
}): React.ReactElement {
  const [collapsed, setCollapsed] = React.useState(false);
  const hasChildren = node.children.length > 0;

  return (
    <div
      style={{
        marginLeft: depth === 0 ? 0 : 12,
        borderLeft: depth === 0 ? undefined : "2px solid var(--lumi-border)",
        paddingLeft: depth === 0 ? 0 : 12,
      }}
    >
      <div
        style={{
          display: "flex",
          gap: 8,
          alignItems: "flex-start",
          padding: "8px 0",
        }}
      >
        {hasChildren ? (
          <button
            type="button"
            className="lumi-focusable"
            aria-expanded={!collapsed}
            aria-label={collapsed ? "展开回复" : "折叠回复"}
            onClick={() => setCollapsed((value) => !value)}
            style={{
              flexShrink: 0,
              width: 28,
              height: 28,
              border: "1px solid var(--lumi-border)",
              borderRadius: "var(--lumi-radius-sm)",
              background: "var(--lumi-bg-surface)",
              cursor: "pointer",
            }}
          >
            {collapsed ? "+" : "−"}
          </button>
        ) : (
          <span style={{ width: 28, flexShrink: 0 }} />
        )}
        <button
          type="button"
          className="lumi-focusable"
          onClick={() => onFocusPost(node.item)}
          style={{
            flex: 1,
            textAlign: "left",
            border: "1px solid var(--lumi-border)",
            borderRadius: "var(--lumi-radius-md)",
            background: "var(--lumi-bg-surface)",
            padding: "10px 12px",
            cursor: "pointer",
          }}
        >
          <div
            style={{
              display: "flex",
              flexWrap: "wrap",
              gap: 8,
              alignItems: "center",
              marginBottom: 4,
            }}
          >
            <span style={{ fontWeight: 600, fontSize: 13, color: "var(--lumi-fg-primary)" }}>
              {node.item.author ?? "匿名"}
            </span>
            <span style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>
              {formatPublishedAt(node.item.published_at)}
            </span>
            {node.orphaned ? (
              <span
                style={{
                  fontSize: 11,
                  padding: "1px 6px",
                  borderRadius: "999px",
                  background: "var(--lumi-accent-soft)",
                  color: "var(--lumi-accent)",
                }}
              >
                回复串贴
              </span>
            ) : null}
          </div>
          <div style={{ fontSize: 14, fontWeight: 600, marginBottom: 4 }}>{node.item.title}</div>
          <div
            style={{
              fontSize: 13,
              color: "var(--lumi-fg-secondary)",
              lineHeight: 1.45,
              display: "-webkit-box",
              WebkitLineClamp: 3,
              WebkitBoxOrient: "vertical",
              overflow: "hidden",
            }}
          >
            {node.item.summary}
          </div>
        </button>
      </div>
      {!collapsed && hasChildren
        ? node.children.map((child) => (
            <ForumThreadBranch
              key={child.item.id}
              node={child}
              depth={depth + 1}
              onFocusPost={onFocusPost}
            />
          ))
        : null}
    </div>
  );
}

export interface CleanMediaPlayerBarProps {
  attachment: MediaAttachmentLike;
  documentTitle?: string | null;
  initialPositionMs?: number | null;
  onSaveProgress: (positionMs: number, durationMs: number) => void;
  onClose: () => void;
}

export function CleanMediaPlayerBar({
  attachment,
  documentTitle,
  initialPositionMs,
  onSaveProgress,
  onClose,
}: CleanMediaPlayerBarProps): React.ReactElement {
  const mediaRef = React.useRef<HTMLAudioElement | HTMLVideoElement | null>(null);
  const lastProgressSaveAt = React.useRef(0);
  const [playing, setPlaying] = React.useState(false);
  const [positionMs, setPositionMs] = React.useState(initialPositionMs ?? 0);
  const [durationMs, setDurationMs] = React.useState(0);
  const [playbackRate, setPlaybackRate] = React.useState(1);
  const [streamNotice, setStreamNotice] = React.useState<string | null>(null);
  const [resolvedSrc, setResolvedSrc] = React.useState<string | null>(null);
  const [videoExpanded, setVideoExpanded] = React.useState(false);

  const mediaUrl = attachment.url;
  const isHls = attachment.kind === "hls_stream" || /\.m3u8(\?|$)/i.test(mediaUrl);
  const isVideo =
    attachment.kind === "video" || attachment.kind === "hls_stream" || /\.mp4|\.webm/i.test(mediaUrl);
  const safePoster =
    attachment.thumbnail_url &&
    isSafeMediaHttpUrl(attachment.thumbnail_url, { blockPrivateIpLiterals: true })
      ? attachment.thumbnail_url
      : undefined;

  const persistProgress = React.useCallback(() => {
    const el = mediaRef.current;
    if (!el) {
      return;
    }
    const pos = Math.round(el.currentTime * 1000);
    const dur = Math.round((Number.isFinite(el.duration) ? el.duration : 0) * 1000);
    onSaveProgress(pos, dur);
    lastProgressSaveAt.current = Date.now();
  }, [onSaveProgress]);

  React.useEffect(() => {
    let cancelled = false;

    async function resolveSource(): Promise<void> {
      if (!isSafeMediaHttpUrl(mediaUrl, { blockPrivateIpLiterals: true })) {
        setStreamNotice("媒体地址未通过安全校验。");
        setResolvedSrc(null);
        return;
      }

      if (isHls) {
        const probe = document.createElement("video");
        const nativeHls = probe.canPlayType("application/vnd.apple.mpegurl");
        if (nativeHls) {
          if (!cancelled) {
            setResolvedSrc(mediaUrl);
            setStreamNotice(null);
          }
          return;
        }
        const fallback = await resolveHlsFallbackPlaybackUrl(mediaUrl);
        if (!cancelled) {
          setResolvedSrc(fallback.playbackUrl);
          setStreamNotice(fallback.notice);
        }
        return;
      }

      if (!cancelled) {
        setResolvedSrc(mediaUrl);
        setStreamNotice(null);
      }
    }

    void resolveSource();
    return () => {
      cancelled = true;
    };
  }, [isHls, mediaUrl]);

  React.useEffect(() => {
    const el = mediaRef.current;
    if (!el || resolvedSrc === null) {
      return;
    }
    el.src = resolvedSrc;
    el.playbackRate = mediaRef.current?.playbackRate ?? 1;
    if (initialPositionMs && initialPositionMs > 0) {
      const seekSec = initialPositionMs / 1000;
      const applySeek = (): void => {
        if (Number.isFinite(el.duration) && el.duration > 0) {
          el.currentTime = Math.min(seekSec, el.duration);
        } else {
          el.currentTime = seekSec;
        }
      };
      el.addEventListener("loadedmetadata", applySeek, { once: true });
    }
  }, [resolvedSrc, initialPositionMs]);

  React.useEffect(() => {
    return () => {
      persistProgress();
    };
  }, [persistProgress]);

  React.useEffect(() => {
    const el = mediaRef.current;
    if (!el) {
      return;
    }
    el.playbackRate = playbackRate;
  }, [playbackRate]);

  const togglePlay = (): void => {
    const el = mediaRef.current;
    if (!el || !resolvedSrc) {
      return;
    }
    if (el.paused) {
      void el.play();
      setPlaying(true);
    } else {
      el.pause();
      setPlaying(false);
      persistProgress();
    }
  };

  const seekBy = (deltaMs: number): void => {
    const el = mediaRef.current;
    if (!el) {
      return;
    }
    const next = Math.max(0, el.currentTime + deltaMs / 1000);
    el.currentTime = next;
    setPositionMs(Math.round(next * 1000));
    persistProgress();
  };

  const onScrub = (event: React.ChangeEvent<HTMLInputElement>): void => {
    const el = mediaRef.current;
    if (!el) {
      return;
    }
    const nextMs = Number(event.target.value);
    el.currentTime = nextMs / 1000;
    setPositionMs(nextMs);
    persistProgress();
  };

  const onTimeUpdate = (): void => {
    const el = mediaRef.current;
    if (!el) {
      return;
    }
    setPositionMs(Math.round(el.currentTime * 1000));
    if (!el.paused && Date.now() - lastProgressSaveAt.current >= PROGRESS_SAVE_INTERVAL_MS) {
      persistProgress();
    }
  };

  const onLoadedMetadata = (): void => {
    const el = mediaRef.current;
    if (!el) {
      return;
    }
    setDurationMs(Math.round(el.duration * 1000));
  };

  const onPause = (): void => {
    setPlaying(false);
    persistProgress();
  };

  const displayTitle = documentTitle ?? attachment.title ?? "媒体";

  return (
    <div
      role="region"
      aria-label="媒体播放栏"
      style={{
        position: "sticky",
        bottom: 0,
        left: 0,
        right: 0,
        zIndex: 40,
        borderTop: "1px solid var(--lumi-border)",
        background: "var(--lumi-bg-elevated)",
        padding: "10px 12px",
        display: "flex",
        flexDirection: "column",
        gap: 8,
      }}
    >
      {isVideo ? (
        <video
          ref={(el) => {
            mediaRef.current = el;
            el?.setAttribute("referrerpolicy", "no-referrer");
          }}
          preload="none"
          poster={safePoster}
          playsInline
          onTimeUpdate={onTimeUpdate}
          onLoadedMetadata={onLoadedMetadata}
          onPause={onPause}
          onPlay={() => setPlaying(true)}
          style={{
            display: videoExpanded ? "block" : "none",
            width: "100%",
            maxHeight: 200,
            borderRadius: "var(--lumi-radius-md)",
            background: "var(--lumi-bg-subtle)",
          }}
        />
      ) : (
        <audio
          ref={(el) => {
            mediaRef.current = el;
            el?.setAttribute("referrerpolicy", "no-referrer");
          }}
          preload="none"
          onTimeUpdate={onTimeUpdate}
          onLoadedMetadata={onLoadedMetadata}
          onPause={onPause}
          onPlay={() => setPlaying(true)}
        />
      )}

      {streamNotice ? (
        <p style={{ margin: 0, fontSize: 12, color: "var(--lumi-fg-secondary)" }}>{streamNotice}</p>
      ) : null}

      <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
        <div
          style={{
            flex: "1 1 120px",
            minWidth: 0,
            fontSize: 13,
            fontWeight: 600,
            color: "var(--lumi-fg-primary)",
            overflow: "hidden",
            textOverflow: "ellipsis",
            whiteSpace: "nowrap",
          }}
        >
          {displayTitle}
        </div>
        {isVideo ? (
          <button
            type="button"
            className="lumi-focusable"
            onClick={() => setVideoExpanded((v) => !v)}
            style={playerIconBtnStyle}
          >
            {videoExpanded ? "收起画面" : "展开画面"}
          </button>
        ) : null}
        <button type="button" className="lumi-focusable" onClick={() => seekBy(-15_000)} style={playerIconBtnStyle}>
          −15s
        </button>
        <button
          type="button"
          className="lumi-focusable"
          onClick={togglePlay}
          disabled={!resolvedSrc}
          style={playerIconBtnStyle}
        >
          {playing ? "暂停" : "播放"}
        </button>
        <button type="button" className="lumi-focusable" onClick={() => seekBy(15_000)} style={playerIconBtnStyle}>
          +15s
        </button>
        <label style={{ fontSize: 12, color: "var(--lumi-fg-secondary)" }}>
          倍速
          <select
            value={playbackRate}
            onChange={(e) => setPlaybackRate(Number(e.target.value))}
            style={{
              marginLeft: 4,
              borderRadius: "var(--lumi-radius-sm)",
              border: "1px solid var(--lumi-border)",
              background: "var(--lumi-bg-surface)",
              color: "var(--lumi-fg-primary)",
            }}
          >
            {PLAYBACK_SPEEDS.map((speed) => (
              <option key={speed} value={speed}>
                {speed}x
              </option>
            ))}
          </select>
        </label>
        <span style={{ fontSize: 12, color: "var(--lumi-fg-muted)", minWidth: 88 }}>
          {formatClockMs(positionMs)} / {formatClockMs(durationMs)}
        </span>
        <button type="button" className="lumi-focusable" aria-label="关闭播放栏" onClick={onClose} style={playerIconBtnStyle}>
          ✕
        </button>
      </div>
      <input
        type="range"
        aria-label="播放进度"
        min={0}
        max={Math.max(durationMs, 1)}
        value={Math.min(positionMs, Math.max(durationMs, 1))}
        onChange={onScrub}
        disabled={!resolvedSrc}
        style={{ width: "100%", accentColor: "var(--lumi-accent)" }}
      />
    </div>
  );
}

const playerIconBtnStyle: React.CSSProperties = {
  minHeight: 36,
  padding: "6px 10px",
  borderRadius: "var(--lumi-radius-md)",
  border: "1px solid var(--lumi-border)",
  background: "var(--lumi-bg-surface)",
  color: "var(--lumi-fg-primary)",
  fontSize: 12,
  cursor: "pointer",
};

export interface StoryClusterDrawerProps {
  cluster: StoryClusterLike;
  onSelectDuplicate: (documentId: string) => void;
}

export function StoryClusterDrawer({
  cluster,
  onSelectDuplicate,
}: StoryClusterDrawerProps): React.ReactElement | null {
  const [expanded, setExpanded] = React.useState(false);
  const extra = Math.max(0, cluster.duplicate_count);

  if (extra <= 0 && cluster.duplicates.length === 0) {
    return null;
  }

  return (
    <div style={{ marginTop: 8 }}>
      <button
        type="button"
        className="lumi-focusable"
        onClick={() => setExpanded((value) => !value)}
        aria-expanded={expanded}
        style={{
          display: "inline-flex",
          alignItems: "center",
          gap: 6,
          padding: "4px 12px",
          borderRadius: "999px",
          border: "1px solid var(--lumi-border)",
          background: "var(--lumi-bg-subtle)",
          color: "var(--lumi-fg-secondary)",
          fontSize: 12,
          fontWeight: 600,
          cursor: "pointer",
        }}
      >
        折叠相似报道 (+{extra > 0 ? extra : cluster.duplicates.length} 个来源)
      </button>
      {expanded ? (
        <ul
          style={{
            listStyle: "none",
            margin: "8px 0 0",
            padding: 0,
            display: "flex",
            flexDirection: "column",
            gap: 6,
          }}
        >
          {cluster.duplicates.map((dup) => (
            <li
              key={dup.document_id}
              style={{
                display: "flex",
                flexWrap: "wrap",
                alignItems: "center",
                gap: 8,
                padding: "8px 10px",
                borderRadius: "var(--lumi-radius-md)",
                border: "1px solid var(--lumi-border)",
                background: "var(--lumi-bg-surface)",
              }}
            >
              <div style={{ flex: "1 1 200px", minWidth: 0 }}>
                {dup.source_title ? (
                  <div style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>{dup.source_title}</div>
                ) : null}
                <div style={{ fontSize: 13, fontWeight: 600, color: "var(--lumi-fg-primary)" }}>
                  {dup.title}
                </div>
                <div style={{ fontSize: 11, color: "var(--lumi-fg-secondary)" }}>
                  {formatPublishedAt(dup.published_at)}
                </div>
              </div>
              <button
                type="button"
                className="lumi-focusable"
                onClick={() => onSelectDuplicate(dup.document_id)}
                style={{
                  marginLeft: "auto",
                  fontSize: 12,
                  padding: "4px 10px",
                  borderRadius: "var(--lumi-radius-sm)",
                  border: "1px solid var(--lumi-border)",
                  background: "var(--lumi-accent-soft)",
                  color: "var(--lumi-accent)",
                  cursor: "pointer",
                }}
              >
                阅读此报道
              </button>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}
