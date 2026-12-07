import DOMPurify from "dompurify";
import type { DocumentCoordinates } from "@lumi/contracts";
import { isSafeMediaHttpUrl } from "@lumi/ui";

const SAFE_PROTOCOL_RE = /^(?:https?:|mailto:|#)/i;
// Raster-only data: images allowed inline; image/svg+xml is explicitly excluded to prevent SVG XSS.
const SAFE_RASTER_DATA_IMG_RE = /^data:image\/(?:png|jpe?g|gif|webp|avif|bmp);/i;

let hookInstalled = false;

function isSafePublicMediaAttrUrl(raw: string): boolean {
  return isSafeMediaHttpUrl(raw.trim(), { blockPrivateIpLiterals: true });
}

function isSafeImgSrc(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed) return false;
  if (SAFE_RASTER_DATA_IMG_RE.test(trimmed)) return true;
  return isSafePublicMediaAttrUrl(trimmed);
}

function sanitizeSrcset(raw: string): string {
  const candidates = raw
    .split(",")
    .map((entry) => entry.trim())
    .filter(Boolean);
  const safe: string[] = [];
  for (const cand of candidates) {
    const firstSpace = cand.search(/\s/);
    const urlPart = firstSpace === -1 ? cand : cand.slice(0, firstSpace);
    if (isSafePublicMediaAttrUrl(urlPart)) {
      safe.push(cand);
    }
  }
  return safe.join(", ");
}

function ensureHook(): void {
  if (hookInstalled) return;
  hookInstalled = true;

  DOMPurify.addHook("beforeSanitizeAttributes", (node) => {
    if ((node.tagName === "IMG" || node.tagName === "SOURCE") && node.hasAttribute("srcset")) {
      const cleanSet = sanitizeSrcset(node.getAttribute("srcset") ?? "");
      if (cleanSet) {
        node.setAttribute("srcset", cleanSet);
      } else {
        node.removeAttribute("srcset");
      }
    }
  });

  DOMPurify.addHook("afterSanitizeAttributes", (node) => {
    if (node.tagName === "A") {
      const href = node.getAttribute("href") ?? "";
      if (!SAFE_PROTOCOL_RE.test(href.trim())) {
        node.removeAttribute("href");
      } else {
        node.setAttribute("target", "_blank");
        node.setAttribute("rel", "noopener noreferrer");
        node.setAttribute("referrerpolicy", "no-referrer");
      }
    }
    if (node.tagName === "IMG") {
      const src = node.getAttribute("src") ?? "";
      if (!isSafeImgSrc(src)) {
        node.removeAttribute("src");
      }
      if (node.hasAttribute("srcset")) {
        const cleanSet = sanitizeSrcset(node.getAttribute("srcset") ?? "");
        if (cleanSet) {
          node.setAttribute("srcset", cleanSet);
        } else {
          node.removeAttribute("srcset");
        }
      }
      node.setAttribute("loading", "lazy");
      node.setAttribute("referrerpolicy", "no-referrer");
    }
    if (
      node.tagName === "AUDIO" ||
      node.tagName === "VIDEO" ||
      node.tagName === "SOURCE" ||
      node.tagName === "TRACK"
    ) {
      const src = node.getAttribute("src") ?? "";
      if (src && !isSafePublicMediaAttrUrl(src)) {
        node.removeAttribute("src");
      }
      if (node.hasAttribute("srcset")) {
        const cleanSet = sanitizeSrcset(node.getAttribute("srcset") ?? "");
        if (cleanSet) {
          node.setAttribute("srcset", cleanSet);
        } else {
          node.removeAttribute("srcset");
        }
      }
      if (node.hasAttribute("poster")) {
        const poster = node.getAttribute("poster") ?? "";
        if (!isSafePublicMediaAttrUrl(poster)) {
          node.removeAttribute("poster");
        }
      }
      node.removeAttribute("autoplay");
      if (node.tagName === "AUDIO" || node.tagName === "VIDEO") {
        node.setAttribute("preload", "none");
        node.setAttribute("controls", "");
        node.setAttribute("referrerpolicy", "no-referrer");
      }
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
    FORBID_TAGS: ["script", "style", "iframe", "object", "embed", "form", "input", "button", "svg"],
    FORBID_ATTR: [
      "onerror",
      "onload",
      "onclick",
      "onmouseover",
      "style",
      "autoplay",
      "background",
      "dynsrc",
      "lowsrc",
    ],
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
