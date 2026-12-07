/*
 * MIT License — Self-contained foliate-js compatible column/section paginator controller.
 * Supports paginated CSS multi-column and scrolled flows, nonlinear section isolation,
 * and instant zero-transition E-Ink refreshes when `einkMode` or `data-eink="true"` is active.
 */

export type PaginatorFlow = "paginated" | "scrolled";

export interface PaginatorSection {
  index: number;
  id?: string;
  title?: string;
  href?: string | null;
  isNonlinear?: boolean;
  /** Optional relative weight (e.g. `char_count`) for smoother overall book fraction estimates. */
  size?: number;
}

export interface PaginatorLocation {
  sectionIndex: number;
  pageIndex: number;
  pageCount: number;
  /** 0..1 progress within the current section. */
  fraction: number;
  /** 0..1 progress across linear sections only (nonlinear footnotes never advance book progress). */
  bookFraction: number;
  isNonlinear: boolean;
  atStart: boolean;
  atEnd: boolean;
}

export interface PaginatorOptions {
  flow?: PaginatorFlow;
  gap?: number;
  maxColumnCount?: number;
  minColumnWidth?: number;
  margin?: number;
  einkMode?: boolean;
  rtl?: boolean;
  onRelocate?: (location: PaginatorLocation) => void;
}

export interface PaginationMetrics {
  columnCount: number;
  columnWidth: number;
  pageStride: number;
  pageCount: number;
}

export interface PaginatorMoveResult {
  moved: boolean;
  sectionChanged: boolean;
  location: PaginatorLocation;
}

const DEFAULT_OPTIONS: Required<Omit<PaginatorOptions, "onRelocate">> = {
  flow: "paginated",
  gap: 32,
  maxColumnCount: 2,
  minColumnWidth: 320,
  margin: 24,
  einkMode: false,
  rtl: false,
};

function clamp01(value: number): number {
  if (!Number.isFinite(value)) return 0;
  return Math.max(0, Math.min(1, value));
}

function normalizeHrefBase(href: string): string {
  const hashIdx = href.indexOf("#");
  const base = hashIdx === -1 ? href : href.slice(0, hashIdx);
  return base.trim().replace(/^\.?\//, "").toLowerCase();
}

/**
 * Returns `true` when E-Ink mode is explicitly requested or when `data-eink="true"` is active
 * on `container`, any ancestor of `container`, or `document.documentElement`.
 */
export function isEinkActive(
  container?: HTMLElement | null,
  explicitEinkMode?: boolean,
): boolean {
  if (explicitEinkMode === true) return true;
  if (container) {
    if (container.getAttribute("data-eink") === "true") return true;
    if (typeof container.closest === "function" && container.closest('[data-eink="true"]')) {
      return true;
    }
  }
  if (typeof document !== "undefined") {
    if (document.documentElement?.getAttribute("data-eink") === "true") return true;
    if (document.body?.getAttribute("data-eink") === "true") return true;
  }
  return false;
}

/**
 * Computes deterministic CSS multi-column metrics for a viewport and measured content width.
 */
export function computePaginationMetrics(
  viewportWidth: number,
  scrollWidth: number,
  gap: number,
  options?: { maxColumnCount?: number; minColumnWidth?: number },
): PaginationMetrics {
  const safeGap = Math.max(0, Number.isFinite(gap) ? gap : DEFAULT_OPTIONS.gap);
  const safeViewport = Math.max(1, Number.isFinite(viewportWidth) ? viewportWidth : 1);
  const maxCols = Math.max(1, Math.floor(options?.maxColumnCount ?? DEFAULT_OPTIONS.maxColumnCount));
  const minColW = Math.max(120, options?.minColumnWidth ?? DEFAULT_OPTIONS.minColumnWidth);

  const fittingCols = Math.floor((safeViewport + safeGap) / (minColW + safeGap));
  const columnCount = Math.max(1, Math.min(maxCols, fittingCols));
  const columnWidth = Math.max(1, (safeViewport - safeGap * (columnCount - 1)) / columnCount);
  const pageStride = safeViewport + safeGap;
  const safeScroll = Math.max(safeViewport, Number.isFinite(scrollWidth) ? scrollWidth : safeViewport);
  const pageCount = Math.max(1, Math.ceil((safeScroll + safeGap - 1) / pageStride));

  return {
    columnCount,
    columnWidth,
    pageStride,
    pageCount,
  };
}

/**
 * Self-contained section & column pagination controller compatible with React refs and E-Ink.
 */
export class FoliatePaginator {
  private container: HTMLElement | null = null;
  private contentEl: HTMLElement | null = null;
  private resizeObserver: ResizeObserver | null = null;
  private sections: PaginatorSection[] = [];
  private sectionIndex = 0;
  private lastLinearSectionIndex = 0;
  private lastLinearFraction = 0;
  private pageIndex = 0;
  private pageCount = 1;
  private pageStride = 1;
  private options: Required<Omit<PaginatorOptions, "onRelocate">>;
  private onRelocate?: (location: PaginatorLocation) => void;

  constructor(options: PaginatorOptions = {}) {
    this.options = {
      flow: options.flow ?? DEFAULT_OPTIONS.flow,
      gap: options.gap ?? DEFAULT_OPTIONS.gap,
      maxColumnCount: options.maxColumnCount ?? DEFAULT_OPTIONS.maxColumnCount,
      minColumnWidth: options.minColumnWidth ?? DEFAULT_OPTIONS.minColumnWidth,
      margin: options.margin ?? DEFAULT_OPTIONS.margin,
      einkMode: options.einkMode ?? DEFAULT_OPTIONS.einkMode,
      rtl: options.rtl ?? DEFAULT_OPTIONS.rtl,
    };
    this.onRelocate = options.onRelocate;
  }

  /** Attaches the paginator to a viewport `container` and optional inner `contentEl`. */
  attach(container: HTMLElement, contentEl?: HTMLElement): void {
    this.detach();
    this.container = container;
    this.contentEl = contentEl ?? container;

    if (typeof ResizeObserver !== "undefined") {
      this.resizeObserver = new ResizeObserver(() => {
        this.layout(false);
      });
      this.resizeObserver.observe(container);
    }

    this.applyStyles();
    this.layout(false);
  }

  /** Detaches observers and releases DOM references. */
  detach(): void {
    if (this.resizeObserver) {
      this.resizeObserver.disconnect();
      this.resizeObserver = null;
    }
    this.container = null;
    this.contentEl = null;
  }

  /** Returns `true` if E-Ink zero-transition rendering is currently active. */
  isEinkMode(): boolean {
    return isEinkActive(this.container, this.options.einkMode);
  }

  /** Returns `"none"` under E-Ink mode, otherwise a subtle page-turn transform transition. */
  getTransitionStyle(): string {
    return this.isEinkMode() ? "none" : "transform 180ms ease-out";
  }

  /** Updates paginator configuration and reapplies layout styles immediately. */
  setOptions(partial: Partial<PaginatorOptions>): PaginatorLocation {
    if (partial.flow !== undefined) this.options.flow = partial.flow;
    if (partial.gap !== undefined) this.options.gap = partial.gap;
    if (partial.maxColumnCount !== undefined) this.options.maxColumnCount = partial.maxColumnCount;
    if (partial.minColumnWidth !== undefined) this.options.minColumnWidth = partial.minColumnWidth;
    if (partial.margin !== undefined) this.options.margin = partial.margin;
    if (partial.einkMode !== undefined) this.options.einkMode = partial.einkMode;
    if (partial.rtl !== undefined) this.options.rtl = partial.rtl;
    if ("onRelocate" in partial) this.onRelocate = partial.onRelocate;

    this.applyStyles();
    return this.layout(false);
  }

  /** Toggles E-Ink zero-transition mode explicitly. */
  setEinkMode(enabled: boolean): PaginatorLocation {
    return this.setOptions({ einkMode: enabled });
  }

  /** Replaces the section manifest (chapters / PDF pages / footnotes). */
  setSections(sections: readonly PaginatorSection[]): void {
    this.sections = sections.map((sec) => ({ ...sec }));
    if (this.sections.length > 0 && !this.findSection(this.sectionIndex)) {
      const firstLinear = this.sections.find((s) => !s.isNonlinear) ?? this.sections[0];
      if (firstLinear) {
        this.sectionIndex = firstLinear.index;
        if (!firstLinear.isNonlinear) {
          this.lastLinearSectionIndex = firstLinear.index;
          this.lastLinearFraction = 0;
        }
      }
    }
  }

  /** Recomputes column geometry and clamps the current page index. */
  layout(emit = true): PaginatorLocation {
    this.applyStyles();
    const container = this.container;
    const content = this.contentEl;

    if (container && content) {
      if (this.options.flow === "paginated") {
        const innerWidth = Math.max(1, container.clientWidth - this.options.margin * 2);
        const metrics = computePaginationMetrics(
          innerWidth,
          content.scrollWidth,
          this.options.gap,
          {
            maxColumnCount: this.options.maxColumnCount,
            minColumnWidth: this.options.minColumnWidth,
          },
        );
        content.style.columnCount = String(metrics.columnCount);
        content.style.columnWidth = `${metrics.columnWidth}px`;
        content.style.columnGap = `${this.options.gap}px`;
        content.style.columnFill = "auto";
        this.pageStride = metrics.pageStride;
        this.pageCount = metrics.pageCount;
      } else {
        const viewportH = Math.max(1, container.clientHeight);
        const totalH = Math.max(viewportH, content.scrollHeight);
        this.pageStride = viewportH;
        this.pageCount = Math.max(1, Math.ceil(totalH / viewportH));
      }
    } else {
      this.pageCount = Math.max(1, this.pageCount);
    }

    this.pageIndex = Math.max(0, Math.min(this.pageIndex, this.pageCount - 1));
    this.applyViewportOffset();
    const loc = this.getLocation();
    if (!loc.isNonlinear) {
      this.lastLinearSectionIndex = loc.sectionIndex;
      this.lastLinearFraction = loc.fraction;
    }
    if (emit) {
      this.onRelocate?.(loc);
    }
    return loc;
  }

  /** Returns the current deterministic `PaginatorLocation` snapshot. */
  getLocation(): PaginatorLocation {
    const activeSec = this.findSection(this.sectionIndex);
    const isNonlinear = activeSec?.isNonlinear === true;
    const fraction =
      this.pageCount <= 1 ? 0 : clamp01(this.pageIndex / (this.pageCount - 1));
    const bookFraction = isNonlinear
      ? this.resolveLinearProgress(this.lastLinearSectionIndex, this.lastLinearFraction)
      : this.resolveLinearProgress(this.sectionIndex, fraction);
    const linearSections = this.getLinearSections();
    const firstLinearIdx = linearSections[0]?.index ?? 0;
    const lastLinearIdx = linearSections[linearSections.length - 1]?.index ?? this.sectionIndex;

    return {
      sectionIndex: this.sectionIndex,
      pageIndex: this.pageIndex,
      pageCount: this.pageCount,
      fraction,
      bookFraction,
      isNonlinear,
      atStart: !isNonlinear && this.sectionIndex === firstLinearIdx && this.pageIndex === 0,
      atEnd:
        !isNonlinear &&
        this.sectionIndex === lastLinearIdx &&
        this.pageIndex >= this.pageCount - 1,
    };
  }

  /** Computes overall 0..1 progress strictly across linear sections. */
  resolveLinearProgress(sectionIndex: number, sectionFraction: number): number {
    const linear = this.getLinearSections();
    if (linear.length === 0) return 0;
    const safeFrac = clamp01(sectionFraction);

    let totalWeight = 0;
    for (const sec of linear) {
      totalWeight += sec.size && sec.size > 0 ? sec.size : 1;
    }
    if (totalWeight <= 0) return 0;

    let passedWeight = 0;
    for (const sec of linear) {
      const weight = sec.size && sec.size > 0 ? sec.size : 1;
      if (sec.index === sectionIndex) {
        return clamp01((passedWeight + weight * safeFrac) / totalWeight);
      }
      passedWeight += weight;
    }
    return 0;
  }

  /** Navigates to a 0-based page inside the current section. */
  goToPage(pageIndex: number): PaginatorLocation {
    const safe = Math.max(0, Math.min(Math.floor(pageIndex), Math.max(0, this.pageCount - 1)));
    this.pageIndex = safe;
    this.applyViewportOffset();
    const loc = this.getLocation();
    if (!loc.isNonlinear) {
      this.lastLinearSectionIndex = loc.sectionIndex;
      this.lastLinearFraction = loc.fraction;
    }
    this.onRelocate?.(loc);
    return loc;
  }

  /** Navigates to a 0..1 fraction inside the current section. */
  goToFraction(fraction: number): PaginatorLocation {
    const clamped = clamp01(fraction);
    const targetPage = this.pageCount <= 1 ? 0 : Math.round(clamped * (this.pageCount - 1));
    return this.goToPage(targetPage);
  }

  /** Switches active section and resets page to `"start"`, `"end"`, or an explicit 0-based page. */
  goToSection(
    sectionIndex: number,
    initialPage: "start" | "end" | number = "start",
  ): PaginatorLocation {
    const target = Math.max(0, Math.floor(sectionIndex));
    this.sectionIndex = target;
    if (initialPage === "end") {
      this.pageIndex = Math.max(0, this.pageCount - 1);
    } else if (typeof initialPage === "number") {
      this.pageIndex = Math.max(0, Math.floor(initialPage));
    } else {
      this.pageIndex = 0;
    }
    return this.layout(true);
  }

  /** Resolves a TOC `href` (stripping `#fragment`) to its section and navigates there. */
  goToTocHref(href: string): PaginatorLocation | null {
    const normalized = normalizeHrefBase(href);
    if (!normalized) return null;
    const match = this.sections.find(
      (sec) => sec.href && normalizeHrefBase(sec.href) === normalized,
    );
    if (!match) return null;
    return this.goToSection(match.index, "start");
  }

  /** Advances one page, or transitions to the start of the next linear section. */
  next(): PaginatorMoveResult {
    if (this.pageIndex + 1 < this.pageCount) {
      return {
        moved: true,
        sectionChanged: false,
        location: this.goToPage(this.pageIndex + 1),
      };
    }
    const linear = this.getLinearSections();
    const pos = linear.findIndex((s) => s.index === this.sectionIndex);
    const nextSec = pos >= 0 ? linear[pos + 1] : undefined;
    if (nextSec) {
      return {
        moved: true,
        sectionChanged: true,
        location: this.goToSection(nextSec.index, "start"),
      };
    }
    return { moved: false, sectionChanged: false, location: this.getLocation() };
  }

  /** Moves back one page, or transitions to the end of the previous linear section. */
  prev(): PaginatorMoveResult {
    if (this.pageIndex > 0) {
      return {
        moved: true,
        sectionChanged: false,
        location: this.goToPage(this.pageIndex - 1),
      };
    }
    const linear = this.getLinearSections();
    const pos = linear.findIndex((s) => s.index === this.sectionIndex);
    const prevSec = pos > 0 ? linear[pos - 1] : undefined;
    if (prevSec) {
      return {
        moved: true,
        sectionChanged: true,
        location: this.goToSection(prevSec.index, "end"),
      };
    }
    return { moved: false, sectionChanged: false, location: this.getLocation() };
  }

  /** Brings a descendant element (e.g. resolved from CFI or TOC anchor) into the active page. */
  goToElement(element: HTMLElement): PaginatorLocation {
    const eink = this.isEinkMode();
    if (this.options.flow === "paginated" && this.container && this.contentEl) {
      const containerRect = this.container.getBoundingClientRect();
      const elRect = element.getBoundingClientRect();
      const currentShift = this.pageIndex * this.pageStride;
      const relX = elRect.left - containerRect.left + currentShift;
      const targetPage = Math.max(0, Math.floor(relX / Math.max(1, this.pageStride)));
      return this.goToPage(targetPage);
    }
    if (typeof element.scrollIntoView === "function") {
      element.scrollIntoView({ behavior: eink ? "auto" : "smooth", block: "start" });
    }
    return this.getLocation();
  }

  private findSection(index: number): PaginatorSection | undefined {
    return this.sections.find((s) => s.index === index);
  }

  private getLinearSections(): PaginatorSection[] {
    return this.sections.filter((s) => !s.isNonlinear);
  }

  private applyStyles(): void {
    const container = this.container;
    const content = this.contentEl;
    if (!container || !content) return;

    const eink = this.isEinkMode();
    const transition = eink ? "none" : "transform 180ms ease-out";

    container.style.transition = transition;
    container.style.scrollBehavior = eink ? "auto" : "smooth";
    content.style.transition = transition;
    if (eink) {
      content.style.animation = "none";
    }

    if (this.options.flow === "paginated") {
      container.style.overflowX = "hidden";
      container.style.overflowY = "hidden";
      container.style.padding = `0 ${this.options.margin}px`;
      content.style.boxSizing = "border-box";
    } else {
      container.style.overflowX = "hidden";
      container.style.overflowY = "auto";
      container.style.padding = `${this.options.margin}px`;
      content.style.columnCount = "auto";
      content.style.columnWidth = "auto";
      content.style.columnGap = "0px";
      content.style.transform = "none";
    }
  }

  private applyViewportOffset(): void {
    const container = this.container;
    const content = this.contentEl;
    if (!container || !content) return;

    const eink = this.isEinkMode();
    content.style.transition = eink ? "none" : "transform 180ms ease-out";

    if (this.options.flow === "paginated") {
      const sign = this.options.rtl ? 1 : -1;
      const offsetPx = sign * this.pageIndex * this.pageStride;
      content.style.transform = offsetPx === 0 ? "translateX(0px)" : `translateX(${offsetPx}px)`;
    } else {
      const top = this.pageIndex * this.pageStride;
      if (typeof container.scrollTo === "function") {
        container.scrollTo({ top, behavior: eink ? "auto" : "smooth" });
      } else {
        container.scrollTop = top;
      }
    }
  }
}

/** Convenience factory for constructing a `FoliatePaginator`. */
export function createPaginator(options?: PaginatorOptions): FoliatePaginator {
  return new FoliatePaginator(options);
}
