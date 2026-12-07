import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type {
  BilingualDisplayMode,
  DictionaryEntry,
  DocumentCoordinates,
  DomainCommand,
  LumiTransport,
  TranslatedBlockItem,
  TranslationProviderConfig,
  TranslationProviderKind,
  VocabCard,
} from "@lumi/contracts";
import {
  Badge,
  BilingualBlockList,
  Button,
  InlineDictionaryPopover,
  StatusBanner,
  TextField,
  type AddVocabPayload,
  type DictionaryVocabAnchor,
} from "@lumi/ui";
import {
  resolveDomSelectionCoordinate,
  sliceCoordinateBlocks,
  type CoordinateBlock,
} from "../lib/foliate-bridge";

const LOCAL_PROVIDER_ID = "local_neural";
const INITIAL_TRANSLATE_BATCH = 16;
const MAX_TRANSLATE_BATCH = 64;

const MODE_OPTIONS: readonly { mode: BilingualDisplayMode; label: string }[] = [
  { mode: "original", label: "原文 (Original)" },
  { mode: "interlinear", label: "段落双语对照 (Interlinear)" },
  { mode: "side_by_side", label: "左右分栏双语 (Side-by-Side)" },
];

const TARGET_LANG_OPTIONS: readonly { value: string; label: string }[] = [
  { value: "zh-CN", label: "简体中文 (zh-CN)" },
  { value: "en", label: "English (en)" },
  { value: "ja", label: "日本語 (ja)" },
];

const BYOK_PROVIDER_KINDS: readonly {
  value: Exclude<TranslationProviderKind, "local_neural">;
  label: string;
}[] = [
  { value: "open_ai_compatible", label: "OpenAI 兼容接口" },
  { value: "deep_l", label: "DeepL" },
  { value: "anthropic", label: "Anthropic" },
  { value: "ollama", label: "Ollama（本地模型）" },
];

export interface BilingualReaderControlsProps {
  transport: LumiTransport;
  documentId: string;
  documentTitle: string;
  documentLanguage?: string | null;
  chapterIndex: number;
  plainText: string;
  coordinates: DocumentCoordinates | null | undefined;
  mode?: BilingualDisplayMode;
  onModeChange?: (mode: BilingualDisplayMode) => void;
  activeBlockIndex?: number | null;
  activeSentenceIndex?: number;
  onSelectBlock?: (blockIndex: number) => void;
  existingVocabCards?: readonly VocabCard[];
  /** Optional ref to the original article body so DOM selection coordinates resolve across all modes. */
  readerContainerRef?: React.RefObject<HTMLElement | null>;
  onVocabSaved?: (word: string) => void;
}

interface LookupState {
  query: string;
  entry: DictionaryEntry | null;
  suggestions: DictionaryEntry[];
  loading: boolean;
  error: string | null;
  anchor: DictionaryVocabAnchor;
}

interface PendingSelection {
  word: string;
  anchor: DictionaryVocabAnchor;
}

function errorText(err: unknown): string {
  if (err instanceof Error && err.message.trim()) return err.message;
  if (typeof err === "string" && err.trim()) return err;
  return "未知错误";
}

function cleanLookupToken(raw: string): string {
  return raw.trim().replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu, "");
}

function normalizeVocabLemma(raw: string): string {
  return cleanLookupToken(raw).toLowerCase();
}

function formatUuidBytes(bytes: Uint8Array): string {
  const hex = (idx: number): string => (bytes[idx] ?? 0).toString(16).padStart(2, "0");
  return [
    `${hex(0)}${hex(1)}${hex(2)}${hex(3)}`,
    `${hex(4)}${hex(5)}`,
    `${hex(6)}${hex(7)}`,
    `${hex(8)}${hex(9)}`,
    `${hex(10)}${hex(11)}${hex(12)}${hex(13)}${hex(14)}${hex(15)}`,
  ].join("-");
}

/**
 * Computes the deterministic `vc_<uuidv8>` card identifier matching
 * `lumi_core::vocab::deterministic_vocab_card_id`, falling back to `vc_<lemma>`
 * when Web Crypto SHA-256 is unavailable (e.g. non-secure origins or minimal jsdom).
 */
async function deterministicVocabCardId(normalizedLemma: string, lang: string): Promise<string> {
  const safeLang = lang.trim().toLowerCase() || "en";
  const safeLemma = normalizedLemma.trim().toLowerCase();
  const fallback = `vc_${safeLemma.replace(/\s+/g, "_")}`;
  try {
    if (
      typeof globalThis.crypto === "undefined" ||
      typeof globalThis.crypto.subtle?.digest !== "function"
    ) {
      return fallback;
    }
    const encoded = new TextEncoder().encode(`lumi:vocab:v1:${safeLang}:${safeLemma}`);
    const copy = new Uint8Array(encoded.byteLength);
    copy.set(encoded);
    const digest = await globalThis.crypto.subtle.digest("SHA-256", copy.buffer);
    const bytes = new Uint8Array(digest.slice(0, 16));
    bytes[6] = ((bytes[6] ?? 0) & 0x0f) | 0x80;
    bytes[8] = ((bytes[8] ?? 0) & 0x3f) | 0x80;
    return `vc_${formatUuidBytes(bytes)}`;
  } catch {
    return fallback;
  }
}

function extractContextSentence(blockText: string, needle: string): string {
  const trimmed = blockText.trim();
  if (!trimmed) return "";
  const sentences = trimmed
    .split(/(?<=[。！？!?;；]|\.(?=\s|$))/)
    .map((part) => part.trim())
    .filter(Boolean);
  if (sentences.length <= 1) return trimmed;
  const lowerNeedle = needle.trim().toLowerCase();
  if (!lowerNeedle) return sentences[0] ?? trimmed;
  return sentences.find((s) => s.toLowerCase().includes(lowerNeedle)) ?? sentences[0] ?? trimmed;
}

function findSentenceTextByCoordinate(
  blocks: readonly CoordinateBlock[],
  blockIndex: number,
  word: string,
  plainText: string,
): string {
  const block = blocks.find((b) => b.blockIndex === blockIndex) ?? blocks[0];
  if (block && block.text.trim().length > 0) {
    return extractContextSentence(block.text, word);
  }
  return extractContextSentence(plainText, word);
}

export function BilingualReaderControls({
  transport,
  documentId,
  documentTitle,
  documentLanguage = null,
  chapterIndex,
  plainText,
  coordinates,
  mode: controlledMode,
  onModeChange,
  activeBlockIndex = null,
  activeSentenceIndex = 0,
  onSelectBlock,
  existingVocabCards = [],
  readerContainerRef,
  onVocabSaved,
}: BilingualReaderControlsProps): React.ReactElement {
  const queryClient = useQueryClient();
  const [internalMode, setInternalMode] = useState<BilingualDisplayMode>("original");
  const mode = controlledMode !== undefined ? controlledMode : internalMode;
  const setMode = useCallback(
    (next: BilingualDisplayMode) => {
      if (controlledMode === undefined) {
        setInternalMode(next);
      }
      onModeChange?.(next);
    },
    [controlledMode, onModeChange],
  );

  const [targetLang, setTargetLang] = useState("zh-CN");
  const [providerId, setProviderId] = useState<string>(LOCAL_PROVIDER_ID);
  const [providerFormOpen, setProviderFormOpen] = useState(false);

  const [providerName, setProviderName] = useState("");
  const [providerKind, setProviderKind] =
    useState<Exclude<TranslationProviderKind, "local_neural">>("open_ai_compatible");
  const [providerEndpoint, setProviderEndpoint] = useState("");
  const [providerModel, setProviderModel] = useState("");
  const [providerApiKey, setProviderApiKey] = useState("");
  const [providerAllowPrivate, setProviderAllowPrivate] = useState(false);
  const [providerNotice, setProviderNotice] = useState<{
    tone: "success" | "warning" | "danger" | "info";
    message: string;
  } | null>(null);

  const [translationCache, setTranslationCache] = useState<
    Record<string, Record<number, TranslatedBlockItem>>
  >({});
  const translationCacheRef = useRef(translationCache);
  translationCacheRef.current = translationCache;
  const [loadingBlocks, setLoadingBlocks] = useState<Record<string, number[]>>({});
  const [translateError, setTranslateError] = useState<string | null>(null);
  const inFlightKeysRef = useRef<Set<string>>(new Set());
  const autoTranslatedKeysRef = useRef<Set<string>>(new Set());

  const [lookupInput, setLookupInput] = useState("");
  const [lookupState, setLookupState] = useState<LookupState | null>(null);
  const [pendingSelection, setPendingSelection] = useState<PendingSelection | null>(null);
  const [sessionSavedLemmas, setSessionSavedLemmas] = useState<Set<string>>(() => new Set());
  const [vocabFeedback, setVocabFeedback] = useState<{
    tone: "success" | "danger" | "warning";
    message: string;
  } | null>(null);
  const lookupRequestIdRef = useRef(0);

  const bilingualContainerRef = useRef<HTMLDivElement | null>(null);
  const loadMoreSentinelRef = useRef<HTMLDivElement | null>(null);

  const canListProviders = typeof transport.listTranslationProviders === "function";
  const canUpsertProvider = typeof transport.upsertTranslationProvider === "function";
  const canDeleteProvider = typeof transport.deleteTranslationProvider === "function";
  const canConfigureProviders = canUpsertProvider || canDeleteProvider;
  const canTranslate = typeof transport.translateBlocks === "function";
  const canLookup = typeof transport.lookupDictionary === "function";

  const providersQuery = useQuery({
    queryKey: ["translation-providers"],
    enabled: canListProviders && (mode !== "original" || providerFormOpen),
    queryFn: () => {
      if (typeof transport.listTranslationProviders !== "function") {
        return Promise.resolve([]);
      }
      return transport.listTranslationProviders();
    },
  });

  const providerOptions = useMemo(() => {
    const builtIn: TranslationProviderConfig = {
      id: LOCAL_PROVIDER_ID,
      name: "本地离线引擎 (local_neural)",
      kind: "local_neural",
      endpoint_url: null,
      model: null,
      allow_private_endpoint: false,
      enabled: true,
      has_secret: false,
      consecutive_failures: 0,
      backoff_until: null,
      last_error: null,
      updated_at: 0,
    };
    const remote = (providersQuery.data ?? []).filter((p) => p.id !== LOCAL_PROVIDER_ID);
    return [builtIn, ...remote];
  }, [providersQuery.data]);

  const byokProviders = useMemo(
    () => providerOptions.filter((p) => p.id !== LOCAL_PROVIDER_ID),
    [providerOptions],
  );

  const coordinateBlocks = useMemo(
    () => sliceCoordinateBlocks(plainText, coordinates),
    [plainText, coordinates],
  );

  const sourceBlocks = useMemo(
    () => coordinateBlocks.map((b) => ({ blockIndex: b.blockIndex, text: b.text })),
    [coordinateBlocks],
  );

  const cacheKey = `${documentId}:${chapterIndex}:${targetLang}:${providerId}`;
  const activeTranslations = translationCache[cacheKey] ?? {};
  const activeLoadingIndices = loadingBlocks[cacheKey] ?? [];

  const targetLangLabel = useMemo(
    () => TARGET_LANG_OPTIONS.find((opt) => opt.value === targetLang)?.label ?? targetLang,
    [targetLang],
  );

  const requestBlockBatch = useCallback(
    async (indices: readonly number[]) => {
      if (typeof transport.translateBlocks !== "function") {
        return;
      }
      const existing = translationCacheRef.current[cacheKey] ?? {};
      const deduped: number[] = [];
      const seen = new Set<number>();
      for (const rawIdx of indices) {
        if (deduped.length >= MAX_TRANSLATE_BATCH) break;
        if (!Number.isSafeInteger(rawIdx) || rawIdx < 0) continue;
        if (seen.has(rawIdx) || existing[rawIdx] !== undefined) continue;
        const flightKey = `${cacheKey}#${rawIdx}`;
        if (inFlightKeysRef.current.has(flightKey)) continue;
        seen.add(rawIdx);
        deduped.push(rawIdx);
      }
      if (deduped.length === 0) return;

      for (const idx of deduped) {
        inFlightKeysRef.current.add(`${cacheKey}#${idx}`);
      }
      setTranslateError(null);
      setLoadingBlocks((prev) => {
        const current = new Set(prev[cacheKey] ?? []);
        for (const idx of deduped) current.add(idx);
        return { ...prev, [cacheKey]: Array.from(current) };
      });

      try {
        const response = await transport.translateBlocks({
          document_id: documentId,
          chapter_index: chapterIndex,
          block_indices: deduped,
          target_lang: targetLang,
          provider_id: providerId || LOCAL_PROVIDER_ID,
        });
        setTranslationCache((prev) => {
          const prevBucket = prev[cacheKey] ?? {};
          const nextBucket: Record<number, TranslatedBlockItem> = { ...prevBucket };
          for (const item of response.items) {
            nextBucket[item.block_index] = item;
          }
          return { ...prev, [cacheKey]: nextBucket };
        });
      } catch (err) {
        setTranslateError(errorText(err));
      } finally {
        for (const idx of deduped) {
          inFlightKeysRef.current.delete(`${cacheKey}#${idx}`);
        }
        setLoadingBlocks((prev) => {
          const remaining = (prev[cacheKey] ?? []).filter((idx) => !seen.has(idx));
          return { ...prev, [cacheKey]: remaining };
        });
      }
    },
    [transport, cacheKey, documentId, chapterIndex, targetLang, providerId],
  );

  // Translate initial visible batch (0..min(16, blocks.length)) once per key when entering bilingual mode.
  useEffect(() => {
    if (mode === "original" || !canTranslate || coordinateBlocks.length === 0) return;
    const autoKey = `${cacheKey}:${coordinateBlocks.length}`;
    if (autoTranslatedKeysRef.current.has(autoKey)) return;
    autoTranslatedKeysRef.current.add(autoKey);
    const count = Math.min(INITIAL_TRANSLATE_BATCH, MAX_TRANSLATE_BATCH, coordinateBlocks.length);
    const initialIndices: number[] = [];
    for (let i = 0; i < count; i += 1) {
      const blk = coordinateBlocks[i];
      if (blk) initialIndices.push(blk.blockIndex);
    }
    void requestBlockBatch(initialIndices);
  }, [mode, canTranslate, cacheKey, coordinateBlocks, requestBlockBatch]);

  const untranslatedIndices = useMemo(() => {
    const loadingSet = new Set(activeLoadingIndices);
    const missing: number[] = [];
    for (const blk of coordinateBlocks) {
      if (activeTranslations[blk.blockIndex] === undefined && !loadingSet.has(blk.blockIndex)) {
        missing.push(blk.blockIndex);
      }
    }
    return missing;
  }, [coordinateBlocks, activeTranslations, activeLoadingIndices]);

  // Progressive on-scroll batch translation via IntersectionObserver (guarded for jsdom).
  useEffect(() => {
    if (mode === "original" || !canTranslate || untranslatedIndices.length === 0) return;
    if (typeof IntersectionObserver !== "function") return;
    const sentinel = loadMoreSentinelRef.current;
    if (!sentinel) return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          void requestBlockBatch(untranslatedIndices.slice(0, INITIAL_TRANSLATE_BATCH));
        }
      },
      { rootMargin: "200px 0px" },
    );
    observer.observe(sentinel);
    return () => observer.disconnect();
  }, [mode, canTranslate, untranslatedIndices, requestBlockBatch]);

  // Scroll focused block into view on context jump in bilingual mode.
  useEffect(() => {
    if (mode === "original" || activeBlockIndex === null) return;
    const container = bilingualContainerRef.current;
    if (!container) return;
    const targetEl = container.querySelector<HTMLElement>(`[data-block-index="${activeBlockIndex}"]`);
    if (targetEl && typeof targetEl.scrollIntoView === "function") {
      try {
        targetEl.scrollIntoView({ block: "center" });
      } catch {
        // Ignore in minimal DOM environments.
      }
    }
  }, [mode, activeBlockIndex, documentId, chapterIndex]);

  // Clear transient selection/lookup error when switching document or chapter.
  useEffect(() => {
    setPendingSelection(null);
    setTranslateError(null);
    setLookupState(null);
  }, [documentId, chapterIndex]);

  const resolveActiveSelection = useCallback((): PendingSelection | null => {
    if (typeof window === "undefined") return null;
    const selection = window.getSelection();
    if (!selection || selection.rangeCount === 0) return null;

    const containers: HTMLElement[] = [];
    if (mode !== "original" && bilingualContainerRef.current) {
      containers.push(bilingualContainerRef.current);
    }
    if (readerContainerRef?.current) {
      containers.push(readerContainerRef.current);
    }

    for (const container of containers) {
      const resolved = resolveDomSelectionCoordinate(
        container,
        selection,
        chapterIndex,
        plainText,
        coordinates,
      );
      if (!resolved) continue;
      const cleaned = cleanLookupToken(resolved.selectedText);
      if (!cleaned || cleaned.length > 60) continue;
      return {
        word: cleaned,
        anchor: {
          document_id: documentId,
          chapter_index: resolved.chapterIndex,
          block_index: resolved.blockIndex,
          sentence_index: resolved.sentenceIndex,
          context_sentence: findSentenceTextByCoordinate(
            coordinateBlocks,
            resolved.blockIndex,
            cleaned,
            plainText,
          ),
          source_title: documentTitle,
        },
      };
    }
    return null;
  }, [
    mode,
    readerContainerRef,
    chapterIndex,
    plainText,
    coordinates,
    documentId,
    coordinateBlocks,
    documentTitle,
  ]);

  const runDictionaryLookup = useCallback(
    async (rawQuery: string, anchor: DictionaryVocabAnchor): Promise<void> => {
      const query = cleanLookupToken(rawQuery) || rawQuery.trim();
      if (!query) return;
      setVocabFeedback(null);
      if (typeof transport.lookupDictionary !== "function") {
        setLookupState({
          query,
          entry: null,
          suggestions: [],
          loading: false,
          error: "当前环境未提供离线词典查词接口。",
          anchor,
        });
        return;
      }

      const reqId = lookupRequestIdRef.current + 1;
      lookupRequestIdRef.current = reqId;
      setLookupState({
        query,
        entry: null,
        suggestions: [],
        loading: true,
        error: null,
        anchor,
      });

      try {
        const res = await transport.lookupDictionary(query, 10);
        if (lookupRequestIdRef.current !== reqId) return;
        setLookupState({
          query: res.query || query,
          entry: res.exact,
          suggestions: res.suggestions,
          loading: false,
          error: null,
          anchor,
        });
      } catch (err) {
        if (lookupRequestIdRef.current !== reqId) return;
        setLookupState({
          query,
          entry: null,
          suggestions: [],
          loading: false,
          error: errorText(err),
          anchor,
        });
      }
    },
    [transport],
  );

  // Listen to mouseup & double-click inside external original HTML container for seamless word lookup.
  useEffect(() => {
    const el = readerContainerRef?.current;
    if (!el || mode !== "original") return;

    const handleMouseUp = (): void => {
      setPendingSelection(resolveActiveSelection());
    };
    const handleDoubleClick = (): void => {
      const resolved = resolveActiveSelection();
      if (!resolved) return;
      setPendingSelection(resolved);
      void runDictionaryLookup(resolved.word, resolved.anchor);
    };

    el.addEventListener("mouseup", handleMouseUp);
    el.addEventListener("dblclick", handleDoubleClick);
    return () => {
      el.removeEventListener("mouseup", handleMouseUp);
      el.removeEventListener("dblclick", handleDoubleClick);
    };
  }, [readerContainerRef, mode, resolveActiveSelection, runDictionaryLookup]);

  const handleQuickLookupSubmit = (event: React.FormEvent<HTMLFormElement>): void => {
    event.preventDefault();
    const trimmed = lookupInput.trim();
    if (!trimmed) {
      if (pendingSelection) {
        void runDictionaryLookup(pendingSelection.word, pendingSelection.anchor);
      }
      return;
    }

    const activeSel = resolveActiveSelection();
    if (
      activeSel &&
      normalizeVocabLemma(activeSel.word) === normalizeVocabLemma(trimmed)
    ) {
      void runDictionaryLookup(trimmed, activeSel.anchor);
      return;
    }

    const fallbackBlockIdx = activeBlockIndex ?? 0;
    const matchedBlock =
      coordinateBlocks.find((blk) => blk.text.toLowerCase().includes(trimmed.toLowerCase())) ??
      coordinateBlocks.find((blk) => blk.blockIndex === fallbackBlockIdx) ??
      coordinateBlocks[0];
    const resolvedBlockIdx = matchedBlock?.blockIndex ?? fallbackBlockIdx;
    const resolvedSentenceIdx =
      matchedBlock && matchedBlock.sentenceIndices.length > 0
        ? (matchedBlock.sentenceIndices[0] ?? activeSentenceIndex)
        : activeSentenceIndex;

    void runDictionaryLookup(trimmed, {
      document_id: documentId,
      chapter_index: chapterIndex,
      block_index: resolvedBlockIdx,
      sentence_index: resolvedSentenceIdx,
      context_sentence: findSentenceTextByCoordinate(
        coordinateBlocks,
        resolvedBlockIdx,
        trimmed,
        plainText,
      ),
      source_title: documentTitle,
    });
  };

  const savedLemmaSet = useMemo(() => {
    const set = new Set<string>(sessionSavedLemmas);
    for (const card of existingVocabCards) {
      const norm = card.normalized_lemma.trim().toLowerCase();
      if (norm) set.add(norm);
    }
    return set;
  }, [existingVocabCards, sessionSavedLemmas]);

  const addVocabMutation = useMutation({
    mutationFn: async (payload: AddVocabPayload): Promise<{ word: string; lemma: string }> => {
      const normalizedLemma =
        normalizeVocabLemma(payload.normalized_lemma || payload.word) ||
        payload.word.trim().toLowerCase();
      const id = await deterministicVocabCardId(normalizedLemma, documentLanguage ?? "en");
      const command: DomainCommand = {
        op: "upsert_vocab_card",
        id,
        word: payload.word.trim(),
        normalized_lemma: normalizedLemma,
        phonetic: payload.phonetic,
        definition: payload.definition,
        translation: payload.translation,
        document_id: payload.document_id,
        chapter_index: payload.chapter_index,
        block_index: payload.block_index,
        sentence_index: payload.sentence_index,
        context_sentence: payload.context_sentence,
        source_title: payload.source_title ?? documentTitle,
        fsrs: {
          stability: 0,
          difficulty: 5,
          elapsed_days: 0,
          scheduled_days: 0,
          reps: 0,
          lapses: 0,
          state: "new",
          due_at: Date.now(),
          last_reviewed_at: null,
        },
      };
      await transport.commitEvents([command]);
      return { word: payload.word.trim(), lemma: normalizedLemma };
    },
    onSuccess: ({ word, lemma }) => {
      setSessionSavedLemmas((prev) => {
        const next = new Set(prev);
        next.add(lemma);
        return next;
      });
      setVocabFeedback({ tone: "success", message: `已将“${word}”加入生词本` });
      void queryClient.invalidateQueries({ queryKey: ["vocab-cards"] });
      void queryClient.invalidateQueries({ queryKey: ["vocab-stats"] });
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
      onVocabSaved?.(word);
    },
    onError: (err) => {
      setVocabFeedback({ tone: "danger", message: errorText(err) });
    },
  });

  const upsertProviderMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.upsertTranslationProvider !== "function") {
        return Promise.reject(new Error("当前环境未提供翻译引擎配置接口"));
      }
      if (!providerName.trim()) {
        return Promise.reject(new Error("请填写翻译引擎名称"));
      }
      return transport.upsertTranslationProvider({
        id: null,
        name: providerName.trim(),
        kind: providerKind,
        endpoint_url: providerEndpoint.trim() || null,
        model: providerModel.trim() || null,
        api_key: providerApiKey.length > 0 ? providerApiKey : null,
        allow_private_endpoint: providerAllowPrivate,
        enabled: true,
      });
    },
    onSuccess: (created) => {
      setProviderName("");
      setProviderEndpoint("");
      setProviderModel("");
      setProviderApiKey("");
      setProviderAllowPrivate(false);
      setProviderId(created.id);
      setProviderNotice({ tone: "success", message: `已保存翻译引擎“${created.name}”` });
      void queryClient.invalidateQueries({ queryKey: ["translation-providers"] });
    },
    onError: (err) => {
      setProviderNotice({ tone: "danger", message: errorText(err) });
    },
  });

  const deleteProviderMutation = useMutation({
    mutationFn: (id: string) => {
      if (typeof transport.deleteTranslationProvider !== "function") {
        return Promise.reject(new Error("当前环境未提供删除翻译引擎接口"));
      }
      return transport.deleteTranslationProvider(id);
    },
    onSuccess: (_deleted, id) => {
      if (providerId === id) {
        setProviderId(LOCAL_PROVIDER_ID);
      }
      setProviderNotice({ tone: "info", message: "已删除自定义翻译引擎" });
      void queryClient.invalidateQueries({ queryKey: ["translation-providers"] });
    },
    onError: (err) => {
      setProviderNotice({ tone: "danger", message: errorText(err) });
    },
  });

  const activeLookupLemma = lookupState
    ? normalizeVocabLemma(lookupState.entry?.lemma || lookupState.entry?.word || lookupState.query)
    : "";
  const isLookupAlreadySaved = Boolean(activeLookupLemma && savedLemmaSet.has(activeLookupLemma));

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 12, marginBottom: 16 }}>
      <section
        aria-label="双语阅读与查词控制栏"
        style={{
          display: "flex",
          flexDirection: "column",
          gap: 10,
          padding: "10px 12px",
          borderRadius: "var(--lumi-radius-md)",
          border: "1px solid var(--lumi-border)",
          background: "var(--lumi-bg-surface)",
        }}
      >
        <div
          style={{
            display: "flex",
            flexWrap: "wrap",
            alignItems: "center",
            gap: 6,
          }}
        >
          <div
            role="group"
            aria-label="双语显示模式"
            style={{ display: "flex", flexWrap: "wrap", gap: 6 }}
          >
            {MODE_OPTIONS.map((opt) => (
              <Button
                key={opt.mode}
                size="sm"
                variant={mode === opt.mode ? "primary" : "secondary"}
                aria-pressed={mode === opt.mode}
                onClick={() => setMode(opt.mode)}
              >
                {opt.label}
              </Button>
            ))}
          </div>

          <label style={inlineSelectLabelStyle}>
            <span style={{ fontSize: 12, color: "var(--lumi-fg-secondary)" }}>目标语言</span>
            <select
              aria-label="翻译目标语言"
              value={targetLang}
              onChange={(event) => setTargetLang(event.target.value)}
              className="lumi-focusable"
              style={selectStyle}
            >
              {TARGET_LANG_OPTIONS.map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </select>
          </label>

          <label style={inlineSelectLabelStyle}>
            <span style={{ fontSize: 12, color: "var(--lumi-fg-secondary)" }}>翻译引擎</span>
            <select
              aria-label="翻译引擎选择"
              value={providerId}
              onChange={(event) => setProviderId(event.target.value)}
              className="lumi-focusable"
              style={selectStyle}
            >
              {providerOptions.map((prov) => (
                <option key={prov.id} value={prov.id}>
                  {prov.id === LOCAL_PROVIDER_ID
                    ? "本地离线 (local_neural)"
                    : `${prov.name} (${prov.kind})`}
                </option>
              ))}
            </select>
          </label>

          {canConfigureProviders ? (
            <Button
              size="sm"
              variant={providerFormOpen ? "primary" : "ghost"}
              aria-expanded={providerFormOpen}
              onClick={() => setProviderFormOpen((prev) => !prev)}
            >
              配置翻译引擎
            </Button>
          ) : null}
        </div>

        <form
          onSubmit={handleQuickLookupSubmit}
          style={{
            display: "flex",
            flexWrap: "wrap",
            alignItems: "center",
            gap: 8,
            paddingTop: 8,
            borderTop: "1px solid var(--lumi-border)",
          }}
        >
          <input
            type="text"
            aria-label="查词输入"
            value={lookupInput}
            onChange={(event) => setLookupInput(event.target.value)}
            placeholder="输入单词或双击正文查词…"
            className="lumi-focusable"
            style={{
              flex: "1 1 180px",
              minHeight: 36,
              padding: "6px 10px",
              borderRadius: "var(--lumi-radius-md)",
              border: "1px solid var(--lumi-border)",
              background: "var(--lumi-bg-canvas)",
              color: "var(--lumi-fg-primary)",
              fontSize: 13,
            }}
          />
          <Button
            type="submit"
            size="sm"
            disabled={!lookupInput.trim() && !pendingSelection}
          >
            查词
          </Button>
          {pendingSelection ? (
            <Button
              size="sm"
              variant="primary"
              onClick={() => {
                void runDictionaryLookup(pendingSelection.word, pendingSelection.anchor);
              }}
            >
              查所选词：{pendingSelection.word.slice(0, 18)}
            </Button>
          ) : null}
          {!canLookup ? (
            <span style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>离线词典未挂载</span>
          ) : null}
        </form>

        {providerFormOpen && canConfigureProviders ? (
          <div
            aria-label="翻译引擎配置表单"
            style={{
              borderTop: "1px solid var(--lumi-border)",
              paddingTop: 10,
              display: "flex",
              flexDirection: "column",
              gap: 10,
            }}
          >
            {byokProviders.length > 0 ? (
              <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                <div style={{ fontSize: 12, fontWeight: 600, color: "var(--lumi-fg-secondary)" }}>
                  已配置的自定义引擎 ({byokProviders.length})
                </div>
                {byokProviders.map((prov) => (
                  <div
                    key={prov.id}
                    style={{
                      display: "flex",
                      alignItems: "center",
                      justifyContent: "space-between",
                      flexWrap: "wrap",
                      gap: 8,
                      padding: "6px 10px",
                      borderRadius: "var(--lumi-radius-sm)",
                      border: "1px solid var(--lumi-border)",
                      background: "var(--lumi-bg-subtle)",
                      fontSize: 12,
                    }}
                  >
                    <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                      <strong>{prov.name}</strong>
                      <Badge tone="neutral">{prov.kind}</Badge>
                      {prov.model ? (
                        <span style={{ color: "var(--lumi-fg-muted)" }}>{prov.model}</span>
                      ) : null}
                      {prov.has_secret ? <Badge tone="success">已存密钥</Badge> : null}
                    </div>
                    {canDeleteProvider ? (
                      <Button
                        size="sm"
                        variant="danger"
                        disabled={deleteProviderMutation.isPending}
                        onClick={() => deleteProviderMutation.mutate(prov.id)}
                      >
                        删除
                      </Button>
                    ) : null}
                  </div>
                ))}
              </div>
            ) : null}

            {canUpsertProvider ? (
              <div
                style={{
                  display: "grid",
                  gridTemplateColumns: "repeat(auto-fit, minmax(160px, 1fr))",
                  gap: 8,
                }}
              >
                <TextField
                  label="引擎名称"
                  value={providerName}
                  onChange={(event) => setProviderName(event.target.value)}
                  placeholder="例如：DeepSeek / Ollama"
                />
                <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                  <label
                    style={{ fontSize: 13, fontWeight: 600, color: "var(--lumi-fg-secondary)" }}
                  >
                    引擎类型
                    <select
                      aria-label="翻译引擎类型"
                      value={providerKind}
                      onChange={(event) =>
                        setProviderKind(
                          event.target.value as Exclude<TranslationProviderKind, "local_neural">,
                        )
                      }
                      className="lumi-focusable"
                      style={{ ...selectStyle, width: "100%", minHeight: 44, marginTop: 6 }}
                    >
                      {BYOK_PROVIDER_KINDS.map((kind) => (
                        <option key={kind.value} value={kind.value}>
                          {kind.label}
                        </option>
                      ))}
                    </select>
                  </label>
                </div>
                <TextField
                  label="接口地址（可选）"
                  value={providerEndpoint}
                  onChange={(event) => setProviderEndpoint(event.target.value)}
                  placeholder="https://api.openai.com/v1"
                />
                <TextField
                  label="模型名称（可选）"
                  value={providerModel}
                  onChange={(event) => setProviderModel(event.target.value)}
                  placeholder="gpt-4o-mini / qwen2.5"
                />
                <TextField
                  label="API Key（可选）"
                  type="password"
                  value={providerApiKey}
                  onChange={(event) => setProviderApiKey(event.target.value)}
                  placeholder="sk-..."
                  autoComplete="new-password"
                />
              </div>
            ) : null}

            {canUpsertProvider ? (
              <div
                style={{
                  display: "flex",
                  flexWrap: "wrap",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 8,
                }}
              >
                <label style={{ display: "flex", alignItems: "center", gap: 6, fontSize: 12 }}>
                  <input
                    type="checkbox"
                    checked={providerAllowPrivate}
                    onChange={(event) => setProviderAllowPrivate(event.target.checked)}
                  />
                  允许私有/本地地址（如 Ollama）
                </label>
                <Button
                  size="sm"
                  variant="primary"
                  disabled={upsertProviderMutation.isPending || !providerName.trim()}
                  onClick={() => upsertProviderMutation.mutate()}
                >
                  {upsertProviderMutation.isPending ? "保存中…" : "保存翻译引擎"}
                </Button>
              </div>
            ) : null}

            {providerNotice ? (
              <StatusBanner
                tone={providerNotice.tone}
                message={providerNotice.message}
                onDismiss={() => setProviderNotice(null)}
              />
            ) : null}
          </div>
        ) : null}
      </section>

      {vocabFeedback ? (
        <StatusBanner
          tone={vocabFeedback.tone}
          message={vocabFeedback.message}
          onDismiss={() => setVocabFeedback(null)}
        />
      ) : null}

      {lookupState ? (
        <InlineDictionaryPopover
          open={true}
          query={lookupState.query}
          entry={lookupState.entry}
          suggestions={lookupState.suggestions}
          loading={lookupState.loading}
          error={lookupState.error}
          alreadySaved={isLookupAlreadySaved}
          saving={addVocabMutation.isPending}
          anchor={lookupState.anchor}
          onSelectSuggestion={(selectedEntry) => {
            setLookupState((prev) =>
              prev
                ? {
                    ...prev,
                    query: selectedEntry.word,
                    entry: selectedEntry,
                    error: null,
                  }
                : null,
            );
          }}
          onAddVocab={(payload) => {
            if (addVocabMutation.isPending) return;
            addVocabMutation.mutate(payload);
          }}
          onClose={() => setLookupState(null)}
        />
      ) : null}

      {mode !== "original" ? (
        <div
          ref={bilingualContainerRef}
          onMouseUp={() => setPendingSelection(resolveActiveSelection())}
          style={{ display: "flex", flexDirection: "column", gap: 12 }}
        >
          {!canTranslate ? (
            <StatusBanner
              tone="warning"
              message="当前环境未提供段落翻译接口，仅展示原文坐标段落。"
            />
          ) : null}

          {translateError ? (
            <StatusBanner
              tone="danger"
              message={`段落翻译失败：${translateError}`}
              onDismiss={() => setTranslateError(null)}
            />
          ) : null}

          {sourceBlocks.length === 0 ? (
            <div style={{ fontSize: 14, color: "var(--lumi-fg-muted)" }}>
              当前章节暂无可翻译的纯文本段落。
            </div>
          ) : (
            <>
              <BilingualBlockList
                blocks={sourceBlocks}
                mode={mode}
                translations={activeTranslations}
                loadingBlockIndices={activeLoadingIndices}
                activeBlockIndex={activeBlockIndex}
                onSelectBlock={onSelectBlock}
                onRequestTranslateBlock={
                  canTranslate
                    ? (blockIdx) => {
                        void requestBlockBatch([blockIdx]);
                      }
                    : undefined
                }
                onDoubleClickWord={({ word, blockIndex, contextSentence }) => {
                  const sel = resolveActiveSelection();
                  const blk = coordinateBlocks.find((b) => b.blockIndex === blockIndex);
                  const anchor: DictionaryVocabAnchor = sel
                    ? { ...sel.anchor, context_sentence: contextSentence || sel.anchor.context_sentence }
                    : {
                        document_id: documentId,
                        chapter_index: chapterIndex,
                        block_index: blockIndex,
                        sentence_index: blk?.sentenceIndices[0] ?? 0,
                        context_sentence: contextSentence,
                        source_title: documentTitle,
                      };
                  void runDictionaryLookup(word, anchor);
                }}
                targetLangLabel={targetLangLabel}
              />

              {canTranslate && untranslatedIndices.length > 0 ? (
                <div
                  ref={loadMoreSentinelRef}
                  style={{
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "center",
                    gap: 10,
                    paddingTop: 8,
                  }}
                >
                  <Button
                    size="sm"
                    disabled={activeLoadingIndices.length > 0}
                    onClick={() => {
                      void requestBlockBatch(untranslatedIndices.slice(0, INITIAL_TRANSLATE_BATCH));
                    }}
                  >
                    {activeLoadingIndices.length > 0
                      ? "正在翻译…"
                      : `翻译后续段落（剩余 ${untranslatedIndices.length} 段）`}
                  </Button>
                </div>
              ) : null}
            </>
          )}
        </div>
      ) : null}
    </div>
  );
}

const inlineSelectLabelStyle: React.CSSProperties = {
  display: "inline-flex",
  alignItems: "center",
  gap: 6,
};

const selectStyle: React.CSSProperties = {
  minHeight: 36,
  padding: "4px 8px",
  borderRadius: "var(--lumi-radius-md)",
  border: "1px solid var(--lumi-border)",
  background: "var(--lumi-bg-canvas)",
  color: "var(--lumi-fg-primary)",
  fontSize: 12,
};
