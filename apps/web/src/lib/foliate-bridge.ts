import type { DocumentChapterSummary, DocumentCoordinates } from "@lumi/contracts";
import { cfiFromSpineAndOffset, collapseCfi, tryParseCfi } from "../vendor/foliate-js/cfi";

/** Must stay in lockstep with `lumi_core::coordinates::COORD_ALGO_VERSION`. */
export const COORD_ALGO_VERSION = 1 as const;

export interface CoordinateBlock {
  blockIndex: number;
  text: string;
  /** Inclusive 0-based Unicode Scalar Value (code-point) offset in `plainText`. */
  startOffset: number;
  /** Exclusive 0-based Unicode Scalar Value (code-point) offset of the trimmed block text. */
  endOffset: number;
  /** 0-based indices into `DocumentCoordinates.sentence_offsets` belonging to this block. */
  sentenceIndices: number[];
}

export interface LumiCoordinate {
  chapterIndex: number;
  blockIndex: number;
  sentenceIndex: number;
}

export interface DomSelectionCoordinate extends LumiCoordinate {
  selectedText: string;
  cfi: string;
}

const TRANSLATION_OVERLAY_SELECTOR = '[data-lumi-translation="true"]';
const SOURCE_TEXT_SELECTOR = '[data-lumi-source="true"]';
const BLOCK_ELEMENT_SELECTOR = "[data-block-index]";
const CHAPTER_ID_RE = /^ch-(\d+)$/;

/**
 * Converts a UTF-16 code-unit offset (as returned by DOM `Range` / `String.prototype.indexOf`)
 * into a Unicode Scalar Value (code-point) offset matching Rust `str::chars()` and `Array.from(s)`.
 */
export function utf16OffsetToCodePointOffset(text: string, utf16Offset: number): number {
  const clamped = Math.max(0, Math.min(utf16Offset, text.length));
  if (clamped === 0) return 0;
  return Array.from(text.slice(0, clamped)).length;
}

/**
 * Converts a Unicode Scalar Value (code-point) offset into a UTF-16 code-unit offset.
 */
export function codePointOffsetToUtf16Offset(text: string, codePointOffset: number): number {
  if (codePointOffset <= 0) return 0;
  let cp = 0;
  let utf16 = 0;
  for (const ch of text) {
    if (cp >= codePointOffset) break;
    cp += 1;
    utf16 += ch.length;
  }
  return utf16;
}

/**
 * Binary-search mapping identical to `lumi_core::coordinates::reanchor_quote_coordinates`:
 * returns the largest index `i` where `offsets[i] <= target`, or `0` if empty/before start.
 */
function resolveOffsetIndex(offsets: readonly number[], target: number): number {
  if (offsets.length === 0) return 0;
  let lo = 0;
  let hi = offsets.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if ((offsets[mid] ?? 0) <= target) {
      lo = mid + 1;
    } else {
      hi = mid;
    }
  }
  return Math.max(0, lo - 1);
}

/**
 * Deterministically slices `plainText` into addressable blocks using `lumi-core` Unicode Scalar
 * Value (`Array.from(plainText)`) offsets (`COORD_ALGO_VERSION = 1`).
 */
export function sliceCoordinateBlocks(
  plainText: string,
  coordinates: DocumentCoordinates | null | undefined,
): CoordinateBlock[] {
  const chars = Array.from(plainText);
  if (chars.length === 0 || plainText.trim().length === 0) {
    return [];
  }

  if (!coordinates || coordinates.block_offsets.length === 0) {
    const text = plainText.trimEnd();
    return [
      {
        blockIndex: 0,
        text,
        startOffset: 0,
        endOffset: Array.from(text).length,
        sentenceIndices: [0],
      },
    ];
  }

  const blockOffsets = coordinates.block_offsets;
  const sentenceOffsets = coordinates.sentence_offsets;
  const blocks: CoordinateBlock[] = [];
  let sentCursor = 0;

  for (let i = 0; i < blockOffsets.length; i += 1) {
    const rawStart = Math.max(0, Math.min(blockOffsets[i] ?? 0, chars.length));
    const isLast = i + 1 >= blockOffsets.length;
    const rawEnd = isLast
      ? chars.length
      : Math.max(rawStart, Math.min(blockOffsets[i + 1] ?? chars.length, chars.length));

    const text = chars.slice(rawStart, rawEnd).join("").trimEnd();
    const endOffset = rawStart + Array.from(text).length;

    while (sentCursor < sentenceOffsets.length && (sentenceOffsets[sentCursor] ?? 0) < rawStart) {
      sentCursor += 1;
    }

    const sentenceIndices: number[] = [];
    while (sentCursor < sentenceOffsets.length) {
      const sOff = sentenceOffsets[sentCursor] ?? 0;
      if (!isLast && sOff >= rawEnd) {
        break;
      }
      sentenceIndices.push(sentCursor);
      sentCursor += 1;
    }

    blocks.push({
      blockIndex: i,
      text,
      startOffset: rawStart,
      endOffset,
      sentenceIndices,
    });
  }

  return blocks;
}

/**
 * Converts a deterministic Lumi coordinate `(chapterIndex, blockIndex, sentenceIndex)` into a
 * valid IDPF EPUB CFI string (range CFI with character deltas relative to the block start).
 */
export function lumiCoordinateToCfi(
  chapterIndex: number,
  blockIndex: number,
  sentenceIndex: number,
  coordinates?: DocumentCoordinates | null,
  isNonlinear?: boolean,
): string {
  const safeChapter = Math.max(0, Math.floor(Number.isFinite(chapterIndex) ? chapterIndex : 0));
  const safeBlock = Math.max(0, Math.floor(Number.isFinite(blockIndex) ? blockIndex : 0));
  const safeSentence = Math.max(0, Math.floor(Number.isFinite(sentenceIndex) ? sentenceIndex : 0));

  let charDelta = 0;
  let endDelta = 0;

  if (coordinates && coordinates.block_offsets.length > 0) {
    const clampedBlock = Math.min(safeBlock, coordinates.block_offsets.length - 1);
    const blockStart = coordinates.block_offsets[clampedBlock] ?? 0;
    const nextBlockStart = coordinates.block_offsets[clampedBlock + 1];
    const sentStart = coordinates.sentence_offsets[safeSentence];

    if (sentStart !== undefined) {
      charDelta = Math.max(0, sentStart - blockStart);
      const nextSentStart = coordinates.sentence_offsets[safeSentence + 1];
      if (nextSentStart !== undefined) {
        const boundedEnd =
          nextBlockStart !== undefined ? Math.min(nextSentStart, nextBlockStart) : nextSentStart;
        endDelta = Math.max(charDelta, boundedEnd - blockStart);
      } else if (nextBlockStart !== undefined) {
        endDelta = Math.max(charDelta, nextBlockStart - blockStart);
      } else {
        endDelta = charDelta;
      }
    } else if (nextBlockStart !== undefined) {
      endDelta = Math.max(0, nextBlockStart - blockStart);
    }
  }

  return cfiFromSpineAndOffset(safeChapter, safeBlock, charDelta, endDelta, {
    chapterId: `ch-${safeChapter}`,
    isNonlinear: isNonlinear === true,
    asRange: true,
  });
}

/**
 * Converts an EPUB CFI string back into a deterministic Lumi `(chapterIndex, blockIndex, sentenceIndex)`
 * coordinate, using optional chapter summaries and active chapter coordinates for clamping and
 * sentence-offset lookup.
 */
export function cfiToLumiCoordinate(
  cfi: string,
  chapters?: readonly DocumentChapterSummary[] | null,
  activeCoords?: DocumentCoordinates | null,
): LumiCoordinate {
  const parsed = tryParseCfi(cfi);
  if (!parsed) {
    return { chapterIndex: 0, blockIndex: 0, sentenceIndex: 0 };
  }

  const startPath = collapseCfi(parsed, false);
  const spineSegment = startPath[0] ?? [];
  const hasIndirection = startPath.length >= 2;
  const contentSegment = hasIndirection ? (startPath[startPath.length - 1] ?? []) : [];

  // 1. Resolve chapterIndex from spine segment (`/6/<even>[ch-N]`)
  let chapterIndex = 0;
  const spineItemStep =
    spineSegment[0]?.index === 6 && spineSegment[1] ? spineSegment[1] : spineSegment[0];
  if (spineItemStep) {
    const idMatch = spineItemStep.id ? CHAPTER_ID_RE.exec(spineItemStep.id) : null;
    if (idMatch?.[1] !== undefined) {
      chapterIndex = Math.max(0, Number.parseInt(idMatch[1], 10));
    } else if (spineItemStep.index >= 2) {
      chapterIndex = Math.max(0, Math.floor(spineItemStep.index / 2) - 1);
    }
  }

  let matchedChapter: DocumentChapterSummary | undefined;
  if (chapters && chapters.length > 0) {
    matchedChapter = chapters.find((ch) => ch.chapter_index === chapterIndex);
    if (!matchedChapter) {
      const clampedIdx = Math.max(0, Math.min(chapterIndex, chapters.length - 1));
      matchedChapter = chapters[clampedIdx];
      chapterIndex = matchedChapter ? matchedChapter.chapter_index : clampedIdx;
    }
  }

  // 2. Resolve blockIndex and terminal character delta from content segment (`!/4/<even>/1:<delta>`)
  let blockIndex = 0;
  let charDelta = 0;

  if (contentSegment.length > 0) {
    const stepCursor = contentSegment[0]?.index === 4 && contentSegment.length > 1 ? 1 : 0;
    const blockStep = contentSegment[stepCursor];
    if (blockStep && blockStep.index >= 2 && blockStep.index % 2 === 0) {
      blockIndex = Math.max(0, Math.floor(blockStep.index / 2) - 1);
    }

    for (let i = contentSegment.length - 1; i >= 0; i -= 1) {
      const step = contentSegment[i];
      if (step?.offset !== undefined) {
        charDelta = Math.max(0, step.offset);
        break;
      }
    }
  }

  const coordsMatchChapter =
    activeCoords !== null &&
    activeCoords !== undefined &&
    activeCoords.chapter_index === chapterIndex;

  if (coordsMatchChapter && activeCoords.block_offsets.length > 0) {
    blockIndex = Math.min(blockIndex, activeCoords.block_offsets.length - 1);
  } else if (matchedChapter && matchedChapter.block_count > 0) {
    blockIndex = Math.min(blockIndex, matchedChapter.block_count - 1);
  }

  // 3. Resolve sentenceIndex using activeCoords Unicode scalar offsets when chapter matches
  let sentenceIndex = 0;
  if (coordsMatchChapter && activeCoords.sentence_offsets.length > 0) {
    const blockStart = activeCoords.block_offsets[blockIndex] ?? 0;
    const absOffset = blockStart + charDelta;
    sentenceIndex = resolveOffsetIndex(activeCoords.sentence_offsets, absOffset);
  }

  return { chapterIndex, blockIndex, sentenceIndex };
}

/**
 * Converts a 1-based PDF page anchor (`pageNumber1Based`) and optional Unicode Scalar Value
 * `charOffset` within that page into a 0-based Lumi coordinate (`chapterIndex = max(0, page - 1)`).
 */
export function pdfPageAnchorToCoordinate(
  pageNumber1Based: number,
  charOffset = 0,
  coords?: DocumentCoordinates | null,
): LumiCoordinate {
  const safePage = Number.isFinite(pageNumber1Based) ? Math.floor(pageNumber1Based) : 1;
  const chapterIndex = Math.max(0, safePage - 1);
  const safeOffset = Math.max(0, Math.floor(Number.isFinite(charOffset) ? charOffset : 0));

  if (!coords || coords.chapter_index !== chapterIndex) {
    return { chapterIndex, blockIndex: 0, sentenceIndex: 0 };
  }

  const blockIndex = resolveOffsetIndex(coords.block_offsets, safeOffset);
  const sentenceIndex = resolveOffsetIndex(coords.sentence_offsets, safeOffset);

  return { chapterIndex, blockIndex, sentenceIndex };
}

function isInsideTranslationOverlay(node: Node, boundary: HTMLElement): boolean {
  let cursor: Node | null = node;
  while (cursor && cursor !== boundary) {
    if (cursor.nodeType === 1 && (cursor as Element).matches(TRANSLATION_OVERLAY_SELECTOR)) {
      return true;
    }
    cursor = cursor.parentNode;
  }
  return false;
}

function findEnclosingBlockElement(node: Node, boundary: HTMLElement): HTMLElement | null {
  let cursor: Node | null = node;
  while (cursor && cursor !== boundary) {
    if (cursor.nodeType === 1 && (cursor as Element).matches(BLOCK_ELEMENT_SELECTOR)) {
      return cursor as HTMLElement;
    }
    cursor = cursor.parentNode;
  }
  if (boundary.matches(BLOCK_ELEMENT_SELECTOR)) {
    return boundary;
  }
  return null;
}

function measureSourceTextOffsets(
  root: HTMLElement,
  targetContainer: Node,
  targetOffset: number,
): { codePointOffset: number; totalCodePoints: number; fullText: string; found: boolean } {
  let fullText = "";
  let utf16AtTarget = 0;
  let found = false;

  const walk = (node: Node): void => {
    if (node.nodeType === 1 && (node as Element).matches(TRANSLATION_OVERLAY_SELECTOR)) {
      return;
    }

    if (node === targetContainer && (node.nodeType === 3 || node.nodeType === 4)) {
      const data = (node as Text).data;
      const clamped = Math.max(0, Math.min(targetOffset, data.length));
      utf16AtTarget = fullText.length + clamped;
      found = true;
      fullText += data;
      return;
    }

    if (node.nodeType === 3 || node.nodeType === 4) {
      fullText += (node as Text).data;
      return;
    }

    if (node === targetContainer && node.nodeType === 1) {
      const children = node.childNodes;
      const clampedIdx = Math.max(0, Math.min(targetOffset, children.length));
      for (let i = 0; i < children.length; i += 1) {
        if (i === clampedIdx && !found) {
          utf16AtTarget = fullText.length;
          found = true;
        }
        const child = children[i];
        if (child) walk(child);
      }
      if (!found) {
        utf16AtTarget = fullText.length;
        found = true;
      }
      return;
    }

    for (let child = node.firstChild; child !== null; child = child.nextSibling) {
      walk(child);
    }
  };

  walk(root);

  return {
    codePointOffset: found ? utf16OffsetToCodePointOffset(fullText, utf16AtTarget) : 0,
    totalCodePoints: Array.from(fullText).length,
    fullText,
    found,
  };
}

function normalizeWhitespace(input: string): string {
  return input.replace(/\s+/g, " ").trim();
}

function findClosestCodePointMatch(
  plainText: string,
  needle: string,
  approxCodePointOffset: number,
): { start: number; end: number } | null {
  const candidates = [needle, normalizeWhitespace(needle)].filter((s) => s.length > 0);
  for (const cand of candidates) {
    let bestStart = -1;
    let bestDist = Number.POSITIVE_INFINITY;
    let searchFrom = 0;
    while (searchFrom <= plainText.length) {
      const idx = plainText.indexOf(cand, searchFrom);
      if (idx === -1) break;
      const cpStart = utf16OffsetToCodePointOffset(plainText, idx);
      const dist = Math.abs(cpStart - approxCodePointOffset);
      if (dist < bestDist) {
        bestDist = dist;
        bestStart = cpStart;
      }
      searchFrom = idx + 1;
    }
    if (bestStart >= 0) {
      return { start: bestStart, end: bestStart + Array.from(cand).length };
    }
  }
  return null;
}

/**
 * Resolves a browser `Selection` inside `containerEl` to a deterministic Lumi coordinate and
 * canonical EPUB CFI.
 *
 * Injected bilingual translation overlays (`[data-lumi-translation="true"]`) are ignored when
 * measuring DOM text offsets so source coordinates remain invariant across `"original"`,
 * `"interlinear"`, and `"side_by_side"` modes. Selections strictly inside a translation overlay
 * return `null`.
 */
export function resolveDomSelectionCoordinate(
  containerEl: HTMLElement,
  selection: Selection | null,
  chapterIndex: number,
  plainText: string,
  coordinates?: DocumentCoordinates | null,
): DomSelectionCoordinate | null {
  if (!selection || selection.rangeCount === 0) {
    return null;
  }

  const range = selection.getRangeAt(0);
  const startInside = containerEl.contains(range.startContainer);
  const endInside = containerEl.contains(range.endContainer);
  if (!startInside && !endInside) {
    return null;
  }

  const rawText = selection.toString().trim() || range.toString().trim();
  if (!rawText) {
    return null;
  }

  if (
    startInside &&
    endInside &&
    isInsideTranslationOverlay(range.startContainer, containerEl) &&
    isInsideTranslationOverlay(range.endContainer, containerEl)
  ) {
    return null;
  }

  const safeChapter = Math.max(0, Math.floor(Number.isFinite(chapterIndex) ? chapterIndex : 0));
  const anchorNode = startInside ? range.startContainer : range.endContainer;
  const blockEl = findEnclosingBlockElement(anchorNode, containerEl);

  if (blockEl) {
    const attrVal = blockEl.getAttribute("data-block-index");
    const parsedIdx = attrVal !== null ? Number.parseInt(attrVal, 10) : Number.NaN;
    if (Number.isSafeInteger(parsedIdx) && parsedIdx >= 0) {
      const sourceEl = blockEl.querySelector<HTMLElement>(SOURCE_TEXT_SELECTOR);
      const measureRoot =
        sourceEl && (sourceEl.contains(range.startContainer) || sourceEl.contains(range.endContainer))
          ? sourceEl
          : blockEl;

      const startMeasure = measureSourceTextOffsets(
        measureRoot,
        range.startContainer,
        range.startOffset,
      );
      const endMeasure = measureSourceTextOffsets(
        measureRoot,
        range.endContainer,
        range.endOffset,
      );

      let charDelta = startMeasure.found ? startMeasure.codePointOffset : 0;
      let endDelta = endMeasure.found
        ? Math.max(charDelta, endMeasure.codePointOffset)
        : charDelta + Array.from(rawText).length;

      // Trim leading/trailing whitespace delta so offset aligns with trimmed `selectedText`
      const selectedFullSlice = Array.from(startMeasure.fullText)
        .slice(charDelta, endDelta)
        .join("");
      if (selectedFullSlice.length > 0) {
        const leadingWs = selectedFullSlice.length - selectedFullSlice.trimStart().length;
        const trailingWs = selectedFullSlice.length - selectedFullSlice.trimEnd().length;
        if (leadingWs > 0) {
          charDelta += utf16OffsetToCodePointOffset(selectedFullSlice, leadingWs);
        }
        if (trailingWs > 0) {
          endDelta = Math.max(
            charDelta,
            endDelta - Array.from(selectedFullSlice.slice(selectedFullSlice.length - trailingWs)).length,
          );
        }
      }

      const clampedBlock =
        coordinates && coordinates.block_offsets.length > 0
          ? Math.min(parsedIdx, coordinates.block_offsets.length - 1)
          : parsedIdx;
      const blockStart = coordinates?.block_offsets[clampedBlock] ?? 0;
      const absStart = blockStart + charDelta;
      const sentenceIndex =
        coordinates && coordinates.sentence_offsets.length > 0
          ? resolveOffsetIndex(coordinates.sentence_offsets, absStart)
          : 0;

      const cfi = cfiFromSpineAndOffset(safeChapter, clampedBlock, charDelta, endDelta, {
        chapterId: `ch-${safeChapter}`,
        asRange: true,
      });

      return {
        selectedText: rawText,
        chapterIndex: safeChapter,
        blockIndex: clampedBlock,
        sentenceIndex,
        cfi,
      };
    }
  }

  // Fallback: generic sanitized HTML or plain-text chapter container without `data-block-index`
  const startMeasure = measureSourceTextOffsets(
    containerEl,
    range.startContainer,
    range.startOffset,
  );
  const endMeasure = measureSourceTextOffsets(containerEl, range.endContainer, range.endOffset);
  const plainLen = Array.from(plainText).length;

  let absStart = startMeasure.codePointOffset;
  let absEnd = Math.max(absStart, endMeasure.codePointOffset);

  if (plainText.length > 0 && startMeasure.fullText !== plainText) {
    const approx =
      startMeasure.totalCodePoints > 0
        ? Math.round((startMeasure.codePointOffset / startMeasure.totalCodePoints) * plainLen)
        : 0;
    const matched = findClosestCodePointMatch(plainText, rawText, approx);
    if (matched) {
      absStart = matched.start;
      absEnd = matched.end;
    } else {
      absStart = Math.max(0, Math.min(approx, Math.max(0, plainLen - 1)));
      absEnd = Math.min(plainLen, absStart + Array.from(rawText).length);
    }
  }

  const blockIndex =
    coordinates && coordinates.block_offsets.length > 0
      ? resolveOffsetIndex(coordinates.block_offsets, absStart)
      : 0;
  const sentenceIndex =
    coordinates && coordinates.sentence_offsets.length > 0
      ? resolveOffsetIndex(coordinates.sentence_offsets, absStart)
      : 0;
  const blockStart = coordinates?.block_offsets[blockIndex] ?? 0;
  const charDelta = Math.max(0, absStart - blockStart);
  const endDelta = Math.max(charDelta, absEnd - blockStart);

  const cfi = cfiFromSpineAndOffset(safeChapter, blockIndex, charDelta, endDelta, {
    chapterId: `ch-${safeChapter}`,
    asRange: true,
  });

  return {
    selectedText: rawText,
    chapterIndex: safeChapter,
    blockIndex,
    sentenceIndex,
    cfi,
  };
}

/**
 * Nonlinear Footnote Guard: returns `false` when `isNonlinearChapter === true` so clicking or
 * previewing nonlinear EPUB footnotes/endnotes NEVER pollutes the main book's `ReadingCursor`
 * or `is_read` state.
 */
export function shouldPersistReadingProgress(isNonlinearChapter: boolean): boolean {
  return isNonlinearChapter !== true;
}
