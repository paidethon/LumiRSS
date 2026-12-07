import React from "react";

// Structural types assignable from `@lumi/contracts` DTOs (no `@lumi/contracts` dependency here).
// SECURITY INVARIANT: Never inject raw HTML in this module — all titles, translated
// paragraphs, dictionary definitions, and flashcard text render strictly as pure React text nodes.

export type LibraryFormatLike = "epub" | "pdf" | "markdown" | "email";

export interface TocEntryLike {
  title: string;
  chapter_index: number;
  block_index: number | null;
  level: number;
  href: string | null;
}

export interface DocumentChapterSummaryLike {
  chapter_index: number;
  title: string;
  is_nonlinear: boolean;
  char_count: number;
  block_count: number;
  sentence_count: number;
  content_sha256: string;
}

export type BilingualDisplayModeLike = "original" | "interlinear" | "side_by_side";

export interface TranslatedBlockItemLike {
  chapter_index: number;
  block_index: number;
  block_sha256: string;
  source_text: string;
  translated_text: string;
  target_lang: string;
  provider_id: string;
  cached: boolean;
}

export interface DictionaryEntryLike {
  word: string;
  lemma: string;
  phonetic: string | null;
  pos: string | null;
  definition: string;
  translation: string | null;
  exchange: string | null;
}

export type VocabCardStateLike = "new" | "learning" | "review" | "relearning";

export type VocabReviewRatingLike = "again" | "hard" | "good" | "easy";

export interface FsrsMemoryStateLike {
  stability: number;
  difficulty: number;
  elapsed_days: number;
  scheduled_days: number;
  reps: number;
  lapses: number;
  state: VocabCardStateLike;
  due_at: number;
  last_reviewed_at: number | null;
}

export interface VocabCardLike {
  id: string;
  word: string;
  normalized_lemma: string;
  phonetic: string | null;
  definition: string;
  translation: string | null;
  document_id: string | null;
  chapter_index: number;
  block_index: number;
  sentence_index: number;
  context_sentence: string;
  source_title: string | null;
  fsrs: FsrsMemoryStateLike;
  created_at: number;
  updated_at: number;
}

export type E2eeBackendKindLike = "memory" | "web_dav" | "s3";

export interface E2eeStatusSnapshotLike {
  enabled: boolean;
  initialized: boolean;
  unlocked: boolean;
  backend: E2eeBackendKindLike;
  endpoint_url: string | null;
  bucket_or_root: string | null;
  region: string | null;
  allow_private_endpoint: boolean;
  vault_id: string | null;
  local_peer_id: string | null;
  wrap_generation: number;
  has_credentials: boolean;
  last_pushed_local_seq: number;
  peers_known: number;
  blobs_synced: number;
  last_synced_at: number | null;
  last_error: string | null;
}

const FORMAT_BADGE_LABELS: Record<LibraryFormatLike, string> = {
  epub: "EPUB",
  pdf: "PDF",
  markdown: "Markdown",
  email: "Email",
};

const E2EE_BACKEND_LABELS: Record<E2eeBackendKindLike, string> = {
  web_dav: "WebDAV",
  s3: "S3",
  memory: "Memory",
};

const VOCAB_STATE_LABELS: Record<VocabCardStateLike, string> = {
  new: "新词",
  learning: "学习中",
  review: "复习",
  relearning: "重学",
};

const RATING_OPTIONS: ReadonlyArray<{
  rating: VocabReviewRatingLike;
  label: string;
  shortcut: string;
  tone: "danger" | "warning" | "accent" | "success";
}> = [
  { rating: "again", label: "重来 (Again)", shortcut: "1", tone: "danger" },
  { rating: "hard", label: "困难 (Hard)", shortcut: "2", tone: "warning" },
  { rating: "good", label: "良好 (Good)", shortcut: "3", tone: "accent" },
  { rating: "easy", label: "轻松 (Easy)", shortcut: "4", tone: "success" },
];

type PillTone = "neutral" | "accent" | "success" | "warning" | "danger";

const PILL_PALETTES: Record<PillTone, { background: string; color: string; border: string }> = {
  neutral: {
    background: "var(--lumi-bg-subtle)",
    color: "var(--lumi-fg-secondary)",
    border: "1px solid var(--lumi-border)",
  },
  accent: {
    background: "var(--lumi-accent-soft)",
    color: "var(--lumi-accent)",
    border: "1px solid var(--lumi-border)",
  },
  success: {
    background: "color-mix(in srgb, var(--lumi-success) 14%, var(--lumi-bg-subtle))",
    color: "var(--lumi-success)",
    border: "1px solid color-mix(in srgb, var(--lumi-success) 35%, var(--lumi-border))",
  },
  warning: {
    background: "var(--lumi-accent-soft)",
    color: "var(--lumi-fg-primary)",
    border: "1px solid var(--lumi-border)",
  },
  danger: {
    background: "color-mix(in srgb, var(--lumi-danger) 12%, var(--lumi-bg-subtle))",
    color: "var(--lumi-danger)",
    border: "1px solid color-mix(in srgb, var(--lumi-danger) 35%, var(--lumi-border))",
  },
};

function pillStyle(tone: PillTone = "neutral"): React.CSSProperties {
  const palette = PILL_PALETTES[tone];
  return {
    display: "inline-flex",
    alignItems: "center",
    verticalAlign: "middle",
    fontSize: 11,
    fontWeight: 600,
    lineHeight: 1.25,
    padding: "2px 8px",
    borderRadius: "999px",
    background: palette.background,
    color: palette.color,
    border: palette.border,
    whiteSpace: "nowrap",
  };
}

function actionButtonStyle(
  variant: "primary" | "secondary" | "ghost" | "danger" = "secondary",
  disabled = false,
): React.CSSProperties {
  return {
    minHeight: 44,
    padding: "8px 14px",
    borderRadius: "var(--lumi-radius-md)",
    fontSize: 13,
    fontWeight: 600,
    lineHeight: 1.25,
    display: "inline-flex",
    alignItems: "center",
    justifyContent: "center",
    gap: 6,
    cursor: disabled ? "not-allowed" : "pointer",
    opacity: disabled ? 0.55 : 1,
    border:
      variant === "primary"
        ? "1px solid var(--lumi-accent)"
        : variant === "danger"
          ? "1px solid var(--lumi-danger)"
          : "1px solid var(--lumi-border)",
    background:
      variant === "primary"
        ? "var(--lumi-accent)"
        : variant === "danger"
          ? "var(--lumi-danger)"
          : variant === "ghost"
            ? "transparent"
            : "var(--lumi-bg-surface)",
    color:
      variant === "primary" || variant === "danger"
        ? "var(--lumi-accent-fg)"
        : "var(--lumi-fg-primary)",
  };
}

function formatPhonetic(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (
    (trimmed.startsWith("/") && trimmed.endsWith("/")) ||
    (trimmed.startsWith("[") && trimmed.endsWith("]"))
  ) {
    return trimmed;
  }
  return `/${trimmed}/`;
}

function formatSyncTimestamp(epoch: number | null): string {
  if (epoch === null || !Number.isFinite(epoch)) return "尚未同步";
  const ms = epoch > 1_000_000_000_000 ? epoch : epoch * 1000;
  return new Date(ms).toLocaleString("zh-CN", {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function renderHighlightedSentence(sentence: string, word: string): React.ReactNode {
  const needle = word.trim();
  if (!sentence || !needle) {
    return sentence;
  }
  const re = new RegExp(`(${escapeRegExp(needle)})`, "gi");
  const parts = sentence.split(re);
  if (parts.length <= 1) {
    return sentence;
  }
  const lowerNeedle = needle.toLowerCase();
  return parts.map((part, idx) =>
    part.toLowerCase() === lowerNeedle ? (
      <mark
        key={`${idx}-${part}`}
        style={{
          background: "var(--lumi-accent-soft)",
          color: "var(--lumi-fg-primary)",
          fontWeight: 700,
          padding: "0 3px",
          borderRadius: "var(--lumi-radius-sm)",
          border: "1px solid var(--lumi-border)",
        }}
      >
        {part}
      </mark>
    ) : (
      <React.Fragment key={idx}>{part}</React.Fragment>
    ),
  );
}

function extractEnclosingSentence(blockText: string, word: string): string {
  const trimmed = blockText.trim();
  if (!trimmed) return "";
  const sentences = trimmed
    .split(/(?<=[。！？!?;；]|\.(?=\s|$))/)
    .map((s) => s.trim())
    .filter(Boolean);
  if (sentences.length <= 1) return trimmed;
  const lowerWord = word.toLowerCase();
  return sentences.find((s) => s.toLowerCase().includes(lowerWord)) ?? sentences[0] ?? trimmed;
}

// ---------------------------------------------------------------------------
// 1. BookshelfCard
// ---------------------------------------------------------------------------

export interface BookshelfCardProps {
  id?: string;
  title: string;
  author?: string | null;
  format: LibraryFormatLike;
  linearChapters: number;
  totalChapters?: number;
  /** 0-based `ReadingCursor.chapter_index`, or `null`/`undefined` if unread. */
  chapterIndex?: number | null;
  language?: string | null;
  blobMissing?: boolean;
  fetchingBlob?: boolean;
  selected?: boolean;
  onOpen: () => void;
  onFetchBlob?: () => void;
}

export function BookshelfCard({
  id,
  title,
  author,
  format,
  linearChapters,
  totalChapters,
  chapterIndex,
  language,
  blobMissing = false,
  fetchingBlob = false,
  selected = false,
  onOpen,
  onFetchBlob,
}: BookshelfCardProps): React.ReactElement {
  const safeLinear = Math.max(0, Math.floor(Number.isFinite(linearChapters) ? linearChapters : 0));
  const safeChapter =
    chapterIndex === null || chapterIndex === undefined || !Number.isFinite(chapterIndex)
      ? 0
      : Math.max(0, Math.min(Math.floor(chapterIndex), safeLinear));
  const progressRatio = safeLinear > 0 ? Math.max(0, Math.min(1, safeChapter / safeLinear)) : 0;
  const progressPercent = Math.round(progressRatio * 100);
  const nonlinearCount =
    totalChapters !== undefined && totalChapters > safeLinear ? totalChapters - safeLinear : 0;
  const formatLabel = FORMAT_BADGE_LABELS[format];

  return (
    <article
      data-book-id={id}
      data-book-format={format}
      data-blob-missing={blobMissing ? "true" : "false"}
      style={{
        display: "flex",
        flexDirection: "column",
        gap: 10,
        padding: "14px",
        borderRadius: "var(--lumi-radius-lg)",
        border: selected ? "2px solid var(--lumi-accent)" : "1px solid var(--lumi-border)",
        background: "var(--lumi-bg-surface)",
        color: "var(--lumi-fg-primary)",
      }}
    >
      <button
        type="button"
        className="lumi-focusable"
        onClick={onOpen}
        aria-pressed={selected}
        style={{
          display: "flex",
          flexDirection: "column",
          alignItems: "stretch",
          gap: 8,
          width: "100%",
          minHeight: 44,
          padding: 0,
          border: "none",
          background: "transparent",
          color: "inherit",
          textAlign: "left",
          cursor: "pointer",
        }}
      >
        <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 6 }}>
          <span style={pillStyle("accent")}>{formatLabel}</span>
          {language ? <span style={pillStyle("neutral")}>{language}</span> : null}
          {blobMissing ? <span style={pillStyle("warning")}>原书未缓存</span> : null}
        </div>

        <h3
          style={{
            margin: 0,
            fontSize: 15,
            fontWeight: 700,
            lineHeight: 1.35,
            color: "var(--lumi-fg-primary)",
            wordBreak: "break-word",
          }}
        >
          {title}
        </h3>

        <div style={{ fontSize: 13, color: "var(--lumi-fg-secondary)", lineHeight: 1.3 }}>
          {author?.trim() ? author : "未知作者"}
        </div>

        <div
          style={{
            display: "flex",
            flexWrap: "wrap",
            alignItems: "center",
            justifyContent: "space-between",
            gap: 6,
            fontSize: 12,
            color: "var(--lumi-fg-muted)",
            marginTop: 2,
          }}
        >
          <span>
            共 {safeLinear} 章{nonlinearCount > 0 ? ` · ${nonlinearCount} 条脚注` : ""}
          </span>
          <span>
            {safeChapter} / {safeLinear} ({progressPercent}%)
          </span>
        </div>

        <div
          role="progressbar"
          aria-label={`${title} 阅读进度`}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={progressPercent}
          style={{
            width: "100%",
            height: 6,
            borderRadius: "999px",
            border: "1px solid var(--lumi-border)",
            background: "var(--lumi-bg-subtle)",
            overflow: "hidden",
          }}
        >
          <div
            style={{
              width: `${progressPercent}%`,
              height: "100%",
              background: "var(--lumi-accent)",
            }}
          />
        </div>
      </button>

      {blobMissing ? (
        <div
          style={{
            display: "flex",
            alignItems: "center",
            justifyContent: "space-between",
            flexWrap: "wrap",
            gap: 8,
            paddingTop: 8,
            borderTop: "1px solid var(--lumi-border)",
          }}
        >
          <span style={{ fontSize: 12, color: "var(--lumi-fg-secondary)" }}>
            离线原书文件缺失，仅可阅读文本投影
          </span>
          <button
            type="button"
            className="lumi-focusable"
            disabled={fetchingBlob || !onFetchBlob}
            onClick={() => onFetchBlob?.()}
            style={actionButtonStyle("secondary", fetchingBlob || !onFetchBlob)}
          >
            {fetchingBlob ? "正在拉取…" : "拉取离线原书"}
          </button>
        </div>
      ) : null}
    </article>
  );
}

// ---------------------------------------------------------------------------
// 2. ChapterTocList
// ---------------------------------------------------------------------------

export interface ChapterTocListProps {
  toc?: readonly TocEntryLike[];
  chapters?: readonly DocumentChapterSummaryLike[];
  activeChapterIndex: number;
  onSelectChapter: (chapterIndex: number, blockIndex?: number | null) => void;
  showNonlinearSection?: boolean;
}

export function ChapterTocList({
  toc = [],
  chapters = [],
  activeChapterIndex,
  onSelectChapter,
  showNonlinearSection = true,
}: ChapterTocListProps): React.ReactElement {
  const [viewTab, setViewTab] = React.useState<"toc" | "chapters">(
    toc.length > 0 ? "toc" : "chapters",
  );

  React.useEffect(() => {
    if (toc.length === 0 && viewTab === "toc") {
      setViewTab("chapters");
    }
  }, [toc.length, viewTab]);

  const chapterMap = React.useMemo(() => {
    const map = new Map<number, DocumentChapterSummaryLike>();
    for (const ch of chapters) {
      map.set(ch.chapter_index, ch);
    }
    return map;
  }, [chapters]);

  const linearChapters = React.useMemo(
    () => chapters.filter((ch) => !ch.is_nonlinear),
    [chapters],
  );
  const nonlinearChapters = React.useMemo(
    () => chapters.filter((ch) => ch.is_nonlinear),
    [chapters],
  );

  const hasBothLists = toc.length > 0 && linearChapters.length > 0;
  const showingToc = toc.length > 0 && viewTab === "toc";

  if (toc.length === 0 && chapters.length === 0) {
    return (
      <nav aria-label="章节目录" style={{ padding: "12px", fontSize: 13, color: "var(--lumi-fg-muted)" }}>
        暂无章节目录
      </nav>
    );
  }

  return (
    <nav
      aria-label="章节目录"
      style={{
        display: "flex",
        flexDirection: "column",
        gap: 12,
        color: "var(--lumi-fg-primary)",
      }}
    >
      {hasBothLists ? (
        <div role="tablist" aria-label="目录视图切换" style={{ display: "flex", gap: 6 }}>
          <button
            type="button"
            role="tab"
            aria-selected={showingToc}
            className="lumi-focusable"
            onClick={() => setViewTab("toc")}
            style={{
              ...actionButtonStyle(showingToc ? "primary" : "secondary"),
              flex: 1,
              fontSize: 12,
            }}
          >
            目录 ({toc.length})
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={!showingToc}
            className="lumi-focusable"
            onClick={() => setViewTab("chapters")}
            style={{
              ...actionButtonStyle(!showingToc ? "primary" : "secondary"),
              flex: 1,
              fontSize: 12,
            }}
          >
            正文章节 ({linearChapters.length})
          </button>
        </div>
      ) : null}

      {showingToc ? (
        <ol
          style={{
            listStyle: "none",
            margin: 0,
            padding: 0,
            display: "flex",
            flexDirection: "column",
            gap: 4,
          }}
        >
          {toc.map((entry, idx) => {
            const summary = chapterMap.get(entry.chapter_index);
            const isNonlinear = summary?.is_nonlinear === true;
            const isActive = entry.chapter_index === activeChapterIndex;
            const indentPx = Math.min(Math.max(0, entry.level), 6) * 14;
            return (
              <li key={`${entry.chapter_index}-${entry.block_index ?? "s"}-${idx}`}>
                <button
                  type="button"
                  className="lumi-focusable"
                  data-chapter-index={entry.chapter_index}
                  data-nonlinear={isNonlinear ? "true" : "false"}
                  aria-current={isActive ? "location" : undefined}
                  onClick={() => onSelectChapter(entry.chapter_index, entry.block_index)}
                  style={{
                    width: "100%",
                    minHeight: 44,
                    padding: `8px 10px 8px ${10 + indentPx}px`,
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: 8,
                    textAlign: "left",
                    borderRadius: "var(--lumi-radius-md)",
                    border: isActive
                      ? "1px solid var(--lumi-accent)"
                      : "1px solid transparent",
                    background: isActive ? "var(--lumi-accent-soft)" : "transparent",
                    color: isActive ? "var(--lumi-accent)" : "var(--lumi-fg-primary)",
                    fontSize: entry.level === 0 ? 14 : 13,
                    fontWeight: isActive || entry.level === 0 ? 600 : 400,
                    cursor: "pointer",
                  }}
                >
                  <span style={{ flex: 1, minWidth: 0, wordBreak: "break-word" }}>
                    {entry.title}
                  </span>
                  {isNonlinear ? <span style={pillStyle("neutral")}>脚注</span> : null}
                </button>
              </li>
            );
          })}
        </ol>
      ) : (
        <ol
          style={{
            listStyle: "none",
            margin: 0,
            padding: 0,
            display: "flex",
            flexDirection: "column",
            gap: 4,
          }}
        >
          {linearChapters.map((ch) => {
            const isActive = ch.chapter_index === activeChapterIndex;
            return (
              <li key={ch.chapter_index}>
                <button
                  type="button"
                  className="lumi-focusable"
                  data-chapter-index={ch.chapter_index}
                  data-nonlinear="false"
                  aria-current={isActive ? "location" : undefined}
                  onClick={() => onSelectChapter(ch.chapter_index, null)}
                  style={{
                    width: "100%",
                    minHeight: 44,
                    padding: "8px 10px",
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: 8,
                    textAlign: "left",
                    borderRadius: "var(--lumi-radius-md)",
                    border: isActive
                      ? "1px solid var(--lumi-accent)"
                      : "1px solid var(--lumi-border)",
                    background: isActive ? "var(--lumi-accent-soft)" : "var(--lumi-bg-surface)",
                    color: isActive ? "var(--lumi-accent)" : "var(--lumi-fg-primary)",
                    fontSize: 13,
                    fontWeight: isActive ? 700 : 500,
                    cursor: "pointer",
                  }}
                >
                  <span style={{ flex: 1, minWidth: 0, wordBreak: "break-word" }}>
                    {ch.title || `第 ${ch.chapter_index + 1} 章`}
                  </span>
                  <span style={{ fontSize: 11, color: "var(--lumi-fg-muted)", flexShrink: 0 }}>
                    {ch.block_count} 段
                  </span>
                </button>
              </li>
            );
          })}
        </ol>
      )}

      {showNonlinearSection && nonlinearChapters.length > 0 ? (
        <section
          aria-label="非线性脚注与附录"
          style={{
            paddingTop: 10,
            borderTop: "1px solid var(--lumi-border)",
            display: "flex",
            flexDirection: "column",
            gap: 6,
          }}
        >
          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 6,
              fontSize: 12,
              fontWeight: 600,
              color: "var(--lumi-fg-secondary)",
            }}
          >
            <span>脚注 / 非线性章节 ({nonlinearChapters.length})</span>
            <span style={{ fontSize: 11, fontWeight: 400, color: "var(--lumi-fg-muted)" }}>
              预览不改进度
            </span>
          </div>
          <ul
            style={{
              listStyle: "none",
              margin: 0,
              padding: 0,
              display: "flex",
              flexDirection: "column",
              gap: 4,
            }}
          >
            {nonlinearChapters.map((ch) => {
              const isActive = ch.chapter_index === activeChapterIndex;
              return (
                <li key={ch.chapter_index}>
                  <button
                    type="button"
                    className="lumi-focusable"
                    data-chapter-index={ch.chapter_index}
                    data-nonlinear="true"
                    aria-current={isActive ? "location" : undefined}
                    onClick={() => onSelectChapter(ch.chapter_index, null)}
                    style={{
                      width: "100%",
                      minHeight: 44,
                      padding: "8px 10px",
                      display: "flex",
                      alignItems: "center",
                      justifyContent: "space-between",
                      gap: 8,
                      textAlign: "left",
                      borderRadius: "var(--lumi-radius-md)",
                      border: isActive
                        ? "1px solid var(--lumi-accent)"
                        : "1px dashed var(--lumi-border)",
                      background: isActive ? "var(--lumi-accent-soft)" : "var(--lumi-bg-subtle)",
                      color: isActive ? "var(--lumi-accent)" : "var(--lumi-fg-secondary)",
                      fontSize: 12,
                      fontWeight: isActive ? 700 : 500,
                      cursor: "pointer",
                    }}
                  >
                    <span style={{ flex: 1, minWidth: 0, wordBreak: "break-word" }}>
                      {ch.title || `脚注 #${ch.chapter_index + 1}`}
                    </span>
                    <span style={pillStyle("neutral")}>非线性</span>
                  </button>
                </li>
              );
            })}
          </ul>
        </section>
      ) : null}
    </nav>
  );
}

// ---------------------------------------------------------------------------
// 3. BilingualBlockList
// ---------------------------------------------------------------------------

export interface BilingualSourceBlock {
  blockIndex: number;
  text: string;
}

export interface BilingualBlockListProps {
  blocks: readonly BilingualSourceBlock[];
  mode: BilingualDisplayModeLike;
  translations?:
    | Readonly<Record<number, TranslatedBlockItemLike | undefined>>
    | ReadonlyMap<number, TranslatedBlockItemLike>;
  loadingBlockIndices?: ReadonlySet<number> | readonly number[];
  activeBlockIndex?: number | null;
  onSelectBlock?: (blockIndex: number) => void;
  onRequestTranslateBlock?: (blockIndex: number) => void;
  onDoubleClickWord?: (info: {
    word: string;
    blockIndex: number;
    contextSentence: string;
  }) => void;
  targetLangLabel?: string;
}

function getTranslationForBlock(
  translations: BilingualBlockListProps["translations"],
  blockIndex: number,
): TranslatedBlockItemLike | undefined {
  if (!translations) return undefined;
  if (translations instanceof Map) {
    return translations.get(blockIndex);
  }
  return (translations as Readonly<Record<number, TranslatedBlockItemLike | undefined>>)[
    blockIndex
  ];
}

function isBlockLoading(
  loading: BilingualBlockListProps["loadingBlockIndices"],
  blockIndex: number,
): boolean {
  if (!loading) return false;
  if (loading instanceof Set) {
    return loading.has(blockIndex);
  }
  return Array.isArray(loading) && loading.includes(blockIndex);
}

export function BilingualBlockList({
  blocks,
  mode,
  translations,
  loadingBlockIndices,
  activeBlockIndex = null,
  onSelectBlock,
  onRequestTranslateBlock,
  onDoubleClickWord,
  targetLangLabel,
}: BilingualBlockListProps): React.ReactElement {
  const showTranslation = mode !== "original";
  const isSideBySide = mode === "side_by_side";

  const handleSourceDoubleClick = (block: BilingualSourceBlock): void => {
    if (!onDoubleClickWord || typeof window === "undefined") return;
    const sel = window.getSelection()?.toString().trim() ?? "";
    const cleaned = sel.replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu, "");
    if (!cleaned) return;
    onDoubleClickWord({
      word: cleaned,
      blockIndex: block.blockIndex,
      contextSentence: extractEnclosingSentence(block.text, cleaned),
    });
  };

  return (
    <div
      data-bilingual-mode={mode}
      className="lumi-bilingual-list"
      style={{
        display: "flex",
        flexDirection: "column",
        gap: isSideBySide ? 18 : 16,
        fontFamily: "var(--lumi-font-serif)",
        color: "var(--lumi-fg-primary)",
      }}
    >
      <style>{`
        .lumi-bilingual-row-side {
          display: grid;
          grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
          gap: 16px;
          align-items: start;
        }
        @media (max-width: 680px) {
          .lumi-bilingual-row-side {
            grid-template-columns: minmax(0, 1fr);
            gap: 8px;
          }
        }
      `}</style>
      {blocks.map((block) => {
        const translated = showTranslation
          ? getTranslationForBlock(translations, block.blockIndex)
          : undefined;
        const loading = showTranslation && isBlockLoading(loadingBlockIndices, block.blockIndex);
        const isActive = activeBlockIndex === block.blockIndex;

        return (
          <div
            key={block.blockIndex}
            data-block-index={block.blockIndex}
            className={isSideBySide ? "lumi-bilingual-row-side" : undefined}
            onClick={onSelectBlock ? () => onSelectBlock(block.blockIndex) : undefined}
            style={{
              display: isSideBySide ? undefined : "flex",
              flexDirection: isSideBySide ? undefined : "column",
              gap: isSideBySide ? undefined : 8,
              padding: "6px 10px",
              borderRadius: "var(--lumi-radius-md)",
              borderLeft: isActive
                ? "3px solid var(--lumi-accent)"
                : "3px solid transparent",
              background: isActive ? "var(--lumi-bg-subtle)" : "transparent",
            }}
          >
            {/* Pure unmodified source text node: guarantees DOM selection offsets stay 100% invariant */}
            <p
              data-lumi-source="true"
              onDoubleClick={() => handleSourceDoubleClick(block)}
              style={{
                margin: 0,
                fontSize: 17,
                lineHeight: 1.82,
                color: "var(--lumi-fg-primary)",
                whiteSpace: "pre-wrap",
                wordBreak: "break-word",
              }}
            >
              {block.text}
            </p>

            {showTranslation ? (
              <div
                data-lumi-translation="true"
                aria-live="polite"
                aria-busy={loading}
                style={{
                  padding: isSideBySide ? "6px 12px" : "6px 0 6px 12px",
                  borderLeft: "2px solid var(--lumi-border)",
                  background: isSideBySide ? "var(--lumi-bg-subtle)" : "transparent",
                  borderRadius: isSideBySide ? "var(--lumi-radius-sm)" : 0,
                  fontFamily: "var(--lumi-font-sans)",
                  display: "flex",
                  flexDirection: "column",
                  gap: 6,
                  minWidth: 0,
                }}
              >
                {loading ? (
                  <div
                    role="status"
                    aria-label="正在翻译段落"
                    style={{ display: "flex", flexDirection: "column", gap: 6 }}
                  >
                    <div
                      style={{
                        height: 12,
                        width: "88%",
                        borderRadius: "var(--lumi-radius-sm)",
                        background: "var(--lumi-bg-subtle)",
                        border: "1px solid var(--lumi-border)",
                      }}
                    />
                    <div
                      style={{
                        height: 12,
                        width: "64%",
                        borderRadius: "var(--lumi-radius-sm)",
                        background: "var(--lumi-bg-subtle)",
                        border: "1px solid var(--lumi-border)",
                      }}
                    />
                    <span style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>正在翻译…</span>
                  </div>
                ) : translated ? (
                  <>
                    <p
                      style={{
                        margin: 0,
                        fontSize: 15,
                        lineHeight: 1.72,
                        color: "var(--lumi-fg-secondary)",
                        whiteSpace: "pre-wrap",
                        wordBreak: "break-word",
                      }}
                    >
                      {translated.translated_text}
                    </p>
                    <div
                      style={{
                        display: "flex",
                        flexWrap: "wrap",
                        alignItems: "center",
                        gap: 6,
                        fontSize: 11,
                        color: "var(--lumi-fg-muted)",
                      }}
                    >
                      <span style={pillStyle(translated.cached ? "neutral" : "accent")}>
                        {translated.cached ? "已缓存" : "已翻译"}
                      </span>
                      <span>{targetLangLabel ?? translated.target_lang}</span>
                    </div>
                  </>
                ) : onRequestTranslateBlock ? (
                  <div>
                    <button
                      type="button"
                      className="lumi-focusable"
                      onClick={(event) => {
                        event.stopPropagation();
                        onRequestTranslateBlock(block.blockIndex);
                      }}
                      style={{
                        ...actionButtonStyle("ghost"),
                        fontSize: 12,
                        padding: "6px 12px",
                        color: "var(--lumi-fg-secondary)",
                      }}
                    >
                      翻译此段
                    </button>
                  </div>
                ) : (
                  <span style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>待翻译</span>
                )}
              </div>
            ) : null}
          </div>
        );
      })}
    </div>
  );
}

// ---------------------------------------------------------------------------
// 4. InlineDictionaryPopover
// ---------------------------------------------------------------------------

export interface DictionaryVocabAnchor {
  document_id: string | null;
  chapter_index: number;
  block_index: number;
  sentence_index: number;
  context_sentence: string;
  source_title?: string | null;
}

export interface AddVocabPayload extends DictionaryVocabAnchor {
  word: string;
  normalized_lemma: string;
  phonetic: string | null;
  definition: string;
  translation: string | null;
}

export interface InlineDictionaryPopoverProps {
  open?: boolean;
  query: string;
  entry: DictionaryEntryLike | null;
  suggestions?: readonly DictionaryEntryLike[];
  loading?: boolean;
  error?: string | null;
  alreadySaved?: boolean;
  saving?: boolean;
  anchor: DictionaryVocabAnchor;
  /** Optional viewport coordinates for floating presentation; omit for inline card layout. */
  position?: { top: number; left: number } | null;
  onSelectSuggestion?: (entry: DictionaryEntryLike) => void;
  onAddVocab: (payload: AddVocabPayload) => void;
  onClose: () => void;
}

export function InlineDictionaryPopover({
  open = true,
  query,
  entry,
  suggestions = [],
  loading = false,
  error = null,
  alreadySaved = false,
  saving = false,
  anchor,
  position = null,
  onSelectSuggestion,
  onAddVocab,
  onClose,
}: InlineDictionaryPopoverProps): React.ReactElement | null {
  React.useEffect(() => {
    if (!open || typeof window === "undefined") return;
    const handleKeyDown = (event: KeyboardEvent): void => {
      if (event.key === "Escape") {
        event.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [open, onClose]);

  if (!open) return null;

  const displayWord = entry?.word || query;
  const formattedPhonetic = formatPhonetic(entry?.phonetic);
  const canAdd = Boolean(displayWord.trim()) && !saving && !alreadySaved;

  const floatingStyle: React.CSSProperties = position
    ? {
        position: "fixed",
        top: Math.max(12, position.top),
        left: Math.max(12, position.left),
        zIndex: 55,
        width: "min(380px, calc(100vw - 24px))",
        maxHeight: "min(440px, calc(100vh - 24px))",
        overflowY: "auto",
      }
    : {
        width: "100%",
        maxWidth: 460,
      };

  const handleAddClick = (): void => {
    const trimmedWord = displayWord.trim();
    if (!trimmedWord) return;
    const normalizedLemma = (entry?.lemma || trimmedWord).trim().toLowerCase();
    onAddVocab({
      word: trimmedWord,
      normalized_lemma: normalizedLemma,
      phonetic: entry?.phonetic ?? null,
      definition: entry?.definition ?? "",
      translation: entry?.translation ?? null,
      document_id: anchor.document_id,
      chapter_index: anchor.chapter_index,
      block_index: anchor.block_index,
      sentence_index: anchor.sentence_index,
      context_sentence: anchor.context_sentence,
      source_title: anchor.source_title ?? null,
    });
  };

  return (
    <div
      role="dialog"
      aria-modal="false"
      aria-label={`词典查词：${displayWord}`}
      style={{
        ...floatingStyle,
        display: "flex",
        flexDirection: "column",
        gap: 10,
        padding: "14px",
        borderRadius: "var(--lumi-radius-lg)",
        border: "1px solid var(--lumi-border)",
        background: "var(--lumi-bg-elevated)",
        color: "var(--lumi-fg-primary)",
        fontFamily: "var(--lumi-font-sans)",
      }}
    >
      <div
        style={{
          display: "flex",
          alignItems: "flex-start",
          justifyContent: "space-between",
          gap: 10,
        }}
      >
        <div style={{ flex: 1, minWidth: 0, display: "flex", flexDirection: "column", gap: 4 }}>
          <div style={{ display: "flex", flexWrap: "wrap", alignItems: "baseline", gap: 8 }}>
            <strong style={{ fontSize: 18, fontWeight: 700, wordBreak: "break-word" }}>
              {displayWord}
            </strong>
            {formattedPhonetic ? (
              <span style={{ fontSize: 13, color: "var(--lumi-fg-secondary)" }}>
                {formattedPhonetic}
              </span>
            ) : null}
            {entry?.pos ? <span style={pillStyle("accent")}>{entry.pos}</span> : null}
          </div>
          {entry && entry.lemma && entry.lemma.toLowerCase() !== displayWord.toLowerCase() ? (
            <span style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>
              词元：{entry.lemma}
            </span>
          ) : null}
        </div>
        <button
          type="button"
          className="lumi-focusable"
          aria-label="关闭词典卡片"
          onClick={onClose}
          style={{
            minWidth: 44,
            minHeight: 44,
            padding: 0,
            borderRadius: "var(--lumi-radius-md)",
            border: "1px solid var(--lumi-border)",
            background: "transparent",
            color: "var(--lumi-fg-secondary)",
            cursor: "pointer",
            fontSize: 15,
            flexShrink: 0,
          }}
        >
          ✕
        </button>
      </div>

      {loading ? (
        <p role="status" style={{ margin: 0, fontSize: 13, color: "var(--lumi-fg-muted)" }}>
          正在离线词典中查询…
        </p>
      ) : error ? (
        <p role="alert" style={{ margin: 0, fontSize: 13, color: "var(--lumi-danger)" }}>
          {error}
        </p>
      ) : entry ? (
        <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
          {entry.translation ? (
            <p
              style={{
                margin: 0,
                fontSize: 14,
                fontWeight: 600,
                lineHeight: 1.55,
                color: "var(--lumi-fg-primary)",
                whiteSpace: "pre-wrap",
                wordBreak: "break-word",
              }}
            >
              {entry.translation}
            </p>
          ) : null}
          {entry.definition ? (
            <p
              style={{
                margin: 0,
                fontSize: 13,
                lineHeight: 1.55,
                color: "var(--lumi-fg-secondary)",
                whiteSpace: "pre-wrap",
                wordBreak: "break-word",
              }}
            >
              {entry.definition}
            </p>
          ) : null}
        </div>
      ) : (
        <p style={{ margin: 0, fontSize: 13, color: "var(--lumi-fg-muted)" }}>
          离线词典未找到 “{query}” 的精确释义。
        </p>
      )}

      {!loading && suggestions.length > 0 ? (
        <div
          style={{
            display: "flex",
            flexDirection: "column",
            gap: 4,
            paddingTop: 6,
            borderTop: "1px solid var(--lumi-border)",
          }}
        >
          <span style={{ fontSize: 11, fontWeight: 600, color: "var(--lumi-fg-muted)" }}>
            相近词条
          </span>
          <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
            {suggestions.slice(0, 6).map((cand) => (
              <button
                key={`${cand.word}-${cand.lemma}`}
                type="button"
                className="lumi-focusable"
                onClick={() => onSelectSuggestion?.(cand)}
                style={{
                  ...actionButtonStyle("secondary", !onSelectSuggestion),
                  fontSize: 12,
                  padding: "6px 10px",
                }}
              >
                {cand.word}
              </button>
            ))}
          </div>
        </div>
      ) : null}

      {anchor.context_sentence ? (
        <div
          style={{
            padding: "8px 10px",
            borderRadius: "var(--lumi-radius-sm)",
            border: "1px solid var(--lumi-border)",
            background: "var(--lumi-bg-subtle)",
            fontSize: 12,
            lineHeight: 1.5,
            color: "var(--lumi-fg-secondary)",
          }}
        >
          {renderHighlightedSentence(anchor.context_sentence, displayWord)}
        </div>
      ) : null}

      <div
        style={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 8,
          paddingTop: 4,
        }}
      >
        <span style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>
          第 {anchor.chapter_index + 1} 章 · 第 {anchor.block_index + 1} 段 · 句{" "}
          {anchor.sentence_index + 1}
        </span>
        <button
          type="button"
          className="lumi-focusable"
          disabled={!canAdd}
          onClick={handleAddClick}
          style={actionButtonStyle(alreadySaved ? "secondary" : "primary", !canAdd)}
        >
          {alreadySaved ? "✓ 已在生词本" : saving ? "正在保存…" : "＋ 加入生词本"}
        </button>
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------
// 5. FsrsReviewCard
// ---------------------------------------------------------------------------

export interface FsrsReviewCardProps {
  card: VocabCardLike;
  revealed?: boolean;
  onRevealedChange?: (revealed: boolean) => void;
  submitting?: boolean;
  onRate: (cardId: string, rating: VocabReviewRatingLike) => void;
  onJumpToSource?: (anchor: {
    document_id: string;
    chapter_index: number;
    block_index: number;
    sentence_index: number;
  }) => void;
  onDelete?: (cardId: string) => void;
  enableKeyboardShortcuts?: boolean;
}

export function FsrsReviewCard({
  card,
  revealed: controlledRevealed,
  onRevealedChange,
  submitting = false,
  onRate,
  onJumpToSource,
  onDelete,
  enableKeyboardShortcuts = false,
}: FsrsReviewCardProps): React.ReactElement {
  const [internalRevealed, setInternalRevealed] = React.useState(false);

  React.useEffect(() => {
    setInternalRevealed(false);
  }, [card.id]);

  const isRevealed = controlledRevealed !== undefined ? controlledRevealed : internalRevealed;
  const setRevealed = React.useCallback(
    (next: boolean) => {
      if (controlledRevealed === undefined) {
        setInternalRevealed(next);
      }
      onRevealedChange?.(next);
    },
    [controlledRevealed, onRevealedChange],
  );

  const handleKeyDown = (event: React.KeyboardEvent<HTMLElement>): void => {
    if (!enableKeyboardShortcuts || submitting) return;
    const target = event.target as HTMLElement | null;
    if (
      target &&
      (target.tagName === "INPUT" ||
        target.tagName === "TEXTAREA" ||
        target.tagName === "SELECT" ||
        target.isContentEditable)
    ) {
      return;
    }
    if (!isRevealed && (event.key === " " || event.key === "Enter")) {
      if (target?.tagName === "BUTTON") return;
      event.preventDefault();
      setRevealed(true);
      return;
    }
    if (isRevealed) {
      if (event.key === "1") {
        event.preventDefault();
        onRate(card.id, "again");
      } else if (event.key === "2") {
        event.preventDefault();
        onRate(card.id, "hard");
      } else if (event.key === "3") {
        event.preventDefault();
        onRate(card.id, "good");
      } else if (event.key === "4") {
        event.preventDefault();
        onRate(card.id, "easy");
      }
    }
  };

  const formattedPhonetic = formatPhonetic(card.phonetic);
  const stateLabel = VOCAB_STATE_LABELS[card.fsrs.state];

  return (
    <section
      aria-label={`生词复习卡片：${card.word}`}
      tabIndex={enableKeyboardShortcuts ? 0 : undefined}
      onKeyDown={handleKeyDown}
      className={enableKeyboardShortcuts ? "lumi-focusable" : undefined}
      style={{
        display: "flex",
        flexDirection: "column",
        gap: 16,
        padding: "20px",
        borderRadius: "var(--lumi-radius-lg)",
        border: "1px solid var(--lumi-border)",
        background: "var(--lumi-bg-surface)",
        color: "var(--lumi-fg-primary)",
        fontFamily: "var(--lumi-font-sans)",
      }}
    >
      {/* Front */}
      <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
        <div
          style={{
            display: "flex",
            alignItems: "center",
            justifyContent: "space-between",
            flexWrap: "wrap",
            gap: 8,
          }}
        >
          <div style={{ display: "flex", alignItems: "baseline", flexWrap: "wrap", gap: 10 }}>
            <h3 style={{ margin: 0, fontSize: 26, fontWeight: 700, letterSpacing: "-0.01em" }}>
              {card.word}
            </h3>
            {formattedPhonetic ? (
              <span style={{ fontSize: 15, color: "var(--lumi-fg-secondary)" }}>
                {formattedPhonetic}
              </span>
            ) : null}
          </div>
          {onDelete ? (
            <button
              type="button"
              className="lumi-focusable"
              aria-label={`删除生词 ${card.word}`}
              disabled={submitting}
              onClick={() => onDelete(card.id)}
              style={{
                ...actionButtonStyle("ghost", submitting),
                color: "var(--lumi-fg-muted)",
                fontSize: 12,
              }}
            >
              删除
            </button>
          ) : null}
        </div>

        {card.context_sentence ? (
          <blockquote
            style={{
              margin: 0,
              padding: "12px 14px",
              borderLeft: "3px solid var(--lumi-accent)",
              borderRadius: "var(--lumi-radius-sm)",
              background: "var(--lumi-bg-subtle)",
              fontFamily: "var(--lumi-font-serif)",
              fontSize: 16,
              lineHeight: 1.7,
              color: "var(--lumi-fg-primary)",
            }}
          >
            {renderHighlightedSentence(card.context_sentence, card.word)}
          </blockquote>
        ) : null}

        <div
          style={{
            display: "flex",
            alignItems: "center",
            justifyContent: "space-between",
            flexWrap: "wrap",
            gap: 8,
          }}
        >
          <span style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>
            {card.source_title ? `${card.source_title} · ` : ""}第 {card.chapter_index + 1} 章 · 第{" "}
            {card.block_index + 1} 段 · 句 {card.sentence_index + 1}
          </span>
          {card.document_id && onJumpToSource ? (
            <button
              type="button"
              className="lumi-focusable"
              onClick={() =>
                onJumpToSource({
                  document_id: card.document_id!,
                  chapter_index: card.chapter_index,
                  block_index: card.block_index,
                  sentence_index: card.sentence_index,
                })
              }
              style={{
                ...actionButtonStyle("secondary"),
                fontSize: 12,
                padding: "6px 12px",
              }}
            >
              ↗ 跳回原书原句
            </button>
          ) : null}
        </div>
      </div>

      {/* Back / Reveal */}
      {!isRevealed ? (
        <div style={{ paddingTop: 6, borderTop: "1px solid var(--lumi-border)" }}>
          <button
            type="button"
            className="lumi-focusable"
            onClick={() => setRevealed(true)}
            style={{
              ...actionButtonStyle("primary"),
              width: "100%",
              fontSize: 14,
            }}
          >
            显示释义
          </button>
        </div>
      ) : (
        <div
          aria-live="polite"
          style={{
            display: "flex",
            flexDirection: "column",
            gap: 12,
            paddingTop: 14,
            borderTop: "1px solid var(--lumi-border)",
          }}
        >
          <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
            {card.translation ? (
              <p
                style={{
                  margin: 0,
                  fontSize: 16,
                  fontWeight: 600,
                  lineHeight: 1.6,
                  color: "var(--lumi-fg-primary)",
                  whiteSpace: "pre-wrap",
                  wordBreak: "break-word",
                }}
              >
                {card.translation}
              </p>
            ) : null}
            {card.definition ? (
              <p
                style={{
                  margin: 0,
                  fontSize: 14,
                  lineHeight: 1.6,
                  color: "var(--lumi-fg-secondary)",
                  whiteSpace: "pre-wrap",
                  wordBreak: "break-word",
                }}
              >
                {card.definition}
              </p>
            ) : null}
            {!card.translation && !card.definition ? (
              <p style={{ margin: 0, fontSize: 13, color: "var(--lumi-fg-muted)" }}>暂无释义</p>
            ) : null}
          </div>

          <div
            aria-label="FSRS 记忆参数"
            style={{ display: "flex", flexWrap: "wrap", gap: 6 }}
          >
            <span style={pillStyle("accent")}>{stateLabel}</span>
            <span style={pillStyle("neutral")}>
              稳定度 S {card.fsrs.stability.toFixed(1)}d
            </span>
            <span style={pillStyle("neutral")}>
              难度 D {card.fsrs.difficulty.toFixed(1)}
            </span>
            <span style={pillStyle("neutral")}>复习 {card.fsrs.reps} 次</span>
            {card.fsrs.lapses > 0 ? (
              <span style={pillStyle("warning")}>遗忘 {card.fsrs.lapses} 次</span>
            ) : null}
          </div>

          <div
            role="group"
            aria-label="FSRS 复习评分"
            style={{
              display: "grid",
              gridTemplateColumns: "repeat(auto-fit, minmax(110px, 1fr))",
              gap: 8,
            }}
          >
            {RATING_OPTIONS.map((opt) => {
              const palette = PILL_PALETTES[opt.tone];
              return (
                <button
                  key={opt.rating}
                  type="button"
                  className="lumi-focusable"
                  disabled={submitting}
                  onClick={() => onRate(card.id, opt.rating)}
                  style={{
                    minHeight: 44,
                    padding: "8px 10px",
                    borderRadius: "var(--lumi-radius-md)",
                    border: palette.border,
                    background: palette.background,
                    color: palette.color,
                    fontSize: 13,
                    fontWeight: 600,
                    cursor: submitting ? "not-allowed" : "pointer",
                    opacity: submitting ? 0.55 : 1,
                    display: "inline-flex",
                    alignItems: "center",
                    justifyContent: "center",
                    gap: 4,
                  }}
                >
                  <span>{opt.label}</span>
                  {enableKeyboardShortcuts ? (
                    <span aria-hidden style={{ fontSize: 11, opacity: 0.75 }}>
                      [{opt.shortcut}]
                    </span>
                  ) : null}
                </button>
              );
            })}
          </div>
        </div>
      )}
    </section>
  );
}

// ---------------------------------------------------------------------------
// 6. E2eeStatusCard
// ---------------------------------------------------------------------------

export interface E2eeStatusCardProps {
  status: E2eeStatusSnapshotLike;
  syncing?: boolean;
  onSync: () => void;
  onUnlock?: () => void;
  onConfigure?: () => void;
}

export function E2eeStatusCard({
  status,
  syncing = false,
  onSync,
  onUnlock,
  onConfigure,
}: E2eeStatusCardProps): React.ReactElement {
  const backendLabel = E2EE_BACKEND_LABELS[status.backend];
  const lockBadge: { label: string; tone: PillTone } = !status.enabled
    ? { label: "未启用", tone: "neutral" }
    : !status.initialized
      ? { label: "未初始化", tone: "warning" }
      : status.unlocked
        ? { label: "已解锁", tone: "success" }
        : { label: "已锁定", tone: "danger" };

  const syncDisabled = syncing || !status.enabled || !status.unlocked;

  return (
    <section
      aria-label="端到端加密同步状态"
      data-e2ee-backend={status.backend}
      data-e2ee-unlocked={status.unlocked ? "true" : "false"}
      style={{
        display: "flex",
        flexDirection: "column",
        gap: 12,
        padding: "16px",
        borderRadius: "var(--lumi-radius-lg)",
        border: "1px solid var(--lumi-border)",
        background: "var(--lumi-bg-surface)",
        color: "var(--lumi-fg-primary)",
        fontFamily: "var(--lumi-font-sans)",
      }}
    >
      <div
        style={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          flexWrap: "wrap",
          gap: 8,
        }}
      >
        <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
          <h3 style={{ margin: 0, fontSize: 15, fontWeight: 700 }}>零知识 E2EE 保险库</h3>
          <span style={pillStyle("accent")}>{backendLabel}</span>
        </div>
        <span style={pillStyle(lockBadge.tone)}>{lockBadge.label}</span>
      </div>

      <dl
        style={{
          margin: 0,
          display: "grid",
          gridTemplateColumns: "repeat(auto-fit, minmax(120px, 1fr))",
          gap: 10,
          padding: "10px 12px",
          borderRadius: "var(--lumi-radius-md)",
          border: "1px solid var(--lumi-border)",
          background: "var(--lumi-bg-subtle)",
        }}
      >
        <div style={{ display: "flex", flexDirection: "column", gap: 2, minWidth: 0 }}>
          <dt style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>Vault ID</dt>
          <dd
            style={{
              margin: 0,
              fontSize: 13,
              fontWeight: 600,
              overflow: "hidden",
              textOverflow: "ellipsis",
              whiteSpace: "nowrap",
            }}
            title={status.vault_id ?? undefined}
          >
            {status.vault_id ?? "—"}
          </dd>
        </div>

        <div style={{ display: "flex", flexDirection: "column", gap: 2 }}>
          <dt style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>密钥代数</dt>
          <dd style={{ margin: 0, fontSize: 13, fontWeight: 600 }}>v{status.wrap_generation}</dd>
        </div>

        <div style={{ display: "flex", flexDirection: "column", gap: 2 }}>
          <dt style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>已知设备</dt>
          <dd style={{ margin: 0, fontSize: 13, fontWeight: 600 }}>{status.peers_known}</dd>
        </div>

        <div style={{ display: "flex", flexDirection: "column", gap: 2 }}>
          <dt style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>已同步原书</dt>
          <dd style={{ margin: 0, fontSize: 13, fontWeight: 600 }}>{status.blobs_synced}</dd>
        </div>
      </dl>

      <div
        style={{
          display: "flex",
          flexWrap: "wrap",
          gap: 12,
          fontSize: 12,
          color: "var(--lumi-fg-secondary)",
        }}
      >
        <span>最近同步：{formatSyncTimestamp(status.last_synced_at)}</span>
        {status.bucket_or_root ? <span>目录/桶：{status.bucket_or_root}</span> : null}
      </div>

      {status.last_error ? (
        <div
          role="alert"
          style={{
            padding: "8px 10px",
            borderRadius: "var(--lumi-radius-sm)",
            border: PILL_PALETTES.danger.border,
            background: PILL_PALETTES.danger.background,
            color: PILL_PALETTES.danger.color,
            fontSize: 12,
            lineHeight: 1.45,
            wordBreak: "break-word",
          }}
        >
          {status.last_error}
        </div>
      ) : null}

      <div style={{ display: "flex", flexWrap: "wrap", gap: 8 }}>
        <button
          type="button"
          className="lumi-focusable"
          disabled={syncDisabled}
          onClick={onSync}
          style={actionButtonStyle("primary", syncDisabled)}
        >
          {syncing ? "正在加密同步…" : "立即加密同步"}
        </button>
        {status.initialized && !status.unlocked && onUnlock ? (
          <button
            type="button"
            className="lumi-focusable"
            onClick={onUnlock}
            style={actionButtonStyle("secondary")}
          >
            解锁保险库
          </button>
        ) : null}
        {onConfigure ? (
          <button
            type="button"
            className="lumi-focusable"
            onClick={onConfigure}
            style={actionButtonStyle("ghost")}
          >
            配置同步
          </button>
        ) : null}
      </div>
    </section>
  );
}
