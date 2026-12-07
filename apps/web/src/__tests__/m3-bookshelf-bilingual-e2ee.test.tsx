import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  BlobUploadInitRequest,
  BlobUploadSession,
  ConfigureE2eeRequest,
  ConfigureImapRequest,
  DictionaryEntry,
  DictionaryLookupResponse,
  DocumentChapterSummary,
  DocumentCoordinates,
  E2eeStatusSnapshot,
  ImportDictionaryRequest,
  ImportLibraryFileRequest,
  ImapMailboxConfig,
  ReviewVocabCardRequest,
  TranslateBlocksRequest,
  UpsertTranslationProviderRequest,
  VocabCard,
} from "@lumi/contracts";
import {
  BilingualBlockList,
  BookshelfCard,
  ChapterTocList,
  E2eeStatusCard,
  FsrsReviewCard,
  InlineDictionaryPopover,
  type BilingualSourceBlock,
  type DictionaryVocabAnchor,
  type TranslatedBlockItemLike,
} from "@lumi/ui";
import {
  cfiToLumiCoordinate,
  codePointOffsetToUtf16Offset,
  lumiCoordinateToCfi,
  pdfPageAnchorToCoordinate,
  resolveDomSelectionCoordinate,
  shouldPersistReadingProgress,
  sliceCoordinateBlocks,
  utf16OffsetToCodePointOffset,
} from "../lib/foliate-bridge";
import {
  compareCfi,
  cfiFromSpineAndOffset,
  parseCfi,
  toCfi,
} from "../vendor/foliate-js/cfi";
import {
  FoliatePaginator,
  computePaginationMetrics,
  createPaginator,
  isEinkActive,
} from "../vendor/foliate-js/paginator";
import { HttpTransport, TransportError } from "../transport/http";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

// ---------------------------------------------------------------------------
// Shared M3 fixtures
// ---------------------------------------------------------------------------

const HOSTILE_HTML = '<img src=x onerror=alert(1)>';

/**
 * Chapter 1 plain text with deterministic Unicode scalar value coordinates:
 * block 0 = "第一段第一句。第一段第二句！" (code points 0..13), block 1 starts at 16,
 * sentence starts are [0, 7, 16, 45] exactly like `lumi_core::coordinates::build_coordinates`.
 */
const CHAPTER_PLAIN_TEXT =
  "第一段第一句。第一段第二句！\n\nSecond block first sentence. Second sentence?";
const CHAPTER_COORDINATES: DocumentCoordinates = {
  chapter_index: 1,
  block_offsets: [0, 16],
  sentence_offsets: [0, 7, 16, 45],
};

/** ZWJ family emoji (11 UTF-16 units / 7 code points) + CJK + astral emoji. */
const EMOJI_TEXT = "👨‍👩‍👧‍👦家庭😀 第一句。第二句！";
const EMOJI_COORDINATES: DocumentCoordinates = {
  chapter_index: 0,
  block_offsets: [0],
  sentence_offsets: [0, 15],
};

const CHAPTER_SUMMARIES: DocumentChapterSummary[] = [
  {
    chapter_index: 0,
    title: "Chapter One",
    is_nonlinear: false,
    char_count: 260,
    block_count: 3,
    sentence_count: 3,
    content_sha256: "1".repeat(64),
  },
  {
    chapter_index: 1,
    title: "Chapter Two",
    is_nonlinear: false,
    char_count: CHAPTER_PLAIN_TEXT.length,
    block_count: 2,
    sentence_count: 4,
    content_sha256: "2".repeat(64),
  },
  {
    chapter_index: 2,
    title: "Footnote A",
    is_nonlinear: true,
    char_count: 42,
    block_count: 1,
    sentence_count: 1,
    content_sha256: "3".repeat(64),
  },
];

const SOURCE_BLOCKS: BilingualSourceBlock[] = [
  { blockIndex: 0, text: "第一段第一句。第一段第二句！" },
  { blockIndex: 1, text: "Second block first sentence. Second sentence?" },
];

function translatedItem(blockIndex: number, translatedText: string): TranslatedBlockItemLike {
  return {
    chapter_index: 1,
    block_index: blockIndex,
    block_sha256: "b".repeat(64),
    source_text: SOURCE_BLOCKS[blockIndex]?.text ?? "",
    translated_text: translatedText,
    target_lang: "zh-cn",
    provider_id: "local_neural",
    cached: true,
  };
}

function mustQuery<T extends Element>(root: ParentNode, selector: string): T {
  const found = root.querySelector(selector);
  if (!found) {
    throw new Error(`expected to find ${selector}`);
  }
  return found as unknown as T;
}

function allElements(root: ParentNode, selector: string): Element[] {
  return Array.from(root.querySelectorAll(selector));
}

function at<T>(items: readonly T[], index: number): T {
  const item = items[index];
  if (item === undefined) {
    throw new Error(`missing item at index ${index}`);
  }
  return item;
}

function firstTextNode(element: Element): Text {
  const node = element.firstChild;
  if (!node || node.nodeType !== Node.TEXT_NODE) {
    throw new Error("expected a leading text node");
  }
  return node as Text;
}

/** Installs a real DOM selection over `[start, end)` inside `textNode`. */
function selectText(
  textNode: Text,
  start: number,
  end: number,
): Selection {
  const selection = window.getSelection();
  if (!selection) {
    throw new Error("jsdom must expose window.getSelection()");
  }
  selection.removeAllRanges();
  const range = document.createRange();
  range.setStart(textNode, start);
  range.setEnd(textNode, end);
  selection.addRange(range);
  return selection;
}

// ---------------------------------------------------------------------------
// 1. CFI parser, paginator & coordinate bridge
// ---------------------------------------------------------------------------

describe("foliate-js CFI parser, paginator and coordinate bridge", () => {
  it("parses, serializes and compares point and range CFIs in document order", () => {
    const point = cfiFromSpineAndOffset(0, 2, undefined, undefined, { chapterId: "ch-0" });
    expect(point).toBe("epubcfi(/6/2[ch-0]!/4/6)");
    expect(parseCfi(point)).toEqual({
      isRange: false,
      parts: [
        [{ index: 6 }, { index: 2, id: "ch-0" }],
        [{ index: 4 }, { index: 6 }],
      ],
    });
    expect(toCfi(parseCfi(point))).toBe(point);

    const range = cfiFromSpineAndOffset(1, 1, 3, 9, { chapterId: "ch-1", asRange: true });
    expect(range).toBe("epubcfi(/6/4[ch-1]!/4/4,/1:3,/1:9)");
    const parsedRange = parseCfi(range);
    expect(parsedRange.isRange).toBe(true);
    expect(toCfi(parsedRange)).toBe(range);

    // Spine ordering, then block ordering, then terminal character offset ordering.
    expect(compareCfi("epubcfi(/6/2[ch-0]!/4/2/1:0)", "epubcfi(/6/4[ch-1]!/4/2/1:0)")).toBe(-1);
    expect(compareCfi("epubcfi(/6/2[ch-0]!/4/2/1:0)", "epubcfi(/6/2[ch-0]!/4/4/1:0)")).toBe(-1);
    expect(compareCfi("epubcfi(/6/2[ch-0]!/4/2/1:4)", "epubcfi(/6/2[ch-0]!/4/2/1:9)")).toBe(-1);
    expect(compareCfi(range, range)).toBe(0);
    expect(compareCfi(range, toCfi(parseCfi(range)))).toBe(0);
    expect(compareCfi("epubcfi(/6/4[ch-1]!/4/4/1:0)", "epubcfi(/6/2[ch-0]!/4/4/1:0)")).toBe(1);
  });

  it("round-trips Lumi coordinates through CFI across multi-chapter books", () => {
    const cfi = lumiCoordinateToCfi(1, 1, 2, CHAPTER_COORDINATES);
    expect(cfi).toBe("epubcfi(/6/4[ch-1]!/4/4,/1:0,/1:29)");
    expect(cfiToLumiCoordinate(cfi, CHAPTER_SUMMARIES, CHAPTER_COORDINATES)).toEqual({
      chapterIndex: 1,
      blockIndex: 1,
      sentenceIndex: 2,
    });

    for (const sentenceIndex of [0, 1]) {
      const roundTrip = cfiToLumiCoordinate(
        lumiCoordinateToCfi(1, 0, sentenceIndex, CHAPTER_COORDINATES),
        CHAPTER_SUMMARIES,
        CHAPTER_COORDINATES,
      );
      expect(roundTrip).toEqual({ chapterIndex: 1, blockIndex: 0, sentenceIndex });
    }
    for (const sentenceIndex of [2, 3]) {
      const roundTrip = cfiToLumiCoordinate(
        lumiCoordinateToCfi(1, 1, sentenceIndex, CHAPTER_COORDINATES),
        CHAPTER_SUMMARIES,
        CHAPTER_COORDINATES,
      );
      expect(roundTrip).toEqual({ chapterIndex: 1, blockIndex: 1, sentenceIndex });
    }

    // Without active coordinates the spine id still resolves the chapter and block.
    const bareCfi = lumiCoordinateToCfi(0, 2, 0);
    expect(bareCfi).toBe("epubcfi(/6/2[ch-0]!/4/6,/1:0,/1:0)");
    expect(cfiToLumiCoordinate(bareCfi)).toEqual({
      chapterIndex: 0,
      blockIndex: 2,
      sentenceIndex: 0,
    });
  });

  it("preserves nonlinear footnote markers and round-trips CJK/emoji code points", () => {
    const nonlinear = lumiCoordinateToCfi(2, 0, 0, null, true);
    expect(nonlinear).toBe("epubcfi(/6/6[ch-2;nonlinear=1]!/4/2,/1:0,/1:0)");
    expect(toCfi(parseCfi(nonlinear))).toBe(nonlinear);
    expect(cfiToLumiCoordinate(nonlinear)).toEqual({
      chapterIndex: 2,
      blockIndex: 0,
      sentenceIndex: 0,
    });

    // 11 UTF-16 units / 7 code points for the ZWJ family emoji.
    expect(utf16OffsetToCodePointOffset(EMOJI_TEXT, 0)).toBe(0);
    expect(utf16OffsetToCodePointOffset(EMOJI_TEXT, 11)).toBe(7);
    expect(utf16OffsetToCodePointOffset(EMOJI_TEXT, 13)).toBe(9);
    expect(codePointOffsetToUtf16Offset(EMOJI_TEXT, 7)).toBe(11);
    expect(codePointOffsetToUtf16Offset(EMOJI_TEXT, 9)).toBe(13);
    expect(codePointOffsetToUtf16Offset(EMOJI_TEXT, 10)).toBe(15);
    for (let codePoint = 0; codePoint <= 10; codePoint += 1) {
      const utf16 = codePointOffsetToUtf16Offset(EMOJI_TEXT, codePoint);
      expect(utf16OffsetToCodePointOffset(EMOJI_TEXT, utf16)).toBe(codePoint);
    }

    const emojiCfi = lumiCoordinateToCfi(0, 0, 1, EMOJI_COORDINATES);
    expect(emojiCfi).toBe("epubcfi(/6/2[ch-0]!/4/2,/1:15,/1:15)");
    expect(cfiToLumiCoordinate(emojiCfi, null, EMOJI_COORDINATES)).toEqual({
      chapterIndex: 0,
      blockIndex: 0,
      sentenceIndex: 1,
    });
  });

  it("slices deterministic blocks and maps 1-based PDF pages onto 0-based chapters", () => {
    const blocks = sliceCoordinateBlocks(CHAPTER_PLAIN_TEXT, CHAPTER_COORDINATES);
    expect(blocks).toHaveLength(2);
    expect(at(blocks, 0).text).toBe("第一段第一句。第一段第二句！");
    expect(at(blocks, 0).startOffset).toBe(0);
    expect(at(blocks, 0).endOffset).toBe(14);
    expect(at(blocks, 0).sentenceIndices).toEqual([0, 1]);
    expect(at(blocks, 1).text).toBe("Second block first sentence. Second sentence?");
    expect(at(blocks, 1).sentenceIndices).toEqual([2, 3]);

    expect(pdfPageAnchorToCoordinate(1)).toEqual({
      chapterIndex: 0,
      blockIndex: 0,
      sentenceIndex: 0,
    });
    expect(pdfPageAnchorToCoordinate(0)).toEqual({
      chapterIndex: 0,
      blockIndex: 0,
      sentenceIndex: 0,
    });
    const pdfCoords: DocumentCoordinates = {
      chapter_index: 2,
      block_offsets: [0, 18],
      sentence_offsets: [0, 10, 25],
    };
    expect(pdfPageAnchorToCoordinate(3, 20, pdfCoords)).toEqual({
      chapterIndex: 2,
      blockIndex: 1,
      sentenceIndex: 1,
    });
    // Chapter mismatch falls back to the first block without throwing.
    expect(pdfPageAnchorToCoordinate(3, 20, CHAPTER_COORDINATES)).toEqual({
      chapterIndex: 2,
      blockIndex: 0,
      sentenceIndex: 0,
    });
  });

  it("computes deterministic viewport pagination metrics and skips nonlinear sections", () => {
    expect(
      computePaginationMetrics(1000, 3000, 32, { maxColumnCount: 2, minColumnWidth: 320 }),
    ).toEqual({ columnCount: 2, columnWidth: 484, pageStride: 1032, pageCount: 3 });
    expect(computePaginationMetrics(600, 600, 32)).toEqual({
      columnCount: 1,
      columnWidth: 600,
      pageStride: 632,
      pageCount: 1,
    });

    const paginator = createPaginator({ gap: 16, einkMode: true });
    expect(paginator).toBeInstanceOf(FoliatePaginator);
    expect(isEinkActive(null, true)).toBe(true);
    expect(isEinkActive(null, false)).toBe(false);
    expect(paginator.isEinkMode()).toBe(true);
    expect(paginator.getTransitionStyle()).toBe("none");

    paginator.setSections([
      { index: 0, id: "ch-0", href: "ch1.xhtml", size: 100 },
      { index: 1, id: "ch-1", href: "ch2.xhtml", size: 100 },
      { index: 2, id: "notes", href: "notes.xhtml", isNonlinear: true, size: 50 },
    ]);

    const start = paginator.getLocation();
    expect(start.sectionIndex).toBe(0);
    expect(start.isNonlinear).toBe(false);
    expect(start.atStart).toBe(true);
    expect(start.bookFraction).toBe(0);

    const advanced = paginator.next();
    expect(advanced.moved).toBe(true);
    expect(advanced.sectionChanged).toBe(true);
    expect(advanced.location.sectionIndex).toBe(1);
    expect(advanced.location.bookFraction).toBe(0.5);

    // Nonlinear footnotes never advance the linear book fraction.
    const footnote = paginator.goToSection(2);
    expect(footnote.isNonlinear).toBe(true);
    expect(footnote.bookFraction).toBe(0.5);
    expect(footnote.atStart).toBe(false);
    expect(footnote.atEnd).toBe(false);

    // Nonlinear sections are not part of the linear prev/next chain.
    const backward = paginator.prev();
    expect(backward.moved).toBe(false);
    expect(backward.location.sectionIndex).toBe(2);
    expect(paginator.goToTocHref("CH2.XHTML#deep")).toBeTruthy();
    expect(paginator.getLocation().sectionIndex).toBe(1);
    expect(paginator.goToTocHref("missing.xhtml")).toBeNull();
  });

  it("resolves identical source coordinates across all three bilingual modes", () => {
    const translations = {
      0: translatedItem(0, "第一段译文。第一段第二句译文！"),
      1: translatedItem(1, "第二段译文。"),
    };
    const observed: unknown[] = [];

    for (const mode of ["original", "interlinear", "side_by_side"] as const) {
      const { container, unmount } = render(
        <div data-testid={`chapter-${mode}`}>
          <BilingualBlockList
            mode={mode}
            blocks={SOURCE_BLOCKS}
            translations={mode === "original" ? undefined : translations}
          />
        </div>,
      );
      const chapterContainer = screen.getByTestId(`chapter-${mode}`);
      const sources = allElements(chapterContainer, '[data-lumi-source="true"]');
      expect(sources).toHaveLength(2);
      const secondSource = at(sources, 1);
      const selection = selectText(firstTextNode(secondSource), 0, 6);

      const resolved = resolveDomSelectionCoordinate(
        chapterContainer,
        selection,
        1,
        CHAPTER_PLAIN_TEXT,
        CHAPTER_COORDINATES,
      );
      expect(resolved).toEqual({
        chapterIndex: 1,
        blockIndex: 1,
        sentenceIndex: 2,
        selectedText: "Second",
        cfi: "epubcfi(/6/4[ch-1]!/4/4,/1:0,/1:6)",
      });
      expect(cfiToLumiCoordinate(resolved?.cfi ?? "", CHAPTER_SUMMARIES)).toEqual({
        chapterIndex: 1,
        blockIndex: 1,
        sentenceIndex: 0,
      });
      observed.push(resolved);
      expect(container.querySelector("img")).toBeNull();
      unmount();
    }

    expect(new Set(observed.map((entry) => JSON.stringify(entry))).size).toBe(1);
  });

  it("ignores injected translation overlays and rejects translation-only selections", () => {
    const wrapper = document.createElement("div");
    wrapper.setAttribute("data-chapter-index", "1");
    const block = document.createElement("div");
    block.setAttribute("data-block-index", "0");
    const firstSentence = document.createElement("span");
    firstSentence.textContent = "第一段第一句。";
    const overlay = document.createElement("div");
    overlay.setAttribute("data-lumi-translation", "true");
    overlay.textContent = "注入的译文覆盖层。";
    const secondSentence = document.createElement("span");
    secondSentence.textContent = "第一段第二句！";
    block.append(firstSentence, overlay, secondSentence);
    wrapper.append(block);
    document.body.append(wrapper);

    const sourceSelection = selectText(firstTextNode(secondSentence), 0, 7);
    const resolved = resolveDomSelectionCoordinate(
      wrapper,
      sourceSelection,
      1,
      CHAPTER_PLAIN_TEXT,
      CHAPTER_COORDINATES,
    );
    expect(resolved).not.toBeNull();
    expect(resolved?.blockIndex).toBe(0);
    expect(resolved?.sentenceIndex).toBe(1);
    // 7 code points (overlay text excluded) instead of 13/20 when the overlay leaked in.
    expect(resolved?.cfi).toBe("epubcfi(/6/4[ch-1]!/4/2,/1:7,/1:14)");

    const overlaySelection = selectText(firstTextNode(overlay), 0, 6);
    expect(
      resolveDomSelectionCoordinate(
        wrapper,
        overlaySelection,
        1,
        CHAPTER_PLAIN_TEXT,
        CHAPTER_COORDINATES,
      ),
    ).toBeNull();

    wrapper.remove();

    // Nonlinear Footnote Guard: previewing a footnote never persists reading progress.
    expect(shouldPersistReadingProgress(true)).toBe(false);
    expect(shouldPersistReadingProgress(false)).toBe(true);
  });
});

// ---------------------------------------------------------------------------
// 2. @lumi/ui M3 primitives & zero-XSS rendering
// ---------------------------------------------------------------------------

describe("BookshelfCard and ChapterTocList", () => {
  it("renders progress, footnote counts, and the missing-blob fallback action", () => {
    const onOpen = vi.fn();
    const onFetchBlob = vi.fn();

    const { container, rerender } = render(
      <BookshelfCard
        id="doc_lib_1"
        title="Dual Habitat Handbook"
        author="Ada Lovelace"
        format="epub"
        linearChapters={4}
        totalChapters={5}
        chapterIndex={2}
        language="zh-CN"
        onOpen={onOpen}
        onFetchBlob={onFetchBlob}
      />,
    );

    const card = mustQuery<HTMLElement>(container, "article");
    expect(card).toHaveAttribute("data-book-id", "doc_lib_1");
    expect(card).toHaveAttribute("data-book-format", "epub");
    expect(card).toHaveAttribute("data-blob-missing", "false");
    expect(screen.getByText("EPUB")).toBeInTheDocument();
    expect(screen.getByText("zh-CN")).toBeInTheDocument();
    expect(screen.getByText("Dual Habitat Handbook")).toBeInTheDocument();
    expect(screen.getByText("共 4 章 · 1 条脚注")).toBeInTheDocument();
    expect(screen.getByText("2 / 4 (50%)")).toBeInTheDocument();
    const progress = screen.getByRole("progressbar", {
      name: "Dual Habitat Handbook 阅读进度",
    });
    expect(progress).toHaveAttribute("aria-valuenow", "50");
    expect(screen.queryByRole("button", { name: "拉取离线原书" })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: /Dual Habitat Handbook/ }));
    expect(onOpen).toHaveBeenCalledTimes(1);
    expect(onFetchBlob).not.toHaveBeenCalled();

    rerender(
      <BookshelfCard
        id="doc_lib_1"
        title="Dual Habitat Handbook"
        author={null}
        format="markdown"
        linearChapters={0}
        chapterIndex={null}
        blobMissing
        onOpen={onOpen}
        onFetchBlob={onFetchBlob}
      />,
    );
    expect(mustQuery<HTMLElement>(container, "article")).toHaveAttribute(
      "data-blob-missing",
      "true",
    );
    expect(screen.getByText("未知作者")).toBeInTheDocument();
    expect(screen.getByText("原书未缓存")).toBeInTheDocument();
    expect(screen.getByText("离线原书文件缺失，仅可阅读文本投影")).toBeInTheDocument();
    expect(screen.getByText("0 / 0 (0%)")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "拉取离线原书" }));
    expect(onFetchBlob).toHaveBeenCalledTimes(1);

    rerender(
      <BookshelfCard
        id="doc_lib_1"
        title="Dual Habitat Handbook"
        format="markdown"
        linearChapters={1}
        blobMissing
        fetchingBlob
        onOpen={onOpen}
        onFetchBlob={onFetchBlob}
      />,
    );
    expect(screen.getByRole("button", { name: "正在拉取…" })).toBeDisabled();
  });

  it("renders a hostile book title as inert text and lists linear plus nonlinear chapters", () => {
    const onSelectChapter = vi.fn();
    const { container } = render(
      <div>
        <BookshelfCard
          title={`Broken ${HOSTILE_HTML}`}
          format="pdf"
          linearChapters={1}
          chapterIndex={0}
          onOpen={vi.fn()}
        />
        <ChapterTocList
          toc={[
            { title: "Chapter One", chapter_index: 0, block_index: 0, level: 1, href: "#ch-0" },
            { title: "Deep Dive", chapter_index: 1, block_index: 2, level: 2, href: "#deep" },
          ]}
          chapters={CHAPTER_SUMMARIES}
          activeChapterIndex={1}
          onSelectChapter={onSelectChapter}
        />
      </div>,
    );

    expect(screen.getByText(`Broken ${HOSTILE_HTML}`)).toBeInTheDocument();
    expect(container.querySelector("img")).toBeNull();
    expect(container.innerHTML).toContain("&lt;img");

    const nav = screen.getByRole("navigation", { name: "章节目录" });
    const deepDive = within(nav).getByRole("button", { name: /Deep Dive/ });
    expect(deepDive).toHaveAttribute("data-chapter-index", "1");
    expect(deepDive).toHaveAttribute("data-nonlinear", "false");
    expect(deepDive).toHaveAttribute("aria-current", "location");
    fireEvent.click(deepDive);
    expect(onSelectChapter).toHaveBeenCalledWith(1, 2);

    const footnotes = screen.getByRole("region", { name: "非线性脚注与附录" });
    expect(within(footnotes).getByText("脚注 / 非线性章节 (1)")).toBeInTheDocument();
    const footnoteButton = within(footnotes).getByRole("button", { name: /Footnote A/ });
    expect(footnoteButton).toHaveAttribute("data-nonlinear", "true");
    fireEvent.click(footnoteButton);
    expect(onSelectChapter).toHaveBeenCalledWith(2, null);

    // Switching to the plain chapter tab keeps the linear jump callback contract.
    fireEvent.click(within(nav).getByRole("tab", { name: "正文章节 (2)" }));
    fireEvent.click(within(nav).getByRole("button", { name: /Chapter One/ }));
    expect(onSelectChapter).toHaveBeenCalledWith(0, null);
  });
});

describe("BilingualBlockList", () => {
  it("renders original, interlinear, and side-by-side modes without executing HTML", () => {
    const translations = { 0: translatedItem(0, HOSTILE_HTML) };

    const original = render(
      <BilingualBlockList mode="original" blocks={SOURCE_BLOCKS} translations={translations} />,
    );
    expect(mustQuery<HTMLElement>(original.container, "[data-bilingual-mode]")).toHaveAttribute(
      "data-bilingual-mode",
      "original",
    );
    expect(allElements(original.container, "[data-lumi-translation]")).toHaveLength(0);
    expect(allElements(original.container, "[data-block-index]")).toHaveLength(2);
    expect(original.container.textContent).not.toContain(HOSTILE_HTML);
    expect(original.container.querySelector("img")).toBeNull();
    original.unmount();

    const interlinear = render(
      <BilingualBlockList
        mode="interlinear"
        blocks={SOURCE_BLOCKS}
        translations={translations}
        targetLangLabel="简体中文"
      />,
    );
    const overlays = allElements(interlinear.container, '[data-lumi-translation="true"]');
    expect(overlays).toHaveLength(2);
    expect(at(overlays, 0)).toHaveAttribute("aria-live", "polite");
    expect(at(overlays, 0).hasAttribute("data-block-index")).toBe(false);
    expect(interlinear.container.textContent).toContain(HOSTILE_HTML);
    expect(interlinear.container.textContent).toContain("简体中文");
    expect(interlinear.container.textContent).toContain("待翻译");
    expect(interlinear.container.querySelector("img")).toBeNull();
    expect(interlinear.container.innerHTML).toContain("&lt;img");
    const blockIndexAttributes = allElements(interlinear.container, "[data-block-index]").map(
      (element) => element.getAttribute("data-block-index"),
    );
    expect(blockIndexAttributes).toEqual(["0", "1"]);
    interlinear.unmount();

    const sideBySide = render(
      <BilingualBlockList mode="side_by_side" blocks={SOURCE_BLOCKS} translations={translations} />,
    );
    expect(mustQuery<HTMLElement>(sideBySide.container, "[data-bilingual-mode]")).toHaveAttribute(
      "data-bilingual-mode",
      "side_by_side",
    );
    expect(mustQuery<HTMLElement>(sideBySide.container, '[data-block-index="0"]')).toHaveClass(
      "lumi-bilingual-row-side",
    );
    expect(sideBySide.container.querySelector("img")).toBeNull();
  });

  it("isolates block clicks, translate requests, and loading skeletons", () => {
    const onSelectBlock = vi.fn();
    const onRequestTranslateBlock = vi.fn();
    const translations = { 0: translatedItem(0, "第一段译文。") };

    const { container, rerender } = render(
      <BilingualBlockList
        mode="interlinear"
        blocks={SOURCE_BLOCKS}
        translations={translations}
        onSelectBlock={onSelectBlock}
        onRequestTranslateBlock={onRequestTranslateBlock}
      />,
    );

    fireEvent.click(mustQuery<HTMLElement>(container, '[data-block-index="0"]'));
    expect(onSelectBlock).toHaveBeenCalledWith(0);

    fireEvent.click(screen.getByRole("button", { name: "翻译此段" }));
    expect(onRequestTranslateBlock).toHaveBeenCalledWith(1);
    expect(onSelectBlock).toHaveBeenCalledTimes(1);

    rerender(
      <BilingualBlockList
        mode="interlinear"
        blocks={SOURCE_BLOCKS}
        translations={translations}
        loadingBlockIndices={[1]}
        onSelectBlock={onSelectBlock}
        onRequestTranslateBlock={onRequestTranslateBlock}
      />,
    );
    const loadingOverlay = at(
      allElements(container, '[data-lumi-translation="true"]'),
      1,
    );
    expect(loadingOverlay).toHaveAttribute("aria-busy", "true");
    expect(within(loadingOverlay as HTMLElement).getByRole("status")).toHaveAttribute(
      "aria-label",
      "正在翻译段落",
    );
    expect(within(loadingOverlay as HTMLElement).getByText("正在翻译…")).toBeInTheDocument();
  });
});

describe("InlineDictionaryPopover and FsrsReviewCard", () => {
  const dictionaryEntry: DictionaryEntry = {
    word: "projections",
    lemma: "projection",
    phonetic: "prəˈdʒekʃən",
    pos: "n.",
    definition: "A derived view of state built by replaying events.",
    translation: "投影",
    exchange: null,
  };
  const suggestion: DictionaryEntry = {
    word: "projectionist",
    lemma: "projectionist",
    phonetic: null,
    pos: "n.",
    definition: "Operator of a film projector.",
    translation: null,
    exchange: null,
  };
  const anchor: DictionaryVocabAnchor = {
    document_id: "doc_lib_1",
    chapter_index: 1,
    block_index: 2,
    sentence_index: 3,
    context_sentence: "A projection is rebuilt by replaying every stored event in order.",
    source_title: "Dual Habitat Handbook",
  };

  it("renders phonetics, lemma, suggestions and emits the exact coordinate anchor", () => {
    const onAddVocab = vi.fn();
    const onSelectSuggestion = vi.fn();
    const onClose = vi.fn();

    const { container, rerender } = render(
      <InlineDictionaryPopover
        query="projections"
        entry={dictionaryEntry}
        suggestions={[suggestion]}
        anchor={anchor}
        onAddVocab={onAddVocab}
        onSelectSuggestion={onSelectSuggestion}
        onClose={onClose}
      />,
    );

    expect(screen.getByRole("dialog", { name: "词典查词：projections" })).toBeInTheDocument();
    expect(screen.getByText("/prəˈdʒekʃən/")).toBeInTheDocument();
    expect(screen.getByText("词元：projection")).toBeInTheDocument();
    expect(screen.getByText("投影")).toBeInTheDocument();
    expect(
      screen.getByText("A derived view of state built by replaying events."),
    ).toBeInTheDocument();
    expect(screen.getByText(anchor.context_sentence)).toBeInTheDocument();
    expect(screen.getByText("第 2 章 · 第 3 段 · 句 4")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "projectionist" }));
    expect(onSelectSuggestion).toHaveBeenCalledWith(suggestion);

    fireEvent.click(screen.getByRole("button", { name: "＋ 加入生词本" }));
    expect(onAddVocab).toHaveBeenCalledTimes(1);
    expect(onAddVocab).toHaveBeenCalledWith({
      word: "projections",
      normalized_lemma: "projection",
      phonetic: "prəˈdʒekʃən",
      definition: "A derived view of state built by replaying events.",
      translation: "投影",
      document_id: "doc_lib_1",
      chapter_index: 1,
      block_index: 2,
      sentence_index: 3,
      context_sentence: anchor.context_sentence,
      source_title: "Dual Habitat Handbook",
    });

    fireEvent.click(screen.getByRole("button", { name: "关闭词典卡片" }));
    expect(onClose).toHaveBeenCalledTimes(1);
    fireEvent.keyDown(window, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(2);

    rerender(
      <InlineDictionaryPopover
        query="projections"
        entry={dictionaryEntry}
        anchor={{ ...anchor, context_sentence: HOSTILE_HTML }}
        alreadySaved
        onAddVocab={onAddVocab}
        onClose={onClose}
      />,
    );
    expect(screen.getByRole("button", { name: "✓ 已在生词本" })).toBeDisabled();
    expect(screen.getByText(HOSTILE_HTML)).toBeInTheDocument();
    expect(container.querySelector("img")).toBeNull();

    const closed = render(
      <InlineDictionaryPopover
        open={false}
        query="projections"
        entry={dictionaryEntry}
        anchor={anchor}
        onAddVocab={onAddVocab}
        onClose={onClose}
      />,
    );
    expect(closed.container).toBeEmptyDOMElement();
  });

  it("flips the FSRS card, maps keyboard shortcuts 1-4, and jumps back to the source", () => {
    const card: VocabCard = {
      id: "vc_1",
      word: "projection",
      normalized_lemma: "projection",
      phonetic: "prəˈdʒekʃən",
      definition: "A derived view of state built by replaying events.",
      translation: "投影",
      document_id: "doc_lib_1",
      chapter_index: 1,
      block_index: 2,
      sentence_index: 3,
      context_sentence: "A projection is rebuilt by replaying every stored event.",
      source_title: "Dual Habitat Handbook",
      fsrs: {
        stability: 2.5,
        difficulty: 5.1,
        elapsed_days: 1,
        scheduled_days: 2,
        reps: 1,
        lapses: 0,
        state: "review",
        due_at: 1_700_000_000_000,
        last_reviewed_at: 1_699_900_000_000,
      },
      created_at: 1_699_800_000_000,
      updated_at: 1_699_900_000_000,
    };
    const onRate = vi.fn();
    const onJumpToSource = vi.fn();

    const { container } = render(
      <FsrsReviewCard
        card={card}
        enableKeyboardShortcuts
        onRate={onRate}
        onJumpToSource={onJumpToSource}
      />,
    );

    const section = screen.getByRole("region", { name: "生词复习卡片：projection" });
    expect(section).toHaveAttribute("tabindex", "0");
    expect(within(section).getByRole("heading", { name: "projection" })).toBeInTheDocument();
    expect(within(section).getByText("/prəˈdʒekʃən/")).toBeInTheDocument();
    expect(within(section).getByText(/第 2 章 · 第 3 段 · 句 4/)).toBeInTheDocument();
    expect(
      within(section).queryByText("A derived view of state built by replaying events."),
    ).toBeNull();

    // Ratings stay locked until the card is revealed.
    fireEvent.keyDown(section, { key: "1" });
    expect(onRate).not.toHaveBeenCalled();
    fireEvent.keyDown(section, { key: " " });
    expect(
      within(section).getByText("A derived view of state built by replaying events."),
    ).toBeInTheDocument();
    expect(within(section).getByText("复习")).toBeInTheDocument();
    expect(within(section).getByText("稳定度 S 2.5d")).toBeInTheDocument();

    const ratings = screen.getByRole("group", { name: "FSRS 复习评分" });
    fireEvent.click(within(ratings).getByRole("button", { name: /良好 \(Good\)/ }));
    expect(onRate).toHaveBeenCalledWith("vc_1", "good");

    onRate.mockClear();
    fireEvent.keyDown(section, { key: "1" });
    fireEvent.keyDown(section, { key: "2" });
    fireEvent.keyDown(section, { key: "3" });
    fireEvent.keyDown(section, { key: "4" });
    expect(onRate.mock.calls).toEqual([
      ["vc_1", "again"],
      ["vc_1", "hard"],
      ["vc_1", "good"],
      ["vc_1", "easy"],
    ]);

    fireEvent.click(screen.getByRole("button", { name: "↗ 跳回原书原句" }));
    expect(onJumpToSource).toHaveBeenCalledTimes(1);
    expect(onJumpToSource).toHaveBeenCalledWith({
      document_id: "doc_lib_1",
      chapter_index: 1,
      block_index: 2,
      sentence_index: 3,
    });

    expect(container.querySelector("img")).toBeNull();
  });
});

describe("E2eeStatusCard", () => {
  const baseStatus: E2eeStatusSnapshot = {
    enabled: false,
    initialized: false,
    unlocked: false,
    backend: "web_dav",
    endpoint_url: null,
    bucket_or_root: null,
    region: null,
    allow_private_endpoint: false,
    vault_id: null,
    local_peer_id: null,
    wrap_generation: 0,
    has_credentials: false,
    last_pushed_local_seq: 0,
    peers_known: 0,
    blobs_synced: 0,
    last_synced_at: null,
    last_error: null,
  };

  it("renders uninitialized, locked, and unlocked states with their callbacks", () => {
    const onSync = vi.fn();
    const onUnlock = vi.fn();
    const onConfigure = vi.fn();

    const { container, rerender } = render(
      <E2eeStatusCard status={baseStatus} onSync={onSync} onUnlock={onUnlock} />,
    );
    expect(screen.getByText("未启用")).toBeInTheDocument();
    expect(screen.getByText(/尚未同步/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "解锁保险库" })).toBeNull();
    expect(mustQuery<HTMLElement>(container, "section")).toHaveAttribute(
      "data-e2ee-unlocked",
      "false",
    );
    const disabledSync = screen.getByRole("button", { name: "立即加密同步" });
    expect(disabledSync).toBeDisabled();
    fireEvent.click(disabledSync);
    expect(onSync).not.toHaveBeenCalled();

    rerender(
      <E2eeStatusCard
        status={{
          ...baseStatus,
          enabled: true,
          initialized: true,
          vault_id: "vault-abc",
          wrap_generation: 3,
          peers_known: 2,
          blobs_synced: 5,
          has_credentials: true,
          last_synced_at: 1_700_000_000_000,
        }}
        syncing
        onSync={onSync}
        onUnlock={onUnlock}
        onConfigure={onConfigure}
      />,
    );
    expect(screen.getByText("已锁定")).toBeInTheDocument();
    expect(screen.getByText("vault-abc")).toBeInTheDocument();
    expect(screen.getByText("v3")).toBeInTheDocument();
    expect(screen.getByText("2")).toBeInTheDocument();
    expect(screen.getByText("5")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "正在加密同步…" })).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "解锁保险库" }));
    expect(onUnlock).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole("button", { name: "配置同步" }));
    expect(onConfigure).toHaveBeenCalledTimes(1);

    rerender(
      <E2eeStatusCard
        status={{
          ...baseStatus,
          enabled: true,
          initialized: true,
          unlocked: true,
          vault_id: "vault-abc",
          wrap_generation: 4,
          peers_known: 3,
          blobs_synced: 6,
          last_error: "sync peer unreachable",
        }}
        onSync={onSync}
        onUnlock={onUnlock}
      />,
    );
    expect(screen.getByText("已解锁")).toBeInTheDocument();
    expect(mustQuery<HTMLElement>(container, "section")).toHaveAttribute(
      "data-e2ee-unlocked",
      "true",
    );
    expect(screen.queryByRole("button", { name: "解锁保险库" })).toBeNull();
    expect(screen.getByRole("alert")).toHaveTextContent("sync peer unreachable");
    const syncButton = screen.getByRole("button", { name: "立即加密同步" });
    expect(syncButton).toBeEnabled();
    fireEvent.click(syncButton);
    expect(onSync).toHaveBeenCalledTimes(1);
  });
});

// ---------------------------------------------------------------------------
// 3. HttpTransport M3 wire protocol
// ---------------------------------------------------------------------------

function installFetchMock() {
  return vi.spyOn(globalThis, "fetch");
}

type FetchMock = ReturnType<typeof installFetchMock>;

function jsonResponse(body: unknown, status = 200): Response {
  return {
    ok: status >= 200 && status < 300,
    status,
    json: () => Promise.resolve(body),
  } as Response;
}

function binaryResponse(bytes: Uint8Array, status = 200): Response {
  const buffer = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
  return {
    ok: status >= 200 && status < 300,
    status,
    arrayBuffer: () => Promise.resolve(buffer as ArrayBuffer),
  } as Response;
}

interface CapturedRequest {
  url: string;
  init: RequestInit;
}

function readFetch(fetchMock: FetchMock, index = 0): CapturedRequest {
  const call = fetchMock.mock.calls[index];
  if (!call) {
    throw new Error(`fetch was not called ${index + 1} time(s)`);
  }
  const input = call[0];
  if (typeof input !== "string") {
    throw new Error("expected fetch to be called with a string URL");
  }
  const init = call[1];
  if (!init) {
    throw new Error("expected a fetch init object");
  }
  return { url: input, init };
}

describe("HttpTransport M3 wire protocol", () => {
  const blobUploadInit = {
    sha256: "a".repeat(64),
    byte_length: 1024,
    mime: "application/epub+zip",
  } satisfies BlobUploadInitRequest;

  const blobSession = {
    upload_id: "up/1",
    sha256: "a".repeat(64),
    byte_length: 1024,
    mime: "application/epub+zip",
    received_bytes: 512,
    state: "incoming",
  } satisfies BlobUploadSession;

  const libraryImportRequest = {
    filename: "book.epub",
    mime: "application/epub+zip",
    data_base64: null,
    blob_sha256: "a".repeat(64),
    title_override: null,
    author_override: null,
    folder: "精读",
  } satisfies ImportLibraryFileRequest;

  const imapRequest = {
    host: "imap.example.com",
    port: 993,
    username: "reader",
    password: "imap-secret",
    folder: "INBOX",
    use_tls: true,
  } satisfies ConfigureImapRequest;

  const imapConfig = {
    host: "imap.example.com",
    port: 993,
    username: "reader",
    folder: "INBOX",
    use_tls: true,
    has_secret: true,
  } satisfies ImapMailboxConfig;

  const providerRequest = {
    id: null,
    name: "Local Offline",
    kind: "local_neural",
    endpoint_url: null,
    model: null,
    api_key: null,
    allow_private_endpoint: false,
    enabled: true,
  } satisfies UpsertTranslationProviderRequest;

  const translateRequest = {
    document_id: "doc_lib_1",
    chapter_index: 1,
    block_indices: [0, 1],
    target_lang: "zh-CN",
    provider_id: null,
  } satisfies TranslateBlocksRequest;

  const dictionaryImportRequest = {
    format: "tsv",
    content: "word\tdefinition\nprojection\ta derived view\n",
  } satisfies ImportDictionaryRequest;

  const dictionaryLookup = {
    query: "projections",
    normalized_query: "projections",
    exact: {
      word: "projection",
      lemma: "projection",
      phonetic: "/prəˈdʒekʃən/",
      pos: "n.",
      definition: "A derived view of state built by replaying events.",
      translation: "投影",
      exchange: null,
    },
    suggestions: [],
  } satisfies DictionaryLookupResponse;

  const reviewRequest = {
    card_id: "vc_1",
    rating: "good",
    now_ms: null,
  } satisfies ReviewVocabCardRequest;

  const configureE2eeRequest = {
    enabled: true,
    backend: "web_dav",
    endpoint_url: "https://dav.example.com/remote.php/dav",
    bucket_or_root: "lumi",
    region: null,
    access_key_or_user: "reader",
    secret_key_or_password: "dav-secret",
    passphrase: "correct horse battery",
    allow_private_endpoint: false,
  } satisfies ConfigureE2eeRequest;

  const endpoints: ReadonlyArray<{
    name: string;
    url: string;
    method: "GET" | "POST" | "PUT" | "DELETE";
    body?: unknown;
    response: unknown;
    expected: unknown;
    invoke: (transport: HttpTransport) => Promise<unknown>;
  }> = [
    {
      name: "initBlobUpload",
      url: "/api/v1/blobs/uploads",
      method: "POST",
      body: blobUploadInit,
      response: blobSession,
      expected: blobSession,
      invoke: (transport) => transport.initBlobUpload(blobUploadInit),
    },
    {
      name: "completeBlobUpload",
      url: "/api/v1/blobs/uploads/up%2F1/complete",
      method: "POST",
      response: { sha256: blobUploadInit.sha256, state: "ready" },
      expected: { sha256: blobUploadInit.sha256, state: "ready" },
      invoke: (transport) => transport.completeBlobUpload("up/1"),
    },
    {
      name: "importLibraryFile",
      url: "/api/v1/library/import",
      method: "POST",
      body: libraryImportRequest,
      response: { chapters_count: 2, head_seq: 12 },
      expected: { chapters_count: 2, head_seq: 12 },
      invoke: (transport) => transport.importLibraryFile(libraryImportRequest),
    },
    {
      name: "getImapConfig",
      url: "/api/v1/mailbox/imap",
      method: "GET",
      response: imapConfig,
      expected: imapConfig,
      invoke: (transport) => transport.getImapConfig(),
    },
    {
      name: "configureImap",
      url: "/api/v1/mailbox/imap",
      method: "PUT",
      body: imapRequest,
      response: imapConfig,
      expected: imapConfig,
      invoke: (transport) => transport.configureImap(imapRequest),
    },
    {
      name: "pullImapNewsletters",
      url: "/api/v1/mailbox/imap/pull",
      method: "POST",
      response: { fetched_messages: 3, imported_documents: 2, head_seq: 20 },
      expected: { fetched_messages: 3, imported_documents: 2, head_seq: 20 },
      invoke: (transport) => transport.pullImapNewsletters(),
    },
    {
      name: "listTranslationProviders",
      url: "/api/v1/translation/providers",
      method: "GET",
      response: [],
      expected: [],
      invoke: (transport) => transport.listTranslationProviders(),
    },
    {
      name: "upsertTranslationProvider",
      url: "/api/v1/translation/providers",
      method: "POST",
      body: providerRequest,
      response: { id: "local_neural", enabled: true },
      expected: { id: "local_neural", enabled: true },
      invoke: (transport) => transport.upsertTranslationProvider(providerRequest),
    },
    {
      name: "deleteTranslationProvider",
      url: "/api/v1/translation/providers/local%2Fneural",
      method: "DELETE",
      response: { deleted: true },
      expected: true,
      invoke: (transport) => transport.deleteTranslationProvider("local/neural"),
    },
    {
      name: "translateBlocks",
      url: "/api/v1/translation/blocks",
      method: "POST",
      body: translateRequest,
      response: { document_id: "doc_lib_1", chapter_index: 1, content_sha256: "c", items: [] },
      expected: { document_id: "doc_lib_1", chapter_index: 1, content_sha256: "c", items: [] },
      invoke: (transport) => transport.translateBlocks(translateRequest),
    },
    {
      name: "lookupDictionary",
      url: "/api/v1/dictionary/lookup?q=projections&limit=10",
      method: "GET",
      response: dictionaryLookup,
      expected: dictionaryLookup,
      invoke: (transport) => transport.lookupDictionary("projections"),
    },
    {
      name: "lookupDictionary with limit",
      url: "/api/v1/dictionary/lookup?q=projections&limit=3",
      method: "GET",
      response: dictionaryLookup,
      expected: dictionaryLookup,
      invoke: (transport) => transport.lookupDictionary("projections", 3),
    },
    {
      name: "importDictionary",
      url: "/api/v1/dictionary/import",
      method: "POST",
      body: dictionaryImportRequest,
      response: { imported_entries: 1, total_entries: 1 },
      expected: { imported_entries: 1, total_entries: 1 },
      invoke: (transport) => transport.importDictionary(dictionaryImportRequest),
    },
    {
      name: "listVocabCards",
      url: "/api/v1/vocab/cards?due_only=false",
      method: "GET",
      response: [],
      expected: [],
      invoke: (transport) => transport.listVocabCards(),
    },
    {
      name: "getVocabStats",
      url: "/api/v1/vocab/stats",
      method: "GET",
      response: { total_cards: 1, total_reviews: 1 },
      expected: { total_cards: 1, total_reviews: 1 },
      invoke: (transport) => transport.getVocabStats(),
    },
    {
      name: "reviewVocabCard",
      url: "/api/v1/vocab/review",
      method: "POST",
      body: reviewRequest,
      response: { card: { id: "vc_1" }, review: { rating: "good" }, head_seq: 30 },
      expected: { card: { id: "vc_1" }, review: { rating: "good" }, head_seq: 30 },
      invoke: (transport) => transport.reviewVocabCard(reviewRequest),
    },
    {
      name: "getE2eeStatus",
      url: "/api/v1/e2ee/status",
      method: "GET",
      response: { enabled: false, initialized: false, unlocked: false },
      expected: { enabled: false, initialized: false, unlocked: false },
      invoke: (transport) => transport.getE2eeStatus(),
    },
    {
      name: "configureE2ee",
      url: "/api/v1/e2ee/configure",
      method: "POST",
      body: configureE2eeRequest,
      response: { enabled: true, initialized: true },
      expected: { enabled: true, initialized: true },
      invoke: (transport) => transport.configureE2ee(configureE2eeRequest),
    },
    {
      name: "unlockE2ee",
      url: "/api/v1/e2ee/unlock",
      method: "POST",
      body: { passphrase: "correct horse battery" },
      response: { unlocked: true },
      expected: { unlocked: true },
      invoke: (transport) => transport.unlockE2ee({ passphrase: "correct horse battery" }),
    },
    {
      name: "rotateE2eePassphrase",
      url: "/api/v1/e2ee/rotate-passphrase",
      method: "POST",
      body: { old_passphrase: "correct horse battery", new_passphrase: "battery staple" },
      response: { wrap_generation: 4 },
      expected: { wrap_generation: 4 },
      invoke: (transport) =>
        transport.rotateE2eePassphrase({
          old_passphrase: "correct horse battery",
          new_passphrase: "battery staple",
        }),
    },
    {
      name: "triggerE2eeSync",
      url: "/api/v1/e2ee/sync",
      method: "POST",
      response: { pushed_packs: 1, pulled_packs: 2, head_seq: 40 },
      expected: { pushed_packs: 1, pulled_packs: 2, head_seq: 40 },
      invoke: (transport) => transport.triggerE2eeSync(),
    },
    {
      name: "getDocumentChapter",
      url: "/api/v1/documents/doc_lib_1/chapters/2",
      method: "GET",
      response: { document_id: "doc_lib_1", chapter_index: 2, title: "Chapter Three" },
      expected: { document_id: "doc_lib_1", chapter_index: 2, title: "Chapter Three" },
      invoke: (transport) => transport.getDocumentChapter("doc_lib_1", 2),
    },
  ];

  it.each(endpoints)("$name uses $method $url", async (endpoint) => {
    const fetchMock = installFetchMock();
    fetchMock.mockResolvedValue(jsonResponse(endpoint.response));

    await expect(endpoint.invoke(new HttpTransport())).resolves.toEqual(endpoint.expected);

    expect(fetchMock).toHaveBeenCalledTimes(1);
    const captured = readFetch(fetchMock);
    expect(captured.url).toBe(endpoint.url);
    expect(captured.init.method ?? "GET").toBe(endpoint.method);
    expect(captured.init.credentials).toBe("same-origin");
    expect(captured.init.headers).toMatchObject({ "Content-Type": "application/json" });
    if (endpoint.body === undefined) {
      expect(captured.init.body).toBeUndefined();
    } else {
      expect(captured.init.body).toBe(JSON.stringify(endpoint.body));
    }
  });

  it("streams resumable blob chunks with the chunk-offset header", async () => {
    const fetchMock = installFetchMock();
    fetchMock.mockResolvedValue(jsonResponse({ ...blobSession, received_bytes: 1024 }));
    const chunk = new Uint8Array([0, 1, 2, 3, 255]);

    const session = await new HttpTransport().uploadBlobChunk("up/1", chunk, 128);
    expect(session.received_bytes).toBe(1024);

    const captured = readFetch(fetchMock);
    expect(captured.url).toBe("/api/v1/blobs/uploads/up%2F1");
    expect(captured.init.method).toBe("PUT");
    expect(captured.init.credentials).toBe("same-origin");
    expect(captured.init.headers).toEqual({
      "Content-Type": "application/octet-stream",
      "X-Lumi-Chunk-Offset": "128",
    });
    const body = captured.init.body;
    if (!(body instanceof Uint8Array)) {
      throw new Error("expected a binary request body");
    }
    expect(Array.from(body)).toEqual([0, 1, 2, 3, 255]);
  });

  it("fetches a byte range and surfaces blob_missing as a retryable TransportError", async () => {
    const fetchMock = installFetchMock();
    const bytes = new Uint8Array([7, 8, 9]);
    fetchMock.mockResolvedValue(binaryResponse(bytes));

    await expect(
      new HttpTransport().fetchBlobBytes("f".repeat(64), { start: 0, end: 63 }),
    ).resolves.toEqual(bytes);

    const captured = readFetch(fetchMock);
    expect(captured.url).toBe(`/api/v1/blobs/${"f".repeat(64)}`);
    expect(captured.init.method ?? "GET").toBe("GET");
    expect(captured.init.credentials).toBe("same-origin");
    expect(captured.init.headers).toEqual({ Range: "bytes=0-63" });

    fetchMock.mockReset();
    fetchMock.mockResolvedValue(
      jsonResponse(
        { code: "blob_missing", message: "Blob bytes not available locally", retryable: true },
        404,
      ),
    );

    const failure = await new HttpTransport()
      .fetchBlobBytes("e".repeat(64))
      .then(() => null)
      .catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(TransportError);
    const transportError = failure as TransportError;
    expect(transportError.payload).toEqual({
      code: "blob_missing",
      message: "Blob bytes not available locally",
      retryable: true,
    });
    expect(transportError.payload.retryable).toBe(true);
  });

  it("returns null for 404 chapter and IMAP lookups and falls back to a generic error", async () => {
    const fetchMock = installFetchMock();
    fetchMock.mockResolvedValue({
      ok: false,
      status: 404,
      json: () => Promise.reject(new Error("404 body must not be read")),
    } as Response);

    await expect(new HttpTransport().getDocumentChapter("doc missing", 7)).resolves.toBeNull();
    expect(readFetch(fetchMock).url).toBe(
      `/api/v1/documents/${encodeURIComponent("doc missing")}/chapters/7`,
    );

    await expect(new HttpTransport().getImapConfig()).resolves.toBeNull();
    expect(readFetch(fetchMock, 1).url).toBe("/api/v1/mailbox/imap");

    fetchMock.mockReset();
    fetchMock.mockResolvedValue(jsonResponse({ code: "quota_exceeded", message: "too large" }, 413));
    const failure = await new HttpTransport()
      .getDocumentChapter("doc_lib_1", 0)
      .then(() => null)
      .catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(TransportError);
    expect((failure as TransportError).payload).toEqual({
      code: "quota_exceeded",
      message: "too large",
      retryable: false,
    });
  });
});
