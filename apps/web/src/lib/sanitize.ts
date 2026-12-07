import DOMPurify from "dompurify";
import type { DocumentCoordinates } from "@lumi/contracts";

const SAFE_PROTOCOL_RE = /^(?:https?:|mailto:|#)/i;

let hookInstalled = false;

function ensureHook(): void {
  if (hookInstalled) return;
  hookInstalled = true;

  DOMPurify.addHook("afterSanitizeAttributes", (node) => {
    if (node.tagName === "A") {
      const href = node.getAttribute("href") ?? "";
      if (!SAFE_PROTOCOL_RE.test(href.trim())) {
        node.removeAttribute("href");
      } else {
        node.setAttribute("target", "_blank");
        node.setAttribute("rel", "noopener noreferrer");
      }
    }
    if (node.tagName === "IMG") {
      const src = node.getAttribute("src") ?? "";
      if (!/^(?:https?:|data:image\/)/i.test(src.trim())) {
        node.removeAttribute("src");
      }
      node.setAttribute("loading", "lazy");
    }
  });
}

/**
 * Final untrusted HTML sanitization boundary before rendering in React.
 */
export function sanitizeArticleHtml(untrustedHtml: string): string {
  ensureHook();
  return DOMPurify.sanitize(untrustedHtml, {
    USE_PROFILES: { html: true },
    FORBID_TAGS: ["script", "style", "iframe", "object", "embed", "form", "input", "button"],
    FORBID_ATTR: ["onerror", "onload", "onclick", "onmouseover", "style"],
  });
}

/**
 * Slices coordinate-indexed plain text into addressable sentences using `lumi-core` offsets.
 */
export function sliceCoordinateSentences(
  plainText: string,
  sentenceOffsets: readonly number[] | undefined,
): string[] {
  const chars = Array.from(plainText);
  if (chars.length === 0) return [];
  if (!sentenceOffsets || sentenceOffsets.length === 0) {
    return [plainText.trim()].filter(Boolean);
  }
  const sentences: string[] = [];
  for (let i = 0; i < sentenceOffsets.length; i += 1) {
    const start = sentenceOffsets[i] ?? 0;
    const end = sentenceOffsets[i + 1] ?? chars.length;
    const text = chars.slice(start, end).join("").trim();
    if (text.length > 0) {
      sentences.push(text);
    }
  }
  return sentences;
}

/**
 * Resolves the 0-based `block_index` containing `sentenceIndex` using `DocumentCoordinates`
 * Unicode code-point offsets so reading cursors and annotations record accurate block anchors.
 */
export function resolveBlockIndexForSentence(
  coordinates: DocumentCoordinates | null | undefined,
  sentenceIndex: number,
): number {
  if (!coordinates || coordinates.block_offsets.length === 0) {
    return 0;
  }
  const sentOffset = coordinates.sentence_offsets[sentenceIndex] ?? 0;
  let blockIdx = 0;
  for (let i = 0; i < coordinates.block_offsets.length; i += 1) {
    const bOff = coordinates.block_offsets[i] ?? 0;
    if (bOff <= sentOffset) {
      blockIdx = i;
    } else {
      break;
    }
  }
  return blockIdx;
}
