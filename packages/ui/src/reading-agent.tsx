import React from "react";
import { Dialog } from "@base-ui/react/dialog";

// Structural types assignable from `@lumi/contracts` DTOs (no `@lumi/contracts` dependency here).
// SECURITY INVARIANT: Never inject raw HTML in this module — all labels, coordinates,
// and quote prefixes render strictly as pure React text nodes.

export type AnchorStateLike = "ready" | "no_cursor" | "invalid_cursor";

export type FenceStrictnessLike = "sentence" | "block" | "chapter";

export type CitationStateLike = "verified" | "drifted" | "out_of_fence" | "unresolvable";

export interface FenceManifestLike {
  schema_version: number;
  document_id: string;
  revision_id: string;
  anchor_state: AnchorStateLike;
  strictness: FenceStrictnessLike;
  cursor_chapter: number;
  cursor_block: number;
  cursor_sentence: number;
  cursor_char_limit: number;
  visible_chapters: number;
  total_chapters: number;
  visible_chars: number;
  total_chars: number;
  dropped_cross_fence_spans: number;
  footnote_chapters_included: readonly number[];
  cursor_fingerprint: string;
}

export interface CitationAnchorLike {
  document_id: string;
  revision_id: string;
  chapter_index: number;
  block_index: number;
  sentence_index: number;
  char_start: number;
  char_end: number;
  quote_sha256: string;
  quote_prefix: string;
}

const STRICTNESS_LABELS: Record<FenceStrictnessLike, string> = {
  sentence: "Sentence",
  block: "Block",
  chapter: "Chapter",
};

const STRICTNESS_ZH: Record<FenceStrictnessLike, string> = {
  sentence: "逐句",
  block: "逐段",
  chapter: "逐章",
};

const ANCHOR_STATE_META: Record<
  AnchorStateLike,
  {
    label: string;
    background: string;
    color: string;
    border: string;
  }
> = {
  ready: {
    label: "ready · 围栏就绪",
    background: "color-mix(in srgb, var(--lumi-success) 14%, var(--lumi-bg-subtle))",
    color: "var(--lumi-success)",
    border: "1px solid color-mix(in srgb, var(--lumi-success) 35%, var(--lumi-border))",
  },
  no_cursor: {
    label: "no_cursor · 尚未定位",
    background: "var(--lumi-accent-soft)",
    color: "var(--lumi-accent)",
    border: "1px solid var(--lumi-border)",
  },
  invalid_cursor: {
    label: "invalid_cursor · 游标失效",
    background: "color-mix(in srgb, var(--lumi-danger) 12%, var(--lumi-bg-subtle))",
    color: "var(--lumi-danger)",
    border: "1px solid color-mix(in srgb, var(--lumi-danger) 35%, var(--lumi-border))",
  },
};

const CITATION_STATE_PALETTES: Record<
  CitationStateLike,
  { background: string; color: string; border: string; suffix: string }
> = {
  verified: {
    background: "var(--lumi-accent-soft)",
    color: "var(--lumi-accent)",
    border: "1px solid color-mix(in srgb, var(--lumi-accent) 35%, var(--lumi-border))",
    suffix: "",
  },
  drifted: {
    background: "var(--lumi-bg-subtle)",
    color: "var(--lumi-fg-primary)",
    border: "1px dashed var(--lumi-accent)",
    suffix: " ~",
  },
  out_of_fence: {
    background: "color-mix(in srgb, var(--lumi-danger) 12%, var(--lumi-bg-subtle))",
    color: "var(--lumi-danger)",
    border: "1px solid color-mix(in srgb, var(--lumi-danger) 35%, var(--lumi-border))",
    suffix: " !",
  },
  unresolvable: {
    background: "var(--lumi-bg-subtle)",
    color: "var(--lumi-fg-muted)",
    border: "1px dotted var(--lumi-border)",
    suffix: " ?",
  },
};

export interface SpoilerFenceBadgeProps {
  manifest?: FenceManifestLike | null;
  strictnessFallback?: FenceStrictnessLike;
  compact?: boolean;
}

export function SpoilerFenceBadge({
  manifest,
  strictnessFallback = "sentence",
  compact = false,
}: SpoilerFenceBadgeProps): React.ReactElement {
  const [detailsOpen, setDetailsOpen] = React.useState(false);
  const detailsId = React.useId();
  const anchorState: AnchorStateLike = manifest?.anchor_state ?? "no_cursor";
  const strictness: FenceStrictnessLike = manifest?.strictness ?? strictnessFallback;
  const stateMeta = ANCHOR_STATE_META[anchorState];
  const strictnessLabel = STRICTNESS_LABELS[strictness];
  const strictnessZh = STRICTNESS_ZH[strictness];
  const ceiling = manifest
    ? `${manifest.cursor_chapter}:${manifest.cursor_block}:${manifest.cursor_sentence}`
    : "—:—:—";
  const visibleChars = manifest?.visible_chars ?? 0;
  const totalChars = manifest?.total_chars ?? 0;
  const ratioPct =
    totalChars > 0 ? Math.min(100, Math.max(0, Math.round((visibleChars / totalChars) * 100))) : 0;
  const footnoteCount = manifest?.footnote_chapters_included.length ?? 0;
  const droppedCount = manifest?.dropped_cross_fence_spans ?? 0;

  const ariaSummary = manifest
    ? `防剧透围栏 ${anchorState}，上限 ${ceiling}，严格度 ${strictnessLabel}，可见 ${visibleChars} / ${totalChars} 字符（${ratioPct}%），包含 ${footnoteCount} 个脚注章节`
    : `防剧透围栏 ${anchorState}，严格度 ${strictnessLabel}，尚未生成上下文清单`;

  return (
    <div
      role="status"
      aria-label={ariaSummary}
      data-anchor-state={anchorState}
      data-fence-strictness={strictness}
      style={{
        display: "flex",
        flexWrap: "wrap",
        alignItems: "center",
        gap: compact ? 6 : 8,
        padding: compact ? "6px 10px" : "8px 12px",
        borderRadius: "var(--lumi-radius-md)",
        border: "1px solid var(--lumi-border)",
        background: "var(--lumi-bg-subtle)",
        fontSize: 12,
        color: "var(--lumi-fg-secondary)",
      }}
    >
      <span
        style={{
          display: "inline-flex",
          alignItems: "center",
          fontSize: 11,
          fontWeight: 700,
          lineHeight: 1.25,
          padding: "2px 8px",
          borderRadius: "999px",
          background: stateMeta.background,
          color: stateMeta.color,
          border: stateMeta.border,
          whiteSpace: "nowrap",
        }}
      >
        {stateMeta.label}
      </span>

      <span
        title={`严格度：${strictnessLabel}（${strictnessZh}）`}
        style={{
          display: "inline-flex",
          alignItems: "center",
          fontSize: 11,
          fontWeight: 600,
          lineHeight: 1.25,
          padding: "2px 8px",
          borderRadius: "999px",
          background: "var(--lumi-bg-surface)",
          color: "var(--lumi-fg-primary)",
          border: "1px solid var(--lumi-border)",
          whiteSpace: "nowrap",
        }}
      >
        {strictnessLabel}
      </span>

      <span
        title="当前允许检索的 chapter:block:sentence 上限坐标"
        style={{
          fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
          fontSize: 11,
          color: "var(--lumi-fg-primary)",
          fontWeight: 600,
        }}
      >
        上限 {ceiling}
      </span>

      <span style={{ fontSize: 11, color: "var(--lumi-fg-secondary)" }}>
        可见 {visibleChars.toLocaleString()} / {totalChars.toLocaleString()} 字
        {totalChars > 0 ? ` (${ratioPct}%)` : ""}
      </span>

      {manifest && !compact ? (
        <span style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>
          章节 {manifest.visible_chapters} / {manifest.total_chapters}
        </span>
      ) : null}

      <span
        title={
          footnoteCount > 0 && manifest
            ? `已纳入脚注章节索引：${manifest.footnote_chapters_included.join(", ")}`
            : "当前未纳入非线性脚注章节"
        }
        style={{
          display: "inline-flex",
          alignItems: "center",
          fontSize: 11,
          fontWeight: 600,
          padding: "1px 7px",
          borderRadius: "999px",
          background: "var(--lumi-bg-surface)",
          color: "var(--lumi-fg-muted)",
          border: "1px solid var(--lumi-border)",
          whiteSpace: "nowrap",
        }}
      >
        脚注 {footnoteCount}
      </span>

      {droppedCount > 0 ? (
        <span
          style={{
            fontSize: 11,
            fontWeight: 600,
            color: "var(--lumi-accent)",
          }}
        >
          已拦截 {droppedCount} 越界片段
        </span>
      ) : null}

      <button
        type="button"
        className="lumi-focusable lumi-touch-target lumi-fence-details-toggle"
        aria-expanded={detailsOpen}
        aria-controls={detailsId}
        aria-label={detailsOpen ? "收起防剧透围栏详情" : "展开防剧透围栏详情"}
        onClick={() => setDetailsOpen((prev) => !prev)}
        style={{
          marginLeft: "auto",
          display: "inline-flex",
          alignItems: "center",
          justifyContent: "center",
          minHeight: 32,
          padding: "4px 10px",
          borderRadius: "999px",
          border: "1px solid var(--lumi-border)",
          background: "var(--lumi-bg-surface)",
          color: "var(--lumi-fg-secondary)",
          fontSize: 11,
          fontWeight: 600,
          cursor: "pointer",
          touchAction: "manipulation",
          whiteSpace: "nowrap",
        }}
      >
        {detailsOpen ? "收起" : "详情"}
      </button>

      {detailsOpen ? (
        <dl
          id={detailsId}
          style={{
            flexBasis: "100%",
            margin: "4px 0 0",
            padding: "8px 10px",
            borderRadius: "var(--lumi-radius-sm)",
            border: "1px solid var(--lumi-border)",
            background: "var(--lumi-bg-surface)",
            display: "grid",
            gridTemplateColumns: "repeat(auto-fit, minmax(160px, 1fr))",
            gap: "6px 12px",
            fontSize: 11,
            lineHeight: 1.45,
          }}
        >
          <div>
            <dt style={{ color: "var(--lumi-fg-muted)", fontWeight: 600 }}>严格度</dt>
            <dd style={{ margin: 0, color: "var(--lumi-fg-primary)" }}>
              {strictnessLabel}（{strictnessZh}）
            </dd>
          </div>
          <div>
            <dt style={{ color: "var(--lumi-fg-muted)", fontWeight: 600 }}>
              上限坐标 (chapter:block:sentence)
            </dt>
            <dd
              style={{
                margin: 0,
                color: "var(--lumi-fg-primary)",
                fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
              }}
            >
              {ceiling}
            </dd>
          </div>
          <div>
            <dt style={{ color: "var(--lumi-fg-muted)", fontWeight: 600 }}>脚注章节索引</dt>
            <dd style={{ margin: 0, color: "var(--lumi-fg-primary)" }}>
              {footnoteCount > 0 && manifest
                ? manifest.footnote_chapters_included.join(", ")
                : "未纳入非线性脚注章节"}
            </dd>
          </div>
          {manifest ? (
            <>
              <div>
                <dt style={{ color: "var(--lumi-fg-muted)", fontWeight: 600 }}>可见章节</dt>
                <dd style={{ margin: 0, color: "var(--lumi-fg-primary)" }}>
                  {manifest.visible_chapters} / {manifest.total_chapters}
                </dd>
              </div>
              <div>
                <dt style={{ color: "var(--lumi-fg-muted)", fontWeight: 600 }}>修订版本</dt>
                <dd
                  style={{
                    margin: 0,
                    color: "var(--lumi-fg-primary)",
                    fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
                    wordBreak: "break-all",
                  }}
                >
                  {manifest.revision_id}
                </dd>
              </div>
              <div>
                <dt style={{ color: "var(--lumi-fg-muted)", fontWeight: 600 }}>围栏指纹</dt>
                <dd
                  style={{
                    margin: 0,
                    color: "var(--lumi-fg-primary)",
                    fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
                    wordBreak: "break-all",
                  }}
                >
                  {manifest.cursor_fingerprint}
                </dd>
              </div>
            </>
          ) : null}
        </dl>
      ) : null}
    </div>
  );
}

export interface CitationChipProps {
  anchor: CitationAnchorLike;
  state?: CitationStateLike;
  onSelect?: (anchor: CitationAnchorLike) => void;
  disabled?: boolean;
  docLabel?: string;
  showQuotePreview?: boolean;
}

export function CitationChip({
  anchor,
  state = "verified",
  onSelect,
  disabled = false,
  docLabel,
  showQuotePreview = false,
}: CitationChipProps): React.ReactElement {
  const [focused, setFocused] = React.useState(false);
  const previewId = React.useId();
  const labelDoc = (docLabel?.trim() || anchor.document_id).trim();
  const tag = `[${labelDoc}#${anchor.chapter_index}:${anchor.block_index}:${anchor.sentence_index}]`;
  const palette = CITATION_STATE_PALETTES[state];
  const quoteTip = anchor.quote_prefix.trim();
  const tooltip = quoteTip ? `${tag} — “${quoteTip}”` : tag;
  const ariaLabel = quoteTip
    ? `跳转引用 ${tag}（第 ${anchor.chapter_index + 1} 章第 ${anchor.block_index + 1} 段第 ${anchor.sentence_index + 1} 句）：${quoteTip}`
    : `跳转引用 ${tag}（第 ${anchor.chapter_index + 1} 章第 ${anchor.block_index + 1} 段第 ${anchor.sentence_index + 1} 句）`;
  const isDisabled = disabled || state === "out_of_fence" || state === "unresolvable" || !onSelect;
  const previewOpen = Boolean(quoteTip) && (showQuotePreview || focused);

  return (
    <span
      style={{
        display: "inline-flex",
        flexWrap: "wrap",
        alignItems: "center",
        gap: 6,
        verticalAlign: "middle",
        maxWidth: "100%",
      }}
    >
      <button
        type="button"
        className="lumi-focusable lumi-citation-chip"
        disabled={isDisabled}
        title={tooltip}
        aria-label={ariaLabel}
        aria-describedby={previewOpen ? previewId : undefined}
        data-citation-tag={tag}
        data-citation-doc={anchor.document_id}
        data-citation-chapter={anchor.chapter_index}
        data-citation-block={anchor.block_index}
        data-citation-sentence={anchor.sentence_index}
        data-citation-state={state}
        onFocus={() => setFocused(true)}
        onBlur={() => setFocused(false)}
        onClick={() => {
          if (!isDisabled) {
            onSelect(anchor);
          }
        }}
        style={{
          display: "inline-flex",
          alignItems: "center",
          gap: 4,
          minHeight: 36,
          padding: "6px 12px",
          borderRadius: "999px",
          background: palette.background,
          color: palette.color,
          border: palette.border,
          fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
          fontSize: 12,
          fontWeight: 600,
          lineHeight: 1.25,
          cursor: isDisabled ? "not-allowed" : "pointer",
          opacity: disabled ? 0.55 : 1,
          touchAction: "manipulation",
          verticalAlign: "middle",
          whiteSpace: "nowrap",
          maxWidth: "100%",
          overflow: "hidden",
          textOverflow: "ellipsis",
        }}
      >
        <span>
          {tag}
          {palette.suffix}
        </span>
      </button>
      {previewOpen ? (
        <span
          id={previewId}
          role="note"
          data-citation-preview="true"
          style={{
            fontSize: 11,
            lineHeight: 1.4,
            color: "var(--lumi-fg-secondary)",
            background: "var(--lumi-bg-subtle)",
            border: "1px solid var(--lumi-border)",
            borderRadius: "var(--lumi-radius-sm)",
            padding: "2px 8px",
            maxWidth: "100%",
            wordBreak: "break-word",
          }}
        >
          “{quoteTip}”
        </span>
      ) : null}
    </span>
  );
}

export interface DrawerDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  description?: string;
  width?: number;
  children: React.ReactNode;
}

export function DrawerDialog({
  open,
  onOpenChange,
  title,
  description,
  width = 520,
  children,
}: DrawerDialogProps): React.ReactElement {
  return (
    <Dialog.Root open={open} onOpenChange={onOpenChange}>
      <Dialog.Portal>
        <Dialog.Backdrop
          style={{
            position: "fixed",
            inset: 0,
            background: "rgba(0, 0, 0, 0.35)",
            zIndex: 50,
          }}
        />
        <Dialog.Popup
          style={{
            position: "fixed",
            top: 0,
            right: 0,
            bottom: 0,
            width: `min(${width}px, 100vw)`,
            height: "100dvh",
            maxHeight: "100dvh",
            display: "flex",
            flexDirection: "column",
            background: "var(--lumi-bg-elevated)",
            color: "var(--lumi-fg-primary)",
            borderLeft: "1px solid var(--lumi-border)",
            paddingTop: "calc(20px + var(--lumi-safe-top, 0px))",
            paddingRight: "calc(20px + var(--lumi-safe-right, 0px))",
            paddingBottom: "calc(20px + var(--lumi-safe-bottom, 0px))",
            paddingLeft: "calc(20px + var(--lumi-safe-left, 0px))",
            overflowY: "auto",
            zIndex: 51,
          }}
        >
          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 12,
              marginBottom: 8,
            }}
          >
            <Dialog.Title style={{ fontSize: 17, fontWeight: 700, margin: 0 }}>
              {title}
            </Dialog.Title>
            <Dialog.Close
              aria-label="关闭侧边抽屉"
              className="lumi-focusable"
              style={{
                minWidth: 44,
                minHeight: 44,
                borderRadius: "var(--lumi-radius-md)",
                border: "1px solid var(--lumi-border)",
                background: "transparent",
                color: "var(--lumi-fg-secondary)",
                cursor: "pointer",
              }}
            >
              ✕
            </Dialog.Close>
          </div>
          {description ? (
            <Dialog.Description
              style={{ fontSize: 13, color: "var(--lumi-fg-secondary)", margin: "0 0 14px" }}
            >
              {description}
            </Dialog.Description>
          ) : null}
          <div style={{ flex: 1, minHeight: 0, display: "flex", flexDirection: "column", gap: 14 }}>
            {children}
          </div>
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
