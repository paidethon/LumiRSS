/*
 * MIT License — Self-contained foliate-js compatible EPUB Canonical Fragment Identifier (CFI)
 * parser, comparator, generator, and DOM Range resolver following IDPF EPUB CFI 1.1.
 * Vendored locally for zero external CDN dependencies inside LumiRSS v3.
 */

export interface CfiStep {
  /** Step number: even >= 2 addresses 1-based element children (`index / 2`), odd >= 1 addresses character data chunks. */
  index: number;
  /** Optional XML ID assertion (e.g. `[ch-0]`). */
  id?: string;
  /** Optional character offset (`:N`) on terminal text step. */
  offset?: number;
  /** Optional temporal offset (`~seconds`). */
  temporal?: number;
  /** Optional spatial offset (`@x:y`). */
  spatial?: [number, number];
  /** Optional text location assertion (`[before,after]`). */
  text?: [string | undefined, string | undefined];
  /** Optional side bias parameter (`;s=a` or `;s=b`). */
  side?: "a" | "b";
  /** Additional semicolon-delimited assertion parameters (`;key=value`). */
  params?: Record<string, string[]>;
}

/** Indirection-separated (`!`) list of step arrays. */
export type CfiPath = CfiStep[][];

export type ParsedCfi =
  | {
      readonly isRange: false;
      readonly parts: CfiPath;
    }
  | {
      readonly isRange: true;
      readonly parent: CfiPath;
      readonly start: CfiPath;
      readonly end: CfiPath;
    };

export interface CfiFromSpineOptions {
  chapterId?: string;
  isNonlinear?: boolean;
  /** Force range CFI format even when `startOffset === endOffset`. */
  asRange?: boolean;
}

export interface CfiDomOptions {
  /** Return `false` to skip ignored DOM nodes (such as injected translation overlays). */
  filter?: (node: Node) => boolean;
}

export interface DomRangeToCfiOptions extends CfiDomOptions {
  spineIndex?: number;
  chapterId?: string;
  isNonlinear?: boolean;
}

const CFI_WRAPPER_RE = /^epubcfi\(([\s\S]*)\)$/;
const ESCAPABLE_RE = /[\^[\](),;=]/g;

/** Returns `true` if `value` is wrapped in `epubcfi(...)`. */
export function isCfiString(value: string): boolean {
  return CFI_WRAPPER_RE.test(value.trim());
}

/** Escapes special EPUB CFI assertion characters using circumflex (`^`). */
export function escapeCfiAssertion(value: string): string {
  return value.replace(ESCAPABLE_RE, (ch) => `^${ch}`);
}

/** Unescapes circumflex-escaped characters inside an EPUB CFI assertion. */
export function unescapeCfiAssertion(value: string): string {
  let out = "";
  for (let i = 0; i < value.length; i += 1) {
    const ch = value[i];
    if (ch === "^" && i + 1 < value.length) {
      out += value[i + 1] ?? "";
      i += 1;
    } else if (ch !== undefined) {
      out += ch;
    }
  }
  return out;
}

function splitUnescaped(input: string, delimiter: string): string[] {
  const parts: string[] = [];
  let current = "";
  let bracketDepth = 0;
  for (let i = 0; i < input.length; i += 1) {
    const ch = input[i];
    if (ch === "^" && i + 1 < input.length) {
      current += ch + (input[i + 1] ?? "");
      i += 1;
      continue;
    }
    if (ch === "[") {
      bracketDepth += 1;
      current += ch;
      continue;
    }
    if (ch === "]") {
      if (bracketDepth > 0) bracketDepth -= 1;
      current += ch;
      continue;
    }
    if (ch === delimiter && bracketDepth === 0) {
      parts.push(current);
      current = "";
      continue;
    }
    if (ch !== undefined) {
      current += ch;
    }
  }
  parts.push(current);
  return parts;
}

function parseAssertion(raw: string, step: CfiStep, isTextStep: boolean): void {
  const segments = splitUnescaped(raw, ";");
  const primary = segments[0] ?? "";

  if (primary.length > 0) {
    if (isTextStep && primary.includes(",")) {
      const commaParts = splitUnescaped(primary, ",");
      const before = commaParts[0] ? unescapeCfiAssertion(commaParts[0]) : undefined;
      const after = commaParts[1] ? unescapeCfiAssertion(commaParts[1]) : undefined;
      step.text = [before, after];
    } else if (isTextStep) {
      step.text = [unescapeCfiAssertion(primary), undefined];
    } else {
      step.id = unescapeCfiAssertion(primary);
    }
  }

  for (let i = 1; i < segments.length; i += 1) {
    const seg = segments[i];
    if (!seg) continue;
    const eqIdx = seg.indexOf("=");
    if (eqIdx === -1) {
      const key = unescapeCfiAssertion(seg);
      step.params = step.params ?? {};
      const existing = step.params[key] ?? [];
      existing.push("1");
      step.params[key] = existing;
      continue;
    }
    const key = unescapeCfiAssertion(seg.slice(0, eqIdx));
    const rawVals = splitUnescaped(seg.slice(eqIdx + 1), ",").map(unescapeCfiAssertion);
    if (key === "s" && (rawVals[0] === "a" || rawVals[0] === "b")) {
      step.side = rawVals[0];
    } else {
      step.params = step.params ?? {};
      const existing = step.params[key] ?? [];
      existing.push(...rawVals);
      step.params[key] = existing;
    }
  }
}

function readBracketed(src: string, start: number): { content: string; nextIndex: number } {
  let content = "";
  let i = start + 1;
  while (i < src.length) {
    const ch = src[i];
    if (ch === "^" && i + 1 < src.length) {
      content += ch + (src[i + 1] ?? "");
      i += 2;
      continue;
    }
    if (ch === "]") {
      return { content, nextIndex: i + 1 };
    }
    if (ch !== undefined) {
      content += ch;
    }
    i += 1;
  }
  throw new Error(`Unterminated CFI assertion bracket starting at index ${start}`);
}

function readDigits(src: string, start: number): { value: number; nextIndex: number } {
  let i = start;
  while (i < src.length) {
    const code = src.charCodeAt(i);
    if (code >= 48 && code <= 57) {
      i += 1;
    } else {
      break;
    }
  }
  if (i === start) {
    throw new Error(`Expected integer in CFI at index ${start}`);
  }
  const value = Number.parseInt(src.slice(start, i), 10);
  if (!Number.isSafeInteger(value) || value < 0) {
    throw new Error(`Invalid integer in CFI at index ${start}`);
  }
  return { value, nextIndex: i };
}

function readNumber(src: string, start: number): { value: number; nextIndex: number } {
  let i = start;
  let seenDot = false;
  while (i < src.length) {
    const ch = src[i];
    const code = src.charCodeAt(i);
    if (code >= 48 && code <= 57) {
      i += 1;
    } else if (ch === "." && !seenDot) {
      seenDot = true;
      i += 1;
    } else {
      break;
    }
  }
  if (i === start || src.slice(start, i) === ".") {
    throw new Error(`Expected number in CFI at index ${start}`);
  }
  const value = Number.parseFloat(src.slice(start, i));
  if (!Number.isFinite(value)) {
    throw new Error(`Invalid float in CFI at index ${start}`);
  }
  return { value, nextIndex: i };
}

function parseLocalPath(src: string, allowLeadingIndirection: boolean): CfiPath {
  const parts: CfiStep[][] = [];
  let current: CfiStep[] = [];
  let endedWithIndirection = false;
  let i = 0;

  while (i < src.length) {
    const ch = src[i];
    endedWithIndirection = false;

    if (ch === "!") {
      // Tolerate shorthand `![id]!` assertion placed after a nonlinear indirection marker
      if (src[i + 1] === "[" && current.length > 0) {
        const lastStep = current[current.length - 1];
        if (lastStep) {
          const { content, nextIndex } = readBracketed(src, i + 1);
          parseAssertion(content, lastStep, lastStep.index % 2 === 1);
          lastStep.params = lastStep.params ?? {};
          lastStep.params.nonlinear = ["1"];
          i = nextIndex;
          if (src[i] === "!") {
            parts.push(current);
            current = [];
            endedWithIndirection = true;
            i += 1;
          }
          continue;
        }
      }
      if (current.length === 0 && parts.length === 0 && !allowLeadingIndirection) {
        throw new Error("Unexpected leading '!' in CFI path");
      }
      parts.push(current);
      current = [];
      endedWithIndirection = true;
      i += 1;
      continue;
    }

    if (ch === "/") {
      const { value: stepIndex, nextIndex } = readDigits(src, i + 1);
      const step: CfiStep = { index: stepIndex };
      i = nextIndex;

      if (src[i] === "[") {
        const { content, nextIndex: afterBracket } = readBracketed(src, i);
        parseAssertion(content, step, stepIndex % 2 === 1);
        i = afterBracket;
      }

      if (src[i] === ":") {
        const { value: offset, nextIndex: afterOffset } = readDigits(src, i + 1);
        step.offset = offset;
        i = afterOffset;
        if (src[i] === "[") {
          const { content, nextIndex: afterBracket } = readBracketed(src, i);
          parseAssertion(content, step, true);
          i = afterBracket;
        }
      }

      if (src[i] === "~") {
        const { value: temporal, nextIndex: afterTemporal } = readNumber(src, i + 1);
        step.temporal = temporal;
        i = afterTemporal;
      }

      if (src[i] === "@") {
        const { value: x, nextIndex: afterX } = readNumber(src, i + 1);
        if (src[afterX] !== ":") {
          throw new Error(`Expected ':' in spatial offset at index ${afterX}`);
        }
        const { value: y, nextIndex: afterY } = readNumber(src, afterX + 1);
        step.spatial = [x, y];
        i = afterY;
      }

      if (src[i] === "[") {
        const { content, nextIndex: afterBracket } = readBracketed(src, i);
        parseAssertion(content, step, step.index % 2 === 1 || step.offset !== undefined);
        i = afterBracket;
      }

      current.push(step);
      continue;
    }

    if (ch === ":" && current.length === 0 && allowLeadingIndirection) {
      const { value: offset, nextIndex: afterOffset } = readDigits(src, i + 1);
      const step: CfiStep = { index: 1, offset };
      i = afterOffset;
      if (src[i] === "[") {
        const { content, nextIndex: afterBracket } = readBracketed(src, i);
        parseAssertion(content, step, true);
        i = afterBracket;
      }
      current.push(step);
      continue;
    }

    throw new Error(`Unexpected token '${ch ?? ""}' in CFI at index ${i}`);
  }

  if (current.length > 0 || parts.length === 0 || endedWithIndirection) {
    parts.push(current);
  }
  return parts;
}

/**
 * Parses an EPUB CFI string (`epubcfi(...)`) into its structured representation.
 * Throws an `Error` if the CFI is syntactically invalid.
 */
export function parseCfi(cfi: string): ParsedCfi {
  const trimmed = cfi.trim();
  const match = CFI_WRAPPER_RE.exec(trimmed);
  if (!match) {
    throw new Error(`Invalid EPUB CFI wrapper: "${cfi}"`);
  }
  const inner = match[1] ?? "";
  if (!inner) {
    throw new Error("Empty EPUB CFI body");
  }

  const rangeParts = splitUnescaped(inner, ",");
  if (rangeParts.length === 1) {
    const parts = parseLocalPath(rangeParts[0] ?? "", false);
    if (parts.length === 0 || (parts[0]?.length ?? 0) === 0) {
      throw new Error(`EPUB CFI contains no steps: "${cfi}"`);
    }
    return { isRange: false, parts };
  }

  if (rangeParts.length === 3) {
    const parentRaw = rangeParts[0] ?? "";
    const startRaw = rangeParts[1] ?? "";
    const endRaw = rangeParts[2] ?? "";
    if (!parentRaw || !startRaw || !endRaw) {
      throw new Error(`Incomplete EPUB range CFI: "${cfi}"`);
    }
    return {
      isRange: true,
      parent: parseLocalPath(parentRaw, false),
      start: parseLocalPath(startRaw, true),
      end: parseLocalPath(endRaw, true),
    };
  }

  throw new Error(`EPUB CFI must contain 0 or 2 top-level commas: "${cfi}"`);
}

/** Safely parses an EPUB CFI string, returning `null` instead of throwing when malformed. */
export function tryParseCfi(cfi: string): ParsedCfi | null {
  try {
    return parseCfi(cfi);
  } catch {
    return null;
  }
}

function formatParams(step: CfiStep): string {
  const chunks: string[] = [];
  if (step.params) {
    for (const [key, vals] of Object.entries(step.params)) {
      if (vals.length === 0) continue;
      chunks.push(
        `;${escapeCfiAssertion(key)}=${vals.map(escapeCfiAssertion).join(",")}`,
      );
    }
  }
  if (step.side) {
    chunks.push(`;s=${step.side}`);
  }
  return chunks.join("");
}

function formatStep(step: CfiStep): string {
  let out = `/${step.index}`;
  const isTextStep = step.index % 2 === 1;
  const paramStr = formatParams(step);

  if (!isTextStep && (step.id || (paramStr && step.offset === undefined))) {
    const idPart = step.id ? escapeCfiAssertion(step.id) : "";
    out += `[${idPart}${step.offset === undefined ? paramStr : ""}]`;
  }

  if (step.offset !== undefined) {
    out += `:${step.offset}`;
  }
  if (step.temporal !== undefined) {
    out += `~${step.temporal}`;
  }
  if (step.spatial !== undefined) {
    out += `@${step.spatial[0]}:${step.spatial[1]}`;
  }

  if (isTextStep) {
    if (step.text || paramStr) {
      const before = step.text?.[0] ? escapeCfiAssertion(step.text[0]) : "";
      const after = step.text?.[1] ? escapeCfiAssertion(step.text[1]) : "";
      const textPart = step.text
        ? step.text[1] !== undefined
          ? `${before},${after}`
          : before
        : "";
      out += `[${textPart}${paramStr}]`;
    }
  } else if (step.offset !== undefined && paramStr) {
    out += `[${paramStr}]`;
  }

  return out;
}

function formatPath(path: CfiPath): string {
  return path.map((segment) => segment.map(formatStep).join("")).join("!");
}

/** Serializes a `ParsedCfi` back into a canonical `epubcfi(...)` string. */
export function toCfi(parsed: ParsedCfi): string {
  if (!parsed.isRange) {
    return `epubcfi(${formatPath(parsed.parts)})`;
  }
  return `epubcfi(${formatPath(parsed.parent)},${formatPath(parsed.start)},${formatPath(parsed.end)})`;
}

/** Joins a parent path and a relative range subpath across potential `!` indirections. */
export function joinCfiPaths(parent: CfiPath, relative: CfiPath): CfiPath {
  const result: CfiStep[][] = parent.map((seg) => [...seg]);
  if (relative.length === 0) {
    return result;
  }
  const firstRel = relative[0] ?? [];
  if (result.length === 0) {
    result.push([...firstRel]);
  } else if (firstRel.length > 0) {
    const tail = result[result.length - 1];
    if (tail) {
      tail.push(...firstRel);
    }
  }
  for (let i = 1; i < relative.length; i += 1) {
    result.push([...(relative[i] ?? [])]);
  }
  return result.filter((seg, idx) => seg.length > 0 || idx === 0);
}

/** Collapses a range CFI into a point CFI at its start (default) or end. */
export function collapseCfi(cfi: string | ParsedCfi, toEnd = false): CfiPath {
  const parsed = typeof cfi === "string" ? parseCfi(cfi) : cfi;
  if (!parsed.isRange) {
    return parsed.parts;
  }
  return joinCfiPaths(parsed.parent, toEnd ? parsed.end : parsed.start);
}

function compareSide(a: "a" | "b" | undefined, b: "a" | "b" | undefined): -1 | 0 | 1 {
  const rank = (s: "a" | "b" | undefined): number => (s === "b" ? -1 : s === "a" ? 1 : 0);
  const diff = rank(a) - rank(b);
  return diff < 0 ? -1 : diff > 0 ? 1 : 0;
}

function compareStep(a: CfiStep, b: CfiStep): -1 | 0 | 1 {
  if (a.index !== b.index) return a.index < b.index ? -1 : 1;
  const ao = a.offset ?? 0;
  const bo = b.offset ?? 0;
  if (ao !== bo) return ao < bo ? -1 : 1;
  const at = a.temporal ?? 0;
  const bt = b.temporal ?? 0;
  if (at !== bt) return at < bt ? -1 : 1;
  if (a.spatial || b.spatial) {
    const ay = a.spatial?.[1] ?? 0;
    const by = b.spatial?.[1] ?? 0;
    if (ay !== by) return ay < by ? -1 : 1;
    const ax = a.spatial?.[0] ?? 0;
    const bx = b.spatial?.[0] ?? 0;
    if (ax !== bx) return ax < bx ? -1 : 1;
  }
  return compareSide(a.side, b.side);
}

function comparePath(a: CfiPath, b: CfiPath): -1 | 0 | 1 {
  const maxIndir = Math.max(a.length, b.length);
  for (let p = 0; p < maxIndir; p += 1) {
    const segA = a[p];
    const segB = b[p];
    if (!segA) return -1;
    if (!segB) return 1;
    const maxSteps = Math.max(segA.length, segB.length);
    for (let s = 0; s < maxSteps; s += 1) {
      const stepA = segA[s];
      const stepB = segB[s];
      if (!stepA) return -1;
      if (!stepB) return 1;
      const cmp = compareStep(stepA, stepB);
      if (cmp !== 0) return cmp;
    }
  }
  return 0;
}

/**
 * Compares two EPUB CFIs in canonical document order (`-1`, `0`, or `1`).
 * Ranges compare by start position first, breaking ties by end position.
 */
export function compareCfi(a: string | ParsedCfi, b: string | ParsedCfi): -1 | 0 | 1 {
  const parsedA = typeof a === "string" ? parseCfi(a) : a;
  const parsedB = typeof b === "string" ? parseCfi(b) : b;
  const startCmp = comparePath(collapseCfi(parsedA, false), collapseCfi(parsedB, false));
  if (startCmp !== 0) return startCmp;
  return comparePath(collapseCfi(parsedA, true), collapseCfi(parsedB, true));
}

/**
 * Generates an EPUB CFI directly from 0-based spine (`chapter_index`), block (`block_index`),
 * and optional character start/end offsets.
 */
export function cfiFromSpineAndOffset(
  spineIndex: number,
  blockIndex: number,
  startOffset?: number,
  endOffset?: number,
  options?: CfiFromSpineOptions,
): string {
  const safeSpine = Math.max(0, Math.floor(Number.isFinite(spineIndex) ? spineIndex : 0));
  const safeBlock = Math.max(0, Math.floor(Number.isFinite(blockIndex) ? blockIndex : 0));
  const spineStepIndex = (safeSpine + 1) * 2;
  const blockStepIndex = (safeBlock + 1) * 2;
  const chapterId = options?.chapterId ?? `ch-${safeSpine}`;

  const spineStep: CfiStep = {
    index: spineStepIndex,
    id: chapterId,
    ...(options?.isNonlinear ? { params: { nonlinear: ["1"] } } : {}),
  };
  const baseParent: CfiPath = [
    [{ index: 6 }, spineStep],
    [{ index: 4 }, { index: blockStepIndex }],
  ];

  if (startOffset === undefined && endOffset === undefined) {
    return toCfi({ isRange: false, parts: baseParent });
  }

  const safeStart = Math.max(0, Math.floor(Number.isFinite(startOffset ?? 0) ? (startOffset ?? 0) : 0));
  if (endOffset !== undefined || options?.asRange) {
    const safeEnd = Math.max(
      safeStart,
      Math.floor(Number.isFinite(endOffset ?? safeStart) ? (endOffset ?? safeStart) : safeStart),
    );
    return toCfi({
      isRange: true,
      parent: baseParent,
      start: [[{ index: 1, offset: safeStart }]],
      end: [[{ index: 1, offset: safeEnd }]],
    });
  }

  return toCfi({
    isRange: false,
    parts: [
      baseParent[0] ?? [],
      [{ index: 4 }, { index: blockStepIndex }, { index: 1, offset: safeStart }],
    ],
  });
}

function isTextLikeNode(node: Node): node is Text | CDATASection {
  return node.nodeType === 3 || node.nodeType === 4;
}

function isElementNode(node: Node): node is Element {
  return node.nodeType === 1;
}

function getFilteredChildNodes(parent: Node, filter?: (node: Node) => boolean): Node[] {
  const out: Node[] = [];
  for (let child = parent.firstChild; child !== null; child = child.nextSibling) {
    if (filter && !filter(child)) continue;
    if (isElementNode(child) || isTextLikeNode(child)) {
      out.push(child);
    }
  }
  return out;
}

function getFilteredElementChildren(parent: Node, filter?: (node: Node) => boolean): Element[] {
  const out: Element[] = [];
  for (let child = parent.firstChild; child !== null; child = child.nextSibling) {
    if (filter && !filter(child)) continue;
    if (isElementNode(child)) {
      out.push(child);
    }
  }
  return out;
}

function findElementByIdWithin(root: Document | HTMLElement, id: string): Element | null {
  if ("getElementById" in root && typeof root.getElementById === "function") {
    return root.getElementById(id);
  }
  const owner = root.ownerDocument;
  if (owner) {
    const candidate = owner.getElementById(id);
    if (candidate && root.contains(candidate)) {
      return candidate;
    }
  }
  return null;
}

interface DomEndpoint {
  node: Node;
  offset: number;
}

function resolvePathToDomEndpoint(
  root: Document | HTMLElement,
  fullPath: CfiPath,
  options?: CfiDomOptions,
): DomEndpoint | null {
  const filter = options?.filter;
  const docSteps = fullPath[fullPath.length - 1];
  if (!docSteps || docSteps.length === 0) {
    return null;
  }

  let startIdx = 0;
  let current: Node;
  if (root.nodeType === 9) {
    const docEl = (root as Document).documentElement;
    if (!docEl) return null;
    current = docEl;
  } else {
    current = root;
    const tag = (root as HTMLElement).tagName.toUpperCase();
    // Skip virtual `<body>` step `/4` when resolving against an already-scoped body or chapter container.
    if (tag !== "HTML" && docSteps[0]?.index === 4 && docSteps.length >= 1) {
      startIdx = 1;
    }
  }

  for (let i = startIdx; i < docSteps.length; i += 1) {
    const step = docSteps[i];
    if (!step) break;

    if (step.index === 0) {
      return { node: current, offset: 0 };
    }

    if (step.index % 2 === 0) {
      // Even step: 1-based element child (`step.index / 2`)
      const targetPos = step.index / 2 - 1;
      const elements = getFilteredElementChildren(current, filter);
      let nextEl: Element | null = elements[targetPos] ?? null;

      // IDPF CFI 1.1 §3.1.2 ID assertion verification and repair
      if (step.id && (!nextEl || nextEl.id !== step.id)) {
        const byId = findElementByIdWithin(root, step.id);
        if (byId && (!filter || filter(byId))) {
          nextEl = byId;
        }
      }

      if (!nextEl) {
        // Fallback: check data-block-index attribute on scoped chapter containers
        if (i === startIdx && isElementNode(current)) {
          const byAttr = current.querySelector(`[data-block-index="${targetPos}"]`);
          if (byAttr && (!filter || filter(byAttr))) {
            nextEl = byAttr;
          }
        }
      }

      if (!nextEl) {
        return null;
      }
      current = nextEl;
    } else {
      // Odd step: interleaved virtual character data chunk (`(step.index - 1) / 2`)
      const targetChunk = (step.index - 1) / 2;
      const charOffset = step.offset ?? 0;
      const children = getFilteredChildNodes(current, filter);

      let chunkIdx = 0;
      const chunkTextNodes: Array<Text | CDATASection> = [];
      for (const child of children) {
        if (isElementNode(child)) {
          if (chunkIdx === targetChunk) break;
          chunkIdx += 1;
        } else if (isTextLikeNode(child)) {
          if (chunkIdx === targetChunk) {
            chunkTextNodes.push(child);
          }
        }
      }

      if (chunkTextNodes.length === 0) {
        // If text chunk is empty inside a block wrapper containing a `[data-lumi-source]` paragraph, dive in
        if (isElementNode(current)) {
          const sourceEl = current.querySelector('[data-lumi-source="true"]');
          if (sourceEl && (!filter || filter(sourceEl))) {
            const firstText = collectTextNodes(sourceEl, filter);
            if (firstText.length > 0) {
              return locateOffsetInTextNodes(firstText, charOffset);
            }
          }
          const descendantTexts = collectTextNodes(current, filter);
          if (descendantTexts.length > 0) {
            return locateOffsetInTextNodes(descendantTexts, charOffset);
          }
        }
        return { node: current, offset: 0 };
      }

      return locateOffsetInTextNodes(chunkTextNodes, charOffset);
    }
  }

  return { node: current, offset: 0 };
}

function collectTextNodes(root: Node, filter?: (node: Node) => boolean): Array<Text | CDATASection> {
  const result: Array<Text | CDATASection> = [];
  const walk = (node: Node): void => {
    for (let child = node.firstChild; child !== null; child = child.nextSibling) {
      if (filter && !filter(child)) continue;
      if (isTextLikeNode(child)) {
        result.push(child);
      } else if (isElementNode(child)) {
        walk(child);
      }
    }
  };
  walk(root);
  return result;
}

function locateOffsetInTextNodes(
  nodes: readonly (Text | CDATASection)[],
  targetOffset: number,
): DomEndpoint {
  let remaining = Math.max(0, targetOffset);
  for (let i = 0; i < nodes.length; i += 1) {
    const textNode = nodes[i];
    if (!textNode) continue;
    const len = textNode.data.length;
    if (remaining <= len || i === nodes.length - 1) {
      return { node: textNode, offset: Math.min(remaining, len) };
    }
    remaining -= len;
  }
  const fallback = nodes[0]!;
  return { node: fallback, offset: 0 };
}

/**
 * Resolves an EPUB CFI (point or range) to a live DOM `Range` within `root`.
 * Returns `null` if the target step cannot be resolved.
 */
export function resolveCfiToDomRange(
  root: Document | HTMLElement,
  cfi: string | ParsedCfi,
  options?: CfiDomOptions,
): Range | null {
  const parsed = typeof cfi === "string" ? tryParseCfi(cfi) : cfi;
  if (!parsed) return null;

  const ownerDoc = root.nodeType === 9 ? (root as Document) : root.ownerDocument;
  if (!ownerDoc) return null;

  const startPath = collapseCfi(parsed, false);
  const startEnd = resolvePathToDomEndpoint(root, startPath, options);
  if (!startEnd) return null;

  const range = ownerDoc.createRange();
  try {
    range.setStart(startEnd.node, startEnd.offset);
    if (parsed.isRange) {
      const endPath = collapseCfi(parsed, true);
      const endPoint = resolvePathToDomEndpoint(root, endPath, options);
      if (endPoint) {
        range.setEnd(endPoint.node, endPoint.offset);
      } else {
        range.collapse(true);
      }
    } else {
      range.collapse(true);
    }
  } catch {
    return null;
  }
  return range;
}

function domEndpointToSteps(
  root: Document | HTMLElement,
  container: Node,
  offset: number,
  filter?: (node: Node) => boolean,
): CfiStep[] | null {
  const stopNode: Node | null =
    root.nodeType === 9 ? (root as Document).documentElement : root;
  if (!stopNode) return null;
  if (container !== stopNode && !stopNode.contains(container)) {
    return null;
  }

  const steps: CfiStep[] = [];
  let cursor: Node = container;

  if (isTextLikeNode(container)) {
    const parent = container.parentNode;
    if (!parent) return null;
    const siblings = getFilteredChildNodes(parent, filter);
    let chunkIndex = 0;
    let charAccum = 0;
    let found = false;

    for (const sib of siblings) {
      if (sib === container) {
        charAccum += Math.max(0, Math.min(offset, container.data.length));
        found = true;
        break;
      }
      if (isElementNode(sib)) {
        chunkIndex += 1;
        charAccum = 0;
      } else if (isTextLikeNode(sib)) {
        charAccum += sib.data.length;
      }
    }
    if (!found) return null;
    steps.unshift({ index: chunkIndex * 2 + 1, offset: charAccum });
    cursor = parent;
  } else if (isElementNode(container) && offset > 0) {
    const childAt = container.childNodes[Math.min(offset, container.childNodes.length) - 1];
    if (childAt && (!filter || filter(childAt))) {
      if (isElementNode(childAt)) {
        cursor = childAt;
      } else if (isTextLikeNode(childAt)) {
        return domEndpointToSteps(root, childAt, childAt.data.length, filter);
      }
    }
  }

  while (cursor !== stopNode) {
    const parent = cursor.parentNode;
    if (!parent) return null;
    const elements = getFilteredElementChildren(parent, filter);
    const elIdx = elements.indexOf(cursor as Element);
    if (elIdx === -1) return null;
    const el = cursor as Element;
    const step: CfiStep = {
      index: (elIdx + 1) * 2,
      ...(el.id ? { id: el.id } : {}),
    };
    steps.unshift(step);
    cursor = parent;
  }

  if (root.nodeType !== 9 && (root as HTMLElement).tagName.toUpperCase() !== "HTML") {
    steps.unshift({ index: 4 });
  }

  return steps;
}

/**
 * Converts a DOM `Range` inside `root` into a canonical EPUB CFI string.
 * Returns `null` if the range falls outside `root`.
 */
export function domRangeToCfi(
  root: Document | HTMLElement,
  range: Range,
  options?: DomRangeToCfiOptions,
): string | null {
  const startSteps = domEndpointToSteps(
    root,
    range.startContainer,
    range.startOffset,
    options?.filter,
  );
  if (!startSteps) return null;

  const prefix: CfiPath = [];
  if (options?.spineIndex !== undefined) {
    const safeSpine = Math.max(0, Math.floor(options.spineIndex));
    prefix.push([
      { index: 6 },
      {
        index: (safeSpine + 1) * 2,
        id: options.chapterId ?? `ch-${safeSpine}`,
        ...(options.isNonlinear ? { params: { nonlinear: ["1"] } } : {}),
      },
    ]);
  }

  if (range.collapsed) {
    return toCfi({ isRange: false, parts: [...prefix, startSteps] });
  }

  const endSteps = domEndpointToSteps(
    root,
    range.endContainer,
    range.endOffset,
    options?.filter,
  );
  if (!endSteps) {
    return toCfi({ isRange: false, parts: [...prefix, startSteps] });
  }

  let commonLen = 0;
  const maxCommon = Math.min(startSteps.length, endSteps.length);
  while (commonLen < maxCommon) {
    const sa = startSteps[commonLen];
    const sb = endSteps[commonLen];
    if (!sa || !sb || sa.index !== sb.index || sa.offset !== sb.offset || sa.id !== sb.id) {
      break;
    }
    commonLen += 1;
  }

  if (commonLen === startSteps.length && commonLen === endSteps.length) {
    return toCfi({ isRange: false, parts: [...prefix, startSteps] });
  }

  // Keep character offset steps inside relative start/end rather than parent.
  if (commonLen > 0 && startSteps[commonLen - 1]?.offset !== undefined) {
    commonLen -= 1;
  }

  const parentDocSteps = startSteps.slice(0, commonLen);
  const relStart = startSteps.slice(commonLen);
  const relEnd = endSteps.slice(commonLen);

  if (parentDocSteps.length === 0 && prefix.length === 0) {
    return toCfi({ isRange: false, parts: [startSteps] });
  }

  const parentPath: CfiPath =
    parentDocSteps.length > 0 ? [...prefix, parentDocSteps] : [...prefix, []];

  return toCfi({
    isRange: true,
    parent: parentPath,
    start: [relStart],
    end: [relEnd],
  });
}
