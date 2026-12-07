import type {
  DocumentStreamItem,
  DocumentView,
  MediaAttachment,
  ReadingCursor,
  StoryClusterSummary,
  StreamFilterKind,
  ViewMode,
} from "@lumi/contracts";
import { isSafeMediaHttpUrl } from "@lumi/ui";
import type { StreamFilter } from "../store/ui-store";

export const STREAM_PAGE_LIMIT = 40;

export interface StreamRow {
  id: string;
  sourceId: string | null;
  sourceTitle: string | null;
  kind: DocumentView["kind"];
  title: string;
  author: string | null;
  summary: string;
  publishedAt: number;
  isRead: boolean;
  isStarred: boolean;
  readLater: boolean;
  canonicalUrl: string | null;
  attachments: MediaAttachment[];
  threadParentId: string | null;
  storyCluster: StoryClusterSummary | null;
  rerankScore: number | null;
  mediaPositionMs: number;
}

const PLAYABLE_KINDS = new Set<MediaAttachment["kind"]>(["audio", "video", "hls_stream"]);

export function toStreamFilterKind(filter: StreamFilter): StreamFilterKind {
  switch (filter) {
    case "all":
      return "all";
    case "unread":
      return "unread";
    case "starred":
      return "starred";
    case "later":
      return "read_later";
    case "library":
      return "library";
    default: {
      const unreachable: never = filter;
      return unreachable;
    }
  }
}

export function resolveStreamViewMode(
  viewModeFilter: ViewMode | null,
  subscriptionViewMode: ViewMode | null | undefined,
): ViewMode {
  return viewModeFilter ?? subscriptionViewMode ?? "article";
}

export function documentHasReadableBody(doc: DocumentView | null | undefined): boolean {
  if (!doc) return false;
  return doc.content_html.trim().length > 0 || doc.plain_text.trim().length > 0;
}

export function preferReadableDocument(
  snapshotDoc: DocumentView | null,
  fetchedDoc: DocumentView | null,
): DocumentView | null {
  if (snapshotDoc && documentHasReadableBody(snapshotDoc)) {
    return snapshotDoc;
  }
  if (fetchedDoc && snapshotDoc) {
    const snapshotStamp = snapshotDoc.state.progress_observed_at ?? 0;
    const fetchedStamp = fetchedDoc.state.progress_observed_at ?? 0;
    if (snapshotStamp >= fetchedStamp) {
      return { ...fetchedDoc, state: snapshotDoc.state };
    }
    return fetchedDoc;
  }
  return fetchedDoc ?? snapshotDoc;
}

export function mediaProgressCursor(
  positionMs: number,
  durationMs: number,
  baseCursor?: ReadingCursor | null,
): ReadingCursor {
  const pos = Math.max(0, Math.floor(positionMs));
  const dur = Math.max(0, Math.floor(durationMs));
  const fallbackRatio = dur > 0 ? Math.min(1, pos / dur) : 0;
  return {
    chapter_index: baseCursor?.chapter_index ?? 0,
    block_index: baseCursor?.block_index ?? 0,
    sentence_index: baseCursor?.sentence_index ?? 0,
    scroll_ratio: baseCursor ? baseCursor.scroll_ratio : fallbackRatio,
    media_position_ms: pos,
  };
}

export function isPlayableAttachment(attachment: MediaAttachment): boolean {
  if (!PLAYABLE_KINDS.has(attachment.kind)) return false;
  return isSafeMediaHttpUrl(attachment.url, {
    blockPrivateIpLiterals: true,
  });
}

export function galleryImageUrls(attachments: readonly MediaAttachment[]): string[] {
  const urls: string[] = [];
  for (const attachment of attachments) {
    if (attachment.kind !== "image") continue;
    if (!isSafeMediaHttpUrl(attachment.url, { blockPrivateIpLiterals: true })) continue;
    urls.push(attachment.url);
  }
  return urls;
}

export function rowFromStreamItem(item: DocumentStreamItem): StreamRow {
  return {
    id: item.id,
    sourceId: item.source_id,
    sourceTitle: item.source_title,
    kind: item.kind,
    title: item.title,
    author: item.author,
    summary: item.summary,
    publishedAt: item.published_at,
    isRead: item.state.is_read,
    isStarred: item.state.is_starred,
    readLater: item.state.read_later_at !== null,
    canonicalUrl: item.canonical_url,
    attachments: item.attachments,
    threadParentId: item.thread_parent_id,
    storyCluster: item.story_cluster,
    rerankScore: item.rerank_score,
    mediaPositionMs: item.state.cursor?.media_position_ms ?? 0,
  };
}

export function rowFromDocument(doc: DocumentView, sourceTitle: string | null): StreamRow {
  return {
    id: doc.id,
    sourceId: doc.source_id,
    sourceTitle,
    kind: doc.kind,
    title: doc.title,
    author: doc.author,
    summary: doc.summary,
    publishedAt: doc.published_at,
    isRead: doc.state.is_read,
    isStarred: doc.state.is_starred,
    readLater: doc.state.read_later_at !== null,
    canonicalUrl: doc.canonical_url,
    attachments: doc.attachments ?? [],
    threadParentId: doc.thread_parent_id ?? null,
    storyCluster: null,
    rerankScore: null,
    mediaPositionMs: doc.state.cursor?.media_position_ms ?? 0,
  };
}

export function dedupeStreamRows(rows: readonly StreamRow[]): StreamRow[] {
  const seen = new Set<string>();
  const result: StreamRow[] = [];
  for (const row of rows) {
    if (seen.has(row.id)) continue;
    seen.add(row.id);
    result.push(row);
  }
  return result;
}

export function formatRerankScore(score: number): string {
  if (!Number.isFinite(score)) return "重排 —";
  return `重排 ${score.toFixed(2)}`;
}

export function formatConfidence(confidence: number): string {
  if (!Number.isFinite(confidence)) return "—";
  const percent = confidence <= 1 ? confidence * 100 : confidence;
  return `${Math.round(percent)}%`;
}
