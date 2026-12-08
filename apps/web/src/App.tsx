import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type {
  BilingualDisplayMode,
  BootstrapStatus,
  CitationAnchor,
  DocumentChapterView,
  DocumentCoordinates,
  DocumentView,
  LibraryDocumentMeta,
  LumiTransport,
  MediaAttachment,
  OpmlExportResponse,
  OpmlImportResponse,
  ReadingCursor,
  RefreshSourcesRequest,
  StreamCursor,
  RefreshSourcesResponse,
  Source,
  SourceRefreshOutcome,
  SyncStatusSnapshot,
} from "@lumi/contracts";
import {
  Badge,
  Button,
  ChapterTocList,
  CleanMediaPlayerBar,
  IconButton,
  ModalDialog,
  StatusBanner,
  TextField,
  isSafeMediaHttpUrl,
} from "@lumi/ui";
import { lumiCoordinateToCfi, shouldPersistReadingProgress } from "./lib/foliate-bridge";
import { resolveBlockIndexForSentence, sanitizeArticleHtml, sliceCoordinateSentences } from "./lib/sanitize";
import { useUiStore, type StreamFilter, type ThemeScheme } from "./store/ui-store";
import { isTauriRuntime } from "./transport";
import { BilingualReaderControls } from "./views/BilingualReaderControls";
import { BookshelfModal } from "./views/BookshelfModal";
import { DiscoveryCaptureModal, type AddSourceTab } from "./views/DiscoveryCaptureModal";
import { E2eeVaultModal } from "./views/E2eeVaultModal";
import { FilterRulesModal } from "./views/FilterRulesModal";
import { KnowledgeSynthesisModal } from "./views/KnowledgeSynthesisModal";
import { MultiModalStreamPane, ReaderMediaActions } from "./views/MultiModalStreamPane";
import { PluginSandboxModal } from "./views/PluginSandboxModal";
import { ReadingAgentDrawer } from "./views/ReadingAgentDrawer";
import { VocabDeckModal, type VocabJumpTarget } from "./views/VocabDeckModal";
import {
  STREAM_PAGE_LIMIT,
  dedupeStreamRows,
  documentHasReadableBody,
  mediaProgressCursor,
  preferReadableDocument,
  resolveStreamViewMode,
  rowFromDocument,
  rowFromStreamItem,
  toStreamFilterKind,
  type StreamRow,
} from "./views/stream-model";

export interface AppProps {
  transport: LumiTransport;
}

type NoticeTone = "success" | "warning" | "danger" | "info";

interface PageNotice {
  tone: NoticeTone;
  message: string;
}

export function App({ transport }: AppProps): React.ReactElement {
  const queryClient = useQueryClient();
  const bootstrapQuery = useQuery({
    queryKey: ["bootstrap"],
    queryFn: () => transport.bootstrap(),
  });

  if (bootstrapQuery.isLoading) {
    return (
      <div style={centeredScreenStyle} role="status">
        正在连接 LumiRSS 内核…
      </div>
    );
  }

  if (bootstrapQuery.isError || !bootstrapQuery.data) {
    return (
      <div style={centeredScreenStyle} role="alert">
        <p style={{ margin: "0 0 12px", color: "var(--lumi-danger)", fontWeight: 600 }}>
          无法加载系统状态：
          {bootstrapQuery.error instanceof Error ? bootstrapQuery.error.message : "未知错误"}
        </p>
        <Button variant="primary" onClick={() => void bootstrapQuery.refetch()}>
          重试连接
        </Button>
      </div>
    );
  }

  const boot = bootstrapQuery.data;
  if (boot.habitat === "server" && !boot.current_user) {
    return (
      <AuthGate
        boot={boot}
        transport={transport}
        onAuthed={() => void queryClient.invalidateQueries()}
      />
    );
  }

  return <WorkspaceShell boot={boot} transport={transport} />;
}

function AuthGate({
  boot,
  transport,
  onAuthed,
}: {
  boot: BootstrapStatus;
  transport: LumiTransport;
  onAuthed: () => void;
}): React.ReactElement {
  const [mode, setMode] = useState<"login" | "activate" | "register">(
    boot.needs_setup ? "login" : "login",
  );
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [inviteCode, setInviteCode] = useState("");

  const authMutation = useMutation({
    mutationFn: async () => {
      if (boot.needs_setup) {
        return transport.setupInitialAdmin({ username, password });
      }
      if (mode === "activate") {
        return transport.activateInvite({
          invite_code: inviteCode,
          username,
          password,
        });
      }
      if (mode === "register") {
        return transport.registerPublic({ username, password });
      }
      return transport.login({ username, password });
    },
    onSuccess: () => {
      onAuthed();
    },
  });

  return (
    <div style={centeredScreenStyle}>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          authMutation.mutate();
        }}
        style={{
          width: "min(420px, calc(100vw - 32px))",
          background: "var(--lumi-bg-surface)",
          border: "1px solid var(--lumi-border)",
          borderRadius: "var(--lumi-radius-lg)",
          padding: 24,
          display: "flex",
          flexDirection: "column",
          gap: 14,
        }}
      >
        <div>
          <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)", fontWeight: 600 }}>
            LumiRSS v{boot.version} · lumid 自托管中枢
          </div>
          <h1 style={{ fontSize: 20, margin: "4px 0 0" }}>
            {boot.needs_setup
              ? "首次启动 · 创建管理员账号"
              : mode === "activate"
                ? "使用邀请码激活账号"
                : mode === "register"
                  ? "注册成员账号"
                  : "登录你的独立书库"}
          </h1>
        </div>

        {!boot.needs_setup ? (
          <div style={{ display: "flex", gap: 8 }}>
            <Button
              size="sm"
              variant={mode === "login" ? "primary" : "secondary"}
              onClick={() => setMode("login")}
            >
              账号登录
            </Button>
            <Button
              size="sm"
              variant={mode === "activate" ? "primary" : "secondary"}
              onClick={() => setMode("activate")}
            >
              邀请码激活
            </Button>
            {boot.allow_public_registration ? (
              <Button
                size="sm"
                variant={mode === "register" ? "primary" : "secondary"}
                onClick={() => setMode("register")}
              >
                公开注册
              </Button>
            ) : null}
          </div>
        ) : null}

        {!boot.needs_setup && mode === "activate" ? (
          <TextField
            label="一次性邀请码"
            value={inviteCode}
            onChange={(e) => setInviteCode(e.target.value)}
            placeholder="lumi_inv_..."
            required
          />
        ) : null}

        <TextField
          label="用户名"
          value={username}
          onChange={(e) => setUsername(e.target.value)}
          placeholder="3–32 位字母/数字/下划线"
          autoComplete="username"
          required
        />

        <TextField
          label="密码"
          type="password"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          placeholder="至少 8 位字符"
          autoComplete={boot.needs_setup || mode !== "login" ? "new-password" : "current-password"}
          required
        />

        {authMutation.isError ? (
          <div role="alert" style={{ fontSize: 13, color: "var(--lumi-danger)" }}>
            {authMutation.error instanceof Error ? authMutation.error.message : "认证失败"}
          </div>
        ) : null}

        <Button type="submit" variant="primary" disabled={authMutation.isPending}>
          {authMutation.isPending
            ? "正在提交…"
            : boot.needs_setup
              ? "初始化实例并进入"
              : mode === "activate"
                ? "激活并进入"
                : "进入工作台"}
        </Button>
      </form>
    </div>
  );
}

function WorkspaceShell({
  boot,
  transport,
}: {
  boot: BootstrapStatus;
  transport: LumiTransport;
}): React.ReactElement {
  const queryClient = useQueryClient();
  const {
    filter,
    selectedSubscriptionId,
    selectedDocId,
    sentenceFocusMode,
    activeSentenceIndex,
    theme,
    einkMode,
    sortMode,
    collapseStories,
    viewModeFilter,
    activeMedia,
    setFilter,
    setSelectedSubscriptionId,
    selectDocument,
    setSentenceFocusMode,
    setActiveSentenceIndex,
    setTheme,
    setEinkMode,
    setSortMode,
    setCollapseStories,
    setViewModeFilter,
    setActiveMedia,
  } = useUiStore();

  const [searchOpen, setSearchOpen] = useState(false);
  const [searchInput, setSearchInput] = useState("");
  const [addOpen, setAddOpen] = useState(false);
  const [addTab, setAddTab] = useState<AddSourceTab>("direct");
  const [addSession, setAddSession] = useState(0);
  const [filterRulesOpen, setFilterRulesOpen] = useState(false);
  const [adminOpen, setAdminOpen] = useState(false);
  const [opmlOpen, setOpmlOpen] = useState(false);
  const [syncSettingsOpen, setSyncSettingsOpen] = useState(false);
  const [bookshelfOpen, setBookshelfOpen] = useState(false);
  const [vocabOpen, setVocabOpen] = useState(false);
  const [e2eeOpen, setE2eeOpen] = useState(false);
  const [agentDrawerOpen, setAgentDrawerOpen] = useState(false);
  const [synthesisOpen, setSynthesisOpen] = useState(false);
  const [pluginsOpen, setPluginsOpen] = useState(false);
  const [activeChapterIndex, setActiveChapterIndex] = useState(0);
  const [focusedBlockIndex, setFocusedBlockIndex] = useState<number | null>(null);
  const [jumpIndicator, setJumpIndicator] = useState<VocabJumpTarget | null>(null);
  const [tocOpen, setTocOpen] = useState(false);
  const [footnotePreviewChapterIndex, setFootnotePreviewChapterIndex] = useState<number | null>(null);
  const [bilingualMode, setBilingualMode] = useState<BilingualDisplayMode>("original");
  const [missingBlobHashes, setMissingBlobHashes] = useState<Set<string>>(() => new Set());
  const [downloadingBlob, setDownloadingBlob] = useState(false);
  const [noteDraft, setNoteDraft] = useState("");
  const [pageNotice, setPageNotice] = useState<PageNotice | null>(null);
  const [refreshAction, setRefreshAction] = useState<"current" | "all" | null>(null);

  const showRemoteSync = boot.habitat === "desktop_local" || transport.kind === "tauri";
  const canStream = typeof transport.queryDocumentStream === "function";
  const canVocabStats = typeof transport.getVocabStats === "function";
  const canLoadChapter = typeof transport.getDocumentChapter === "function";
  const canFetchBlob = typeof transport.fetchBlobBytes === "function";
  const readerBodyRef = useRef<HTMLDivElement | null>(null);
  const pendingJumpRef = useRef<VocabJumpTarget | null>(null);
  const prevActiveDocIdRef = useRef<string | null>(null);
  const activeMediaRef = useRef(activeMedia);
  if (activeMedia) {
    activeMediaRef.current = activeMedia;
  }

  const openAdd = (tab: AddSourceTab): void => {
    setAddTab(tab);
    setAddSession((current) => current + 1);
    setAddOpen(true);
  };

  const workspaceQuery = useQuery({
    queryKey: ["workspace"],
    queryFn: () => transport.getWorkspace(),
  });

  const searchQuery = useQuery({
    queryKey: ["search", searchInput],
    queryFn: () => transport.search(searchInput),
    enabled: searchOpen && searchInput.trim().length > 0,
  });

  const syncStatusQuery = useQuery({
    queryKey: ["sync-status"],
    queryFn: () => transport.getSyncStatus(),
    refetchInterval: 10_000,
    enabled: showRemoteSync,
  });

  const vocabStatsQuery = useQuery({
    queryKey: ["vocab-stats"],
    queryFn: () => {
      if (typeof transport.getVocabStats !== "function") {
        return Promise.reject(new Error("getVocabStats unavailable"));
      }
      return transport.getVocabStats();
    },
    enabled: canVocabStats,
  });

  const streamQuery = useInfiniteQuery({
    queryKey: ["document-stream", selectedSubscriptionId, filter, sortMode, collapseStories, viewModeFilter],
    initialPageParam: null as StreamCursor | null,
    queryFn: ({ pageParam }) => {
      if (typeof transport.queryDocumentStream !== "function") {
        return Promise.reject(new Error("queryDocumentStream unavailable"));
      }
      return transport.queryDocumentStream({
        source_id: null,
        subscription_id: selectedSubscriptionId,
        folder: null,
        view_mode: viewModeFilter,
        filter: toStreamFilterKind(filter),
        sort_mode: sortMode,
        collapse_stories: collapseStories,
        limit: STREAM_PAGE_LIMIT,
        cursor: pageParam,
      });
    },
    getNextPageParam: (lastPage) => lastPage.next_cursor ?? undefined,
    enabled: canStream,
  });

  const commitMutation = useMutation({
    mutationFn: (commands: Parameters<typeof transport.commitEvents>[0]) =>
      transport.commitEvents(commands),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
      void queryClient.invalidateQueries({ queryKey: ["document-stream"] });
      void queryClient.invalidateQueries({ queryKey: ["document"] });
      void queryClient.invalidateQueries({ queryKey: ["filter-rules"] });
      void queryClient.invalidateQueries({ queryKey: ["vocab-cards"] });
      void queryClient.invalidateQueries({ queryKey: ["vocab-stats"] });
    },
  });

  const logoutMutation = useMutation({
    mutationFn: () => transport.logout(),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ["bootstrap"] });
    },
  });

  const refreshMutation = useMutation({
    mutationFn: (req: RefreshSourcesRequest) => transport.refreshSources(req),
    onSuccess: (res) => {
      setPageNotice(describeRefresh(res));
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
      void queryClient.invalidateQueries({ queryKey: ["document-stream"] });
    },
    onError: (err) => {
      setPageNotice({ tone: "danger", message: errorText(err) });
    },
  });

  const extractMutation = useMutation({
    mutationFn: (documentId: string) => transport.extractDocument(documentId),
    onSuccess: (doc) => {
      setPageNotice({
        tone: "success",
        message: `已提取《${doc.title}》的 Readability 全文`,
      });
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
    },
    onError: (err) => {
      setPageNotice({ tone: "danger", message: errorText(err) });
    },
  });

  const triggerSyncMutation = useMutation({
    mutationFn: () => transport.triggerSync(),
    onSuccess: (snap) => {
      queryClient.setQueryData(["sync-status"], snap);
      setPageNotice({
        tone: snap.last_error ? "warning" : "success",
        message: snap.last_error
          ? `同步结束：${snap.last_error}`
          : `同步完成，远端序号 #${snap.last_pulled_remote_seq}`,
      });
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
      void queryClient.invalidateQueries({ queryKey: ["sync-status"] });
    },
    onError: (err) => {
      setPageNotice({ tone: "danger", message: errorText(err) });
    },
  });

  useEffect(() => {
    if (!showRemoteSync || !isTauriRuntime()) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void import("@tauri-apps/api/event")
      .then(({ listen }) =>
        listen("lumi://workspace-updated", () => {
          void queryClient.invalidateQueries({ queryKey: ["workspace"] });
          void queryClient.invalidateQueries({ queryKey: ["sync-status"] });
        }),
      )
      .then((stop) => {
        if (disposed) {
          stop();
        } else {
          unlisten = stop;
        }
      })
      .catch(() => undefined);
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [queryClient, showRemoteSync]);

  const snapshot = workspaceQuery.data;

  const filteredDocs = useMemo(() => {
    if (!snapshot) return [];
    const subSourceId = selectedSubscriptionId
      ? snapshot.subscriptions.find((s) => s.id === selectedSubscriptionId)?.source_id ?? null
      : null;

    return snapshot.documents.filter((doc) => {
      if (subSourceId && doc.source_id !== subSourceId) return false;
      if (filter === "unread") return !doc.state.is_read;
      if (filter === "starred") return doc.state.is_starred;
      if (filter === "later") return doc.state.read_later_at !== null;
      if (filter === "library") return doc.kind === "library_item";
      return true;
    });
  }, [snapshot, selectedSubscriptionId, filter]);

  const streamRows = useMemo(() => {
    if (canStream) {
      const pages = streamQuery.data?.pages ?? [];
      const rows: StreamRow[] = [];
      for (const page of pages) {
        for (const item of page.items) {
          rows.push(rowFromStreamItem(item));
        }
      }
      return dedupeStreamRows(rows);
    }
    return filteredDocs.map((doc) =>
      rowFromDocument(
        doc,
        snapshot?.sources.find((source) => source.id === doc.source_id)?.title ?? null,
      ),
    );
  }, [canStream, streamQuery.data, filteredDocs, snapshot]);

  const legacyActiveDoc: DocumentView | null = useMemo(() => {
    if (!snapshot) return null;
    if (selectedDocId) {
      return snapshot.documents.find((doc) => doc.id === selectedDocId) ?? null;
    }
    return filteredDocs[0] ?? null;
  }, [snapshot, selectedDocId, filteredDocs]);

  const streamFocusId = canStream ? (selectedDocId ?? streamRows[0]?.id ?? null) : null;
  const snapshotFocusDoc =
    snapshot && streamFocusId
      ? (snapshot.documents.find((doc) => doc.id === streamFocusId) ?? null)
      : null;
  const shouldLoadDocument = Boolean(
    canStream &&
      streamFocusId &&
      typeof transport.getDocument === "function" &&
      !documentHasReadableBody(snapshotFocusDoc),
  );

  const fullDocQuery = useQuery({
    queryKey: ["document", streamFocusId],
    enabled: shouldLoadDocument,
    queryFn: () => {
      if (!streamFocusId || typeof transport.getDocument !== "function") return Promise.resolve(null);
      return transport.getDocument(streamFocusId);
    },
  });

  const activeDoc: DocumentView | null = canStream
    ? preferReadableDocument(snapshotFocusDoc, fullDocQuery.data ?? null)
    : legacyActiveDoc;

  const activeLibraryMeta: LibraryDocumentMeta | null = useMemo(() => {
    if (!activeDoc) return null;
    if (activeDoc.library_meta) return activeDoc.library_meta;
    return snapshot?.library_metas?.find((meta) => meta.document_id === activeDoc.id) ?? null;
  }, [activeDoc, snapshot]);

  const activeChapters = useMemo(() => activeDoc?.chapters ?? [], [activeDoc]);
  const isMultiChapterDoc = Boolean(activeLibraryMeta) || activeChapters.length > 1;

  const linearChapterIndices = useMemo(() => {
    if (activeChapters.length > 0) {
      const linear = activeChapters
        .filter((ch) => !ch.is_nonlinear)
        .map((ch) => ch.chapter_index)
        .sort((a, b) => a - b);
      if (linear.length > 0) return linear;
    }
    if (activeLibraryMeta && activeLibraryMeta.linear_chapters > 0) {
      return Array.from({ length: activeLibraryMeta.linear_chapters }, (_, idx) => idx);
    }
    return [0];
  }, [activeChapters, activeLibraryMeta]);

  const markBlobMissing = useCallback((sha256: string) => {
    setMissingBlobHashes((prev) => {
      if (prev.has(sha256)) return prev;
      const next = new Set(prev);
      next.add(sha256);
      return next;
    });
  }, []);

  const clearBlobMissing = useCallback((sha256: string) => {
    setMissingBlobHashes((prev) => {
      if (!prev.has(sha256)) return prev;
      const next = new Set(prev);
      next.delete(sha256);
      return next;
    });
  }, []);

  // Initialize chapter selection when switching documents (NEVER mutates is_read or ReadingCursor).
  useEffect(() => {
    const nextDocId = activeDoc?.id ?? null;
    if (nextDocId === prevActiveDocIdRef.current) return;
    prevActiveDocIdRef.current = nextDocId;
    setFootnotePreviewChapterIndex(null);
    setTocOpen(false);
    setJumpIndicator(null);

    if (!activeDoc) {
      setActiveChapterIndex(0);
      setFocusedBlockIndex(null);
      return;
    }

    const pending = pendingJumpRef.current;
    if (pending && pending.document_id === activeDoc.id) {
      pendingJumpRef.current = null;
      const targetSummary = activeDoc.chapters?.find(
        (ch) => ch.chapter_index === pending.chapter_index,
      );
      if (targetSummary && !shouldPersistReadingProgress(targetSummary.is_nonlinear)) {
        const firstLinear =
          activeDoc.chapters?.find((ch) => !ch.is_nonlinear)?.chapter_index ?? 0;
        setActiveChapterIndex(firstLinear);
        setFootnotePreviewChapterIndex(pending.chapter_index);
      } else {
        setActiveChapterIndex(pending.chapter_index);
      }
      setFocusedBlockIndex(pending.block_index);
      setActiveSentenceIndex(pending.sentence_index);
      setJumpIndicator(pending);
      return;
    }

    const savedChapter = activeDoc.state.cursor?.chapter_index ?? 0;
    const savedSummary = activeDoc.chapters?.find((ch) => ch.chapter_index === savedChapter);
    const safeChapter =
      savedSummary && !shouldPersistReadingProgress(savedSummary.is_nonlinear)
        ? (activeDoc.chapters?.find((ch) => !ch.is_nonlinear)?.chapter_index ?? 0)
        : Math.max(0, savedChapter);
    setActiveChapterIndex(safeChapter);
    setFocusedBlockIndex(activeDoc.state.cursor?.block_index ?? null);
  }, [activeDoc, setActiveSentenceIndex]);

  const chapterQuery = useQuery({
    queryKey: ["document-chapter", activeDoc?.id ?? null, activeChapterIndex],
    enabled: Boolean(activeDoc && activeChapterIndex > 0 && canLoadChapter),
    queryFn: () => {
      if (!activeDoc || typeof transport.getDocumentChapter !== "function") {
        return Promise.resolve(null);
      }
      return transport.getDocumentChapter(activeDoc.id, activeChapterIndex);
    },
  });

  const footnoteQuery = useQuery({
    queryKey: ["document-chapter", activeDoc?.id ?? null, footnotePreviewChapterIndex],
    enabled: Boolean(activeDoc && footnotePreviewChapterIndex !== null && canLoadChapter),
    queryFn: () => {
      if (
        !activeDoc ||
        footnotePreviewChapterIndex === null ||
        typeof transport.getDocumentChapter !== "function"
      ) {
        return Promise.resolve(null);
      }
      return transport.getDocumentChapter(activeDoc.id, footnotePreviewChapterIndex);
    },
  });

  useEffect(() => {
    const sha = activeLibraryMeta?.blob_sha256;
    if (!sha) return;
    if (
      (chapterQuery.isError && isBlobMissingError(chapterQuery.error)) ||
      (footnoteQuery.isError && isBlobMissingError(footnoteQuery.error))
    ) {
      markBlobMissing(sha);
    }
  }, [
    activeLibraryMeta,
    chapterQuery.isError,
    chapterQuery.error,
    footnoteQuery.isError,
    footnoteQuery.error,
    markBlobMissing,
  ]);

  const activeChapterSummary = useMemo(
    () => activeChapters.find((ch) => ch.chapter_index === activeChapterIndex) ?? null,
    [activeChapters, activeChapterIndex],
  );

  const displayedChapterTitle =
    activeChapterIndex > 0 && chapterQuery.data
      ? chapterQuery.data.title
      : activeChapterSummary?.title ?? null;

  const displayedContentHtml = useMemo(() => {
    if (!activeDoc) return "";
    if (activeChapterIndex === 0) return activeDoc.content_html;
    return chapterQuery.data?.content_html ?? "";
  }, [activeDoc, activeChapterIndex, chapterQuery.data]);

  const displayedPlainText = useMemo(() => {
    if (!activeDoc) return "";
    if (activeChapterIndex === 0) return activeDoc.plain_text;
    return chapterQuery.data?.plain_text ?? "";
  }, [activeDoc, activeChapterIndex, chapterQuery.data]);

  const displayedCoordinates: DocumentCoordinates | null = useMemo(() => {
    if (!activeDoc) return null;
    if (activeChapterIndex === 0) return activeDoc.coordinates;
    return chapterQuery.data?.coordinates ?? null;
  }, [activeDoc, activeChapterIndex, chapterQuery.data]);

  const displayedIsNonlinear =
    (activeChapterIndex > 0 ? chapterQuery.data?.is_nonlinear : undefined) ??
    activeChapterSummary?.is_nonlinear ??
    false;

  const docAnnotations = useMemo(() => {
    if (!snapshot || !activeDoc) return [];
    return snapshot.annotations.filter((a) => a.document_id === activeDoc.id);
  }, [snapshot, activeDoc]);

  const sentences = useMemo(() => {
    if (!activeDoc) return [];
    return sliceCoordinateSentences(displayedPlainText, displayedCoordinates?.sentence_offsets);
  }, [activeDoc, displayedPlainText, displayedCoordinates]);

  const sanitizedBody = useMemo(() => {
    if (!activeDoc) return "";
    return sanitizeArticleHtml(displayedContentHtml);
  }, [activeDoc, displayedContentHtml]);

  const sanitizedFootnoteBody = useMemo(() => {
    if (footnotePreviewChapterIndex === null) return "";
    if (footnoteQuery.data?.content_html) {
      return sanitizeArticleHtml(footnoteQuery.data.content_html);
    }
    if (footnotePreviewChapterIndex === 0 && activeDoc?.content_html) {
      return sanitizeArticleHtml(activeDoc.content_html);
    }
    return "";
  }, [footnotePreviewChapterIndex, footnoteQuery.data, activeDoc]);

  const currentCfi = useMemo(() => {
    if (!activeDoc || !isMultiChapterDoc) return null;
    return lumiCoordinateToCfi(
      activeChapterIndex,
      focusedBlockIndex ?? 0,
      activeSentenceIndex,
      displayedCoordinates,
      displayedIsNonlinear,
    );
  }, [
    activeDoc,
    isMultiChapterDoc,
    activeChapterIndex,
    focusedBlockIndex,
    activeSentenceIndex,
    displayedCoordinates,
    displayedIsNonlinear,
  ]);

  const activeRevisionRef = useRef<{ docId: string | null; revisionId: string | null }>({
    docId: null,
    revisionId: null,
  });
  activeRevisionRef.current = {
    docId: activeDoc?.id ?? null,
    revisionId: activeLibraryMeta?.revision_id ?? null,
  };

  const commitDocumentEvents = commitMutation.mutate;
  const saveMediaProgress = useCallback(
    (positionMs: number, durationMs: number) => {
      const media = activeMediaRef.current;
      if (!media) return;
      const revisionId =
        activeRevisionRef.current.docId === media.documentId
          ? activeRevisionRef.current.revisionId
          : null;
      commitDocumentEvents([
        {
          op: "set_document_state",
          document_id: media.documentId,
          is_read: null,
          is_starred: null,
          read_later: null,
          progress_observed_at: Date.now(),
          cursor: {
            ...mediaProgressCursor(positionMs, durationMs),
            revision_id: revisionId,
          },
        },
      ]);
    },
    [commitDocumentEvents],
  );

  const refreshReadingSurfaces = useCallback(() => {
    void queryClient.invalidateQueries({ queryKey: ["workspace"] });
    void queryClient.invalidateQueries({ queryKey: ["document-stream"] });
    void queryClient.invalidateQueries({ queryKey: ["document"] });
    void queryClient.invalidateQueries({ queryKey: ["document-chapter"] });
    void queryClient.invalidateQueries({ queryKey: ["filter-rules"] });
    void queryClient.invalidateQueries({ queryKey: ["vocab-cards"] });
    void queryClient.invalidateQueries({ queryKey: ["vocab-stats"] });
    void queryClient.invalidateQueries({ queryKey: ["knowledge-graph"] });
  }, [queryClient]);

  if (workspaceQuery.isLoading) {
    return (
      <div style={centeredScreenStyle} role="status">
        正在水合本地事件投影…
      </div>
    );
  }

  if (workspaceQuery.isError || !snapshot) {
    return (
      <div style={centeredScreenStyle} role="alert">
        <p style={{ color: "var(--lumi-danger)", marginBottom: 12 }}>
          读取工作台失败：
          {workspaceQuery.error instanceof Error ? workspaceQuery.error.message : "错误"}
        </p>
        <Button variant="primary" onClick={() => void workspaceQuery.refetch()}>
          重新加载
        </Button>
      </div>
    );
  }

  const unreadCount = snapshot.documents.filter((d) => !d.state.is_read).length;
  const fallbackDueVocabCount = (snapshot.vocab_cards ?? []).filter(
    (card) => card.fsrs.due_at <= Date.now(),
  ).length;
  const dueVocabCount = vocabStatsQuery.data?.due_now ?? fallbackDueVocabCount;
  const selectedSubscription = selectedSubscriptionId
    ? snapshot.subscriptions.find((sub) => sub.id === selectedSubscriptionId) ?? null
    : null;
  const selectedSourceId = selectedSubscription?.source_id ?? null;
  const resolvedViewMode = resolveStreamViewMode(viewModeFilter, selectedSubscription?.view_mode);
  const syncStatus = syncStatusQuery.data;
  const streamLoading = canStream && streamQuery.isLoading;
  const streamErrorMessage = canStream && streamQuery.isError ? errorText(streamQuery.error) : null;
  const hasMore = canStream && streamQuery.hasNextPage === true;
  const loadingMore = canStream && streamQuery.isFetchingNextPage;

  const activeBlobSha = activeLibraryMeta?.blob_sha256 ?? null;
  const activeBlobMissing = Boolean(
    (activeBlobSha && missingBlobHashes.has(activeBlobSha)) ||
      (chapterQuery.isError && isBlobMissingError(chapterQuery.error)),
  );
  const activeLinearPosition = linearChapterIndices.indexOf(activeChapterIndex);
  const prevLinearChapter =
    activeLinearPosition > 0 ? (linearChapterIndices[activeLinearPosition - 1] ?? null) : null;
  const nextLinearChapter =
    activeLinearPosition >= 0 && activeLinearPosition < linearChapterIndices.length - 1
      ? (linearChapterIndices[activeLinearPosition + 1] ?? null)
      : null;

  const handleSelectChapter = (targetChapterIndex: number, blockIndex?: number | null): void => {
    const summary = activeChapters.find((ch) => ch.chapter_index === targetChapterIndex);
    const inferredNonlinear =
      summary !== undefined
        ? summary.is_nonlinear === true
        : activeLibraryMeta !== null &&
          activeLibraryMeta.total_chapters > activeLibraryMeta.linear_chapters &&
          targetChapterIndex >= activeLibraryMeta.linear_chapters;

    if (!shouldPersistReadingProgress(inferredNonlinear)) {
      setFootnotePreviewChapterIndex(targetChapterIndex);
      return;
    }

    setFootnotePreviewChapterIndex(null);
    setJumpIndicator(null);
    setActiveChapterIndex(targetChapterIndex);
    const nextBlock = blockIndex ?? 0;
    const targetCoordinates =
      targetChapterIndex === 0
        ? (activeDoc?.coordinates ?? null)
        : targetChapterIndex === activeChapterIndex
          ? displayedCoordinates
          : (queryClient.getQueryData<DocumentChapterView | null>([
              "document-chapter",
              activeDoc?.id ?? null,
              targetChapterIndex,
            ])?.coordinates ?? null);
    const nextSentence = resolveFirstSentenceForBlock(targetCoordinates, nextBlock);
    setFocusedBlockIndex(nextBlock);
    setActiveSentenceIndex(nextSentence);

    if (!activeDoc) return;
    const knownLinear =
      summary !== undefined
        ? !summary.is_nonlinear
        : activeLibraryMeta !== null && targetChapterIndex < activeLibraryMeta.linear_chapters;
    if (knownLinear && shouldPersistReadingProgress(inferredNonlinear)) {
      commitMutation.mutate([
        {
          op: "set_document_state",
          document_id: activeDoc.id,
          is_read: null,
          is_starred: null,
          read_later: null,
          progress_observed_at: Date.now(),
          cursor: {
            chapter_index: targetChapterIndex,
            block_index: nextBlock,
            sentence_index: nextSentence,
            scroll_ratio: 0,
            media_position_ms: null,
            revision_id: activeLibraryMeta?.revision_id ?? null,
          },
        },
      ]);
    }
  };

  const handleArticleBodyClick = (event: React.MouseEvent<HTMLDivElement>): void => {
    const target = event.target instanceof Element ? event.target : null;
    const chapterLink = target?.closest("a[data-lumi-chapter]");
    if (!chapterLink) return;
    const rawChapter = chapterLink.getAttribute("data-lumi-chapter");
    if (rawChapter === null) return;
    const parsedChapter = Number.parseInt(rawChapter, 10);
    if (!Number.isSafeInteger(parsedChapter) || parsedChapter < 0) return;
    event.preventDefault();
    handleSelectChapter(parsedChapter, null);
  };

  const handleDownloadActiveBlob = async (): Promise<void> => {
    if (!activeDoc || !activeLibraryMeta?.blob_sha256 || typeof transport.fetchBlobBytes !== "function") {
      return;
    }
    const sha = activeLibraryMeta.blob_sha256;
    setDownloadingBlob(true);
    try {
      const bytes = await transport.fetchBlobBytes(sha);
      clearBlobMissing(sha);
      const safeTitle = (activeDoc.title.trim() || activeDoc.id).replace(/[\\/:*?"<>|]+/g, "_");
      downloadBinaryBlob(
        `${safeTitle}.${extensionForLibraryFormat(activeLibraryMeta.format)}`,
        activeLibraryMeta.blob_mime ?? "application/octet-stream",
        bytes,
      );
    } catch (err) {
      if (isBlobMissingError(err)) {
        markBlobMissing(sha);
      } else {
        setPageNotice({ tone: "danger", message: errorText(err) });
      }
    } finally {
      setDownloadingBlob(false);
    }
  };

  const handleJumpToVocabContext = (target: VocabJumpTarget): void => {
    if (activeDoc && activeDoc.id === target.document_id) {
      const targetSummary = activeChapters.find(
        (ch) => ch.chapter_index === target.chapter_index,
      );
      if (targetSummary && !shouldPersistReadingProgress(targetSummary.is_nonlinear)) {
        setFootnotePreviewChapterIndex(target.chapter_index);
      } else {
        setFootnotePreviewChapterIndex(null);
        setActiveChapterIndex(target.chapter_index);
      }
      setFocusedBlockIndex(target.block_index);
      setActiveSentenceIndex(target.sentence_index);
      setJumpIndicator(target);
      return;
    }
    pendingJumpRef.current = target;
    selectDocument(target.document_id);
  };

  const handleJumpToCitation = (anchor: CitationAnchor): void => {
    handleJumpToVocabContext({
      document_id: anchor.document_id,
      chapter_index: anchor.chapter_index,
      block_index: anchor.block_index,
      sentence_index: anchor.sentence_index,
    });
  };

  const startRefresh = (action: "current" | "all") => {
    if (refreshMutation.isPending) return;
    setRefreshAction(action);
    const sourceIds = action === "current" && selectedSourceId ? [selectedSourceId] : null;
    refreshMutation.mutate(
      { source_ids: sourceIds, force: false },
      { onSettled: () => setRefreshAction(null) },
    );
  };

  const moveSentence = (doc: DocumentView, nextIndex: number) => {
    const anchor = sentenceAnchor(
      displayedCoordinates,
      activeChapterIndex,
      nextIndex,
      sentences.length,
      activeLibraryMeta?.revision_id ?? null,
    );
    setActiveSentenceIndex(nextIndex);
    setFocusedBlockIndex(anchor.blockIndex);
    if (!shouldPersistReadingProgress(displayedIsNonlinear)) {
      return;
    }
    commitMutation.mutate([
      {
        op: "set_document_state",
        document_id: doc.id,
        is_read: null,
        is_starred: null,
        read_later: null,
        progress_observed_at: Date.now(),
        cursor: anchor.cursor,
      },
    ]);
  };

  const startMedia = (
    documentId: string,
    documentTitle: string,
    sourceTitle: string | null,
    attachment: MediaAttachment,
    initialPositionMs: number,
  ): void => {
    selectDocument(documentId);
    setActiveMedia({
      documentId,
      documentTitle,
      sourceTitle,
      attachment,
      initialPositionMs,
    });
  };

  return (
    <div
      style={{
        display: "flex",
        flexDirection: "column",
        height: "100vh",
        minHeight: 0,
        background: "var(--lumi-bg-canvas)",
      }}
    >
    <div className="lumi-shell" style={{ flex: "1 1 auto", minHeight: 0, height: "auto" }}>
      <aside
        aria-label="订阅导航栏"
        style={{
          background: "var(--lumi-bg-subtle)",
          borderRight: "1px solid var(--lumi-border)",
          padding: 14,
          display: "flex",
          flexDirection: "column",
          gap: 14,
          overflowY: "auto",
        }}
      >
        <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between" }}>
          <div>
            <div style={{ fontWeight: 700, fontSize: 15 }}>LumiRSS</div>
            <div style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>
              {boot.habitat === "desktop_local"
                ? "本地离线内核"
                : `${boot.current_user?.username ?? ""} · seq #${snapshot.head_seq}`}
            </div>
          </div>
          <div style={{ display: "flex", gap: 4 }}>
            <IconButton label="全局全文搜索" onClick={() => setSearchOpen(true)}>
              ⌕
            </IconButton>
            <IconButton label="新增订阅源" onClick={() => openAdd("direct")}>
              ＋
            </IconButton>
          </div>
        </div>

        <nav aria-label="阅读筛选" style={{ display: "flex", flexDirection: "column", gap: 4 }}>
          {(
            [
              ["all", `全部条目 (${snapshot.documents.length})`],
              ["unread", `未读筛选 (${unreadCount})`],
              ["starred", "星标珍藏"],
              ["later", "稍后精读"],
              ["library", "升格书架"],
            ] as const satisfies readonly [StreamFilter, string][]
          ).map(([key, text]) => (
            <Button
              key={key}
              size="sm"
              variant={filter === key && !selectedSubscriptionId ? "primary" : "ghost"}
              style={{ justifyContent: "flex-start" }}
              onClick={() => {
                setSelectedSubscriptionId(null);
                setFilter(key);
              }}
            >
              {text}
            </Button>
          ))}
        </nav>

        <div style={{ borderTop: "1px solid var(--lumi-border)", paddingTop: 10 }}>
          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 8,
              marginBottom: 6,
            }}
          >
            <div style={{ fontSize: 11, fontWeight: 700, color: "var(--lumi-fg-muted)" }}>
              订阅关系 ({snapshot.subscriptions.length})
            </div>
          </div>
          <Button size="sm" style={{ width: "100%", marginBottom: 8 }} onClick={() => setOpmlOpen(true)}>
            OPML 导入/导出
          </Button>
          <Button size="sm" style={{ width: "100%", marginBottom: 8 }} onClick={() => openAdd("discover")}>
            智能发现 / 网页抓取
          </Button>
          <Button size="sm" style={{ width: "100%", marginBottom: 8 }} onClick={() => setFilterRulesOpen(true)}>
            过滤规则
          </Button>
          <Button size="sm" style={{ width: "100%", marginBottom: 8 }} onClick={() => setBookshelfOpen(true)}>
            书架导入 / 邮箱
          </Button>
          <Button
            size="sm"
            style={{
              width: "100%",
              marginBottom: 8,
              justifyContent: dueVocabCount > 0 ? "space-between" : "center",
            }}
            onClick={() => setVocabOpen(true)}
          >
            <span>生词本复习</span>
            {dueVocabCount > 0 ? <Badge tone="accent">{dueVocabCount}</Badge> : null}
          </Button>
          <Button size="sm" style={{ width: "100%", marginBottom: 8 }} onClick={() => setE2eeOpen(true)}>
            E2EE 加密同步
          </Button>
          <Button size="sm" style={{ width: "100%", marginBottom: 8 }} onClick={() => setSynthesisOpen(true)}>
            知识图谱与简报
          </Button>
          <Button size="sm" style={{ width: "100%", marginBottom: 8 }} onClick={() => setPluginsOpen(true)}>
            插件沙箱
          </Button>
          {snapshot.subscriptions.length === 0 ? (
            <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>暂无订阅源</div>
          ) : (
            <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
              {snapshot.subscriptions.map((sub) => {
                const src = snapshot.sources.find((s) => s.id === sub.source_id);
                const label = sub.title_override ?? src?.title ?? sub.source_id;
                return (
                  <Button
                    key={sub.id}
                    size="sm"
                    variant={selectedSubscriptionId === sub.id ? "primary" : "ghost"}
                    style={{ justifyContent: "space-between", gap: 6 }}
                    onClick={() => setSelectedSubscriptionId(sub.id)}
                  >
                    <span style={{ overflow: "hidden", textOverflow: "ellipsis" }}>{label}</span>
                    <span style={{ display: "inline-flex", alignItems: "center", gap: 6, flexShrink: 0 }}>
                      {src ? <SourceStatusBadge source={src} /> : null}
                      <span style={{ fontSize: 11, opacity: 0.75 }}>{sub.view_mode}</span>
                    </span>
                  </Button>
                );
              })}
            </div>
          )}
        </div>

        <div
          style={{
            marginTop: "auto",
            borderTop: "1px solid var(--lumi-border)",
            paddingTop: 10,
            display: "flex",
            flexDirection: "column",
            gap: 8,
          }}
        >
          <div style={{ display: "flex", gap: 4, flexWrap: "wrap" }}>
            {(
              [
                ["stone-light", "冷石"],
                ["paper-ink", "墨问"],
                ["stone-dark", "夜读"],
              ] as const satisfies readonly [ThemeScheme, string][]
            ).map(([scheme, title]) => (
              <Button
                key={scheme}
                size="sm"
                variant={theme === scheme ? "primary" : "secondary"}
                onClick={() => setTheme(scheme)}
              >
                {title}
              </Button>
            ))}
            <Button
              size="sm"
              variant={einkMode ? "primary" : "secondary"}
              onClick={() => setEinkMode(!einkMode)}
            >
              墨水屏
            </Button>
          </div>

          {boot.habitat === "server" && boot.current_user?.role === "admin" ? (
            <Button size="sm" onClick={() => setAdminOpen(true)}>
              实例与邀请管理
            </Button>
          ) : null}

          {boot.habitat === "server" ? (
            <Button size="sm" variant="ghost" onClick={() => logoutMutation.mutate()}>
              退出登录
            </Button>
          ) : null}

          {showRemoteSync ? (
            <div
              aria-label="远端同步状态"
              style={{
                border: "1px solid var(--lumi-border)",
                borderRadius: "var(--lumi-radius-md)",
                padding: 10,
                display: "flex",
                flexDirection: "column",
                gap: 8,
                background: "var(--lumi-bg-surface)",
              }}
            >
              <div style={{ fontSize: 12, fontWeight: 700 }}>远端同步</div>
              {syncStatusQuery.isLoading ? (
                <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>正在读取同步状态…</div>
              ) : null}
              {syncStatusQuery.isError ? (
                <StatusBanner tone="danger" message={errorText(syncStatusQuery.error)} />
              ) : null}
              {syncStatus ? (
                <Badge tone={syncBadgeTone(syncStatus)} title={syncStatus.last_error ?? undefined}>
                  {syncStateLabel(syncStatus)}
                </Badge>
              ) : null}
              {syncStatus?.last_error ? (
                <div style={{ fontSize: 11, color: "var(--lumi-danger)", lineHeight: 1.4 }}>
                  {syncStatus.last_error}
                </div>
              ) : null}
              <Button
                size="sm"
                variant="primary"
                disabled={!syncStatus?.enabled || triggerSyncMutation.isPending}
                onClick={() => {
                  if (!syncStatus?.enabled || triggerSyncMutation.isPending) return;
                  triggerSyncMutation.mutate();
                }}
              >
                立即同步
              </Button>
              <Button size="sm" onClick={() => setSyncSettingsOpen(true)}>
                远端同步设置
              </Button>
            </div>
          ) : null}
        </div>
      </aside>

      <MultiModalStreamPane
        rows={streamRows}
        activeId={activeDoc?.id ?? streamFocusId}
        viewMode={resolvedViewMode}
        sortMode={sortMode}
        collapseStories={collapseStories}
        hasMore={hasMore}
        loading={streamLoading}
        loadingMore={loadingMore}
        refreshPending={refreshMutation.isPending}
        refreshAction={refreshAction}
        showRefreshAll={selectedSourceId !== null}
        notice={pageNotice}
        errorMessage={streamErrorMessage}
        onDismissNotice={() => setPageNotice(null)}
        onRefreshCurrent={() => startRefresh("current")}
        onRefreshAll={() => startRefresh("all")}
        onSortMode={setSortMode}
        onCollapseStories={setCollapseStories}
        onViewMode={setViewModeFilter}
        onSelect={selectDocument}
        onLoadMore={() => {
          void streamQuery.fetchNextPage();
        }}
        onPlayMedia={(row, attachment) => {
          const snap = snapshot.documents.find((doc) => doc.id === row.id);
          const position = snap?.state.cursor?.media_position_ms ?? row.mediaPositionMs;
          startMedia(row.id, row.title, row.sourceTitle, attachment, position ?? 0);
        }}
      />

      <main
        aria-label="精读阅读器"
        style={{
          background: "var(--lumi-bg-canvas)",
          overflowY: "auto",
          padding: "24px clamp(18px, 4vw, 56px)",
        }}
      >
        {!activeDoc ? (
          canStream && (streamLoading || fullDocQuery.isFetching) ? (
            <div role="status" style={{ color: "var(--lumi-fg-muted)", fontSize: 14 }}>
              正在载入全文…
            </div>
          ) : canStream && streamFocusId ? (
            <div style={{ color: "var(--lumi-fg-muted)", fontSize: 14 }}>未能载入这篇文章。</div>
          ) : (
            <div style={{ color: "var(--lumi-fg-muted)", fontSize: 14 }}>
              从左侧选择一篇文章或电子书章节开始阅读。
            </div>
          )
        ) : (
          <article style={{ maxWidth: bilingualMode === "side_by_side" ? 960 : 700, margin: "0 auto" }}>
            <div
              style={{
                display: "flex",
                flexWrap: "wrap",
                gap: 8,
                paddingBottom: 16,
                marginBottom: 20,
                borderBottom: "1px solid var(--lumi-border)",
                alignItems: "center",
              }}
            >
              <Button
                size="sm"
                variant={activeDoc.state.is_read ? "primary" : "secondary"}
                onClick={() =>
                  commitMutation.mutate([
                    {
                      op: "set_document_state",
                      document_id: activeDoc.id,
                      is_read: !activeDoc.state.is_read,
                      is_starred: null,
                      read_later: null,
                      progress_observed_at: null,
                      cursor: null,
                    },
                  ])
                }
              >
                {activeDoc.state.is_read ? "✓ 已读（设为未读）" : "标为已读"}
              </Button>

              <Button
                size="sm"
                variant={activeDoc.state.is_starred ? "primary" : "secondary"}
                onClick={() =>
                  commitMutation.mutate([
                    {
                      op: "set_document_state",
                      document_id: activeDoc.id,
                      is_read: null,
                      is_starred: !activeDoc.state.is_starred,
                      read_later: null,
                      progress_observed_at: null,
                      cursor: null,
                    },
                  ])
                }
              >
                {activeDoc.state.is_starred ? "★ 已收藏" : "☆ 收藏"}
              </Button>

              <Button
                size="sm"
                variant={activeDoc.state.read_later_at !== null ? "primary" : "secondary"}
                onClick={() =>
                  commitMutation.mutate([
                    {
                      op: "set_document_state",
                      document_id: activeDoc.id,
                      is_read: null,
                      is_starred: null,
                      read_later: activeDoc.state.read_later_at === null,
                      progress_observed_at: null,
                      cursor: null,
                    },
                  ])
                }
              >
                {activeDoc.state.read_later_at !== null ? "⏳ 已在稍后读" : "加入稍后读"}
              </Button>

              <ReaderMediaActions
                attachments={activeDoc.attachments ?? []}
                onPlay={(attachment) => {
                  const sourceTitle =
                    snapshot.sources.find((source) => source.id === activeDoc.source_id)?.title ?? null;
                  startMedia(
                    activeDoc.id,
                    activeDoc.title,
                    sourceTitle,
                    attachment,
                    activeDoc.state.cursor?.media_position_ms ?? 0,
                  );
                }}
              />

              {activeDoc.kind !== "library_item" ? (
                <Button
                  size="sm"
                  onClick={() =>
                    commitMutation.mutate([
                      { op: "promote_to_library", document_id: activeDoc.id },
                    ])
                  }
                >
                  📚 升格入书架
                </Button>
              ) : null}

              {activeDoc.canonical_url ? (
                <Button
                  size="sm"
                  disabled={extractMutation.isPending}
                  onClick={() => {
                    if (extractMutation.isPending) return;
                    extractMutation.mutate(activeDoc.id);
                  }}
                >
                  {extractMutation.isPending
                    ? "提取中…"
                    : activeDoc.has_extracted_content
                      ? "重新提取全文"
                      : "提取全文"}
                </Button>
              ) : null}

              <Button
                size="sm"
                variant={sentenceFocusMode ? "primary" : "secondary"}
                onClick={() => {
                  const next = !sentenceFocusMode;
                  if (next && bilingualMode !== "original") {
                    setBilingualMode("original");
                  }
                  setSentenceFocusMode(next);
                }}
              >
                {sentenceFocusMode ? "退出逐句专注" : "逐句专注模式"}
              </Button>

              <Button
                size="sm"
                variant={agentDrawerOpen ? "primary" : "secondary"}
                onClick={() => setAgentDrawerOpen(true)}
              >
                伴读伙伴
              </Button>
            </div>

            <h1 style={{ fontSize: 26, lineHeight: 1.35, margin: "0 0 8px" }}>{activeDoc.title}</h1>
            <div
              style={{
                fontSize: 13,
                color: "var(--lumi-fg-muted)",
                marginBottom: 16,
                display: "flex",
                flexWrap: "wrap",
                gap: 8,
                alignItems: "center",
              }}
            >
              <span>
                {activeDoc.author ? `${activeDoc.author} · ` : ""}
                坐标单元：{displayedCoordinates?.block_offsets.length ?? 1} 段 / {sentences.length} 句
                {activeDoc.canonical_url &&
                isSafeMediaHttpUrl(activeDoc.canonical_url, { blockPrivateIpLiterals: true }) ? (
                  <>
                    {" · "}
                    <a
                      href={activeDoc.canonical_url}
                      target="_blank"
                      rel="noopener noreferrer"
                      referrerPolicy="no-referrer"
                      style={{ color: "var(--lumi-accent)" }}
                    >
                      查看源网页
                    </a>
                  </>
                ) : null}
              </span>
              {activeDoc.has_extracted_content ? <Badge tone="accent">Readability 全文</Badge> : null}
              {activeLibraryMeta ? (
                <Badge tone="accent">{activeLibraryMeta.format.toUpperCase()}</Badge>
              ) : null}
            </div>

            {isMultiChapterDoc ? (
              <section
                aria-label="电子书章节导航"
                style={{
                  display: "flex",
                  flexDirection: "column",
                  gap: 10,
                  padding: "10px 12px",
                  marginBottom: 14,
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
                    justifyContent: "space-between",
                    gap: 8,
                  }}
                >
                  <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 6 }}>
                    <Button
                      size="sm"
                      variant={tocOpen ? "primary" : "secondary"}
                      aria-expanded={tocOpen}
                      onClick={() => setTocOpen((prev) => !prev)}
                    >
                      {tocOpen ? "收起目录" : "章节目录"}
                    </Button>
                    <Button
                      size="sm"
                      disabled={prevLinearChapter === null}
                      onClick={() => {
                        if (prevLinearChapter !== null) {
                          handleSelectChapter(prevLinearChapter, 0);
                        }
                      }}
                    >
                      ← 上一章
                    </Button>
                    <Button
                      size="sm"
                      disabled={nextLinearChapter === null}
                      onClick={() => {
                        if (nextLinearChapter !== null) {
                          handleSelectChapter(nextLinearChapter, 0);
                        }
                      }}
                    >
                      下一章 →
                    </Button>
                    {activeBlobSha && canFetchBlob ? (
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={downloadingBlob}
                        onClick={() => {
                          void handleDownloadActiveBlob();
                        }}
                      >
                        {downloadingBlob ? "获取原书中…" : "下载原书"}
                      </Button>
                    ) : null}
                  </div>
                  <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 6 }}>
                    <Badge tone="neutral">
                      第 {activeLinearPosition >= 0 ? activeLinearPosition + 1 : activeChapterIndex + 1} /{" "}
                      {Math.max(1, linearChapterIndices.length)} 章
                    </Badge>
                    {currentCfi ? (
                      <Badge tone="neutral" title={currentCfi}>
                        {currentCfi}
                      </Badge>
                    ) : null}
                  </div>
                </div>

                {displayedChapterTitle ? (
                  <div style={{ fontSize: 13, fontWeight: 600, color: "var(--lumi-fg-secondary)" }}>
                    当前章节：{displayedChapterTitle}
                  </div>
                ) : null}

                {tocOpen ? (
                  <div
                    style={{
                      borderTop: "1px solid var(--lumi-border)",
                      paddingTop: 10,
                      maxHeight: 320,
                      overflowY: "auto",
                    }}
                  >
                    <ChapterTocList
                      toc={activeLibraryMeta?.toc ?? []}
                      chapters={activeChapters}
                      activeChapterIndex={activeChapterIndex}
                      onSelectChapter={(chapterIdx, blockIdx) => {
                        handleSelectChapter(chapterIdx, blockIdx);
                        const summary = activeChapters.find((c) => c.chapter_index === chapterIdx);
                        if (!summary?.is_nonlinear) {
                          setTocOpen(false);
                        }
                      }}
                    />
                  </div>
                ) : null}
              </section>
            ) : null}

            {activeBlobMissing ? (
              <div style={{ marginBottom: 14 }}>
                <StatusBanner
                  tone="warning"
                  message="原始电子书文件同步中，当前为您展示已同步的纯文本章节投影"
                />
              </div>
            ) : null}

            {jumpIndicator && jumpIndicator.document_id === activeDoc.id ? (
              <div
                data-focused-chapter={jumpIndicator.chapter_index}
                data-focused-block={jumpIndicator.block_index}
                data-focused-sentence={jumpIndicator.sentence_index}
                style={{
                  marginBottom: 14,
                  display: "flex",
                  flexWrap: "wrap",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 8,
                  padding: "8px 12px",
                  borderRadius: "var(--lumi-radius-md)",
                  border: "1px solid var(--lumi-accent)",
                  background: "var(--lumi-accent-soft)",
                  fontSize: 12,
                }}
              >
                <span>
                  已跳回原句语境：第 {jumpIndicator.chapter_index + 1} 章 · 第{" "}
                  {jumpIndicator.block_index + 1} 段 · 第 {jumpIndicator.sentence_index + 1} 句
                </span>
                <div style={{ display: "flex", gap: 6 }}>
                  {!sentenceFocusMode && sentences.length > 0 ? (
                    <Button
                      size="sm"
                      onClick={() => {
                        const targetSentence = Math.max(
                          0,
                          Math.min(jumpIndicator.sentence_index, sentences.length - 1),
                        );
                        setBilingualMode("original");
                        setSentenceFocusMode(true);
                        setActiveSentenceIndex(targetSentence);
                      }}
                    >
                      逐句聚焦
                    </Button>
                  ) : null}
                  <Button size="sm" variant="ghost" onClick={() => setJumpIndicator(null)}>
                    关闭
                  </Button>
                </div>
              </div>
            ) : null}

            {footnotePreviewChapterIndex !== null ? (
              <aside
                aria-label="非线性脚注预览"
                style={{
                  marginBottom: 16,
                  padding: "12px 14px",
                  borderRadius: "var(--lumi-radius-md)",
                  border: "1px dashed var(--lumi-accent)",
                  background: "var(--lumi-bg-subtle)",
                  display: "flex",
                  flexDirection: "column",
                  gap: 8,
                }}
              >
                <div
                  style={{
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: 8,
                    flexWrap: "wrap",
                  }}
                >
                  <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                    <strong style={{ fontSize: 13 }}>
                      {footnoteQuery.data?.title ||
                        activeChapters.find((c) => c.chapter_index === footnotePreviewChapterIndex)
                          ?.title ||
                        `脚注章节 #${footnotePreviewChapterIndex + 1}`}
                    </strong>
                    <Badge tone="neutral">非线性脚注 · 不改进度</Badge>
                  </div>
                  <Button
                    size="sm"
                    variant="ghost"
                    aria-label="关闭脚注预览"
                    onClick={() => setFootnotePreviewChapterIndex(null)}
                  >
                    关闭脚注
                  </Button>
                </div>
                {footnoteQuery.isLoading ? (
                  <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>
                    正在加载脚注内容…
                  </div>
                ) : footnoteQuery.isError ? (
                  <StatusBanner
                    tone={isBlobMissingError(footnoteQuery.error) ? "warning" : "danger"}
                    message={
                      isBlobMissingError(footnoteQuery.error)
                        ? "原始电子书文件同步中，当前为您展示已同步的纯文本章节投影"
                        : errorText(footnoteQuery.error)
                    }
                  />
                ) : sanitizedFootnoteBody ? (
                  <div
                    className="lumi-article-body"
                    style={{ fontSize: 15, lineHeight: 1.65 }}
                    dangerouslySetInnerHTML={{ __html: sanitizedFootnoteBody }}
                  />
                ) : footnoteQuery.data?.plain_text ? (
                  <p style={{ margin: 0, fontSize: 14, lineHeight: 1.65, whiteSpace: "pre-wrap" }}>
                    {footnoteQuery.data.plain_text}
                  </p>
                ) : (
                  <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>暂无脚注正文。</div>
                )}
              </aside>
            ) : null}

            <BilingualReaderControls
              transport={transport}
              documentId={activeDoc.id}
              documentTitle={activeDoc.title}
              documentLanguage={activeLibraryMeta?.language ?? null}
              chapterIndex={activeChapterIndex}
              plainText={displayedPlainText}
              coordinates={displayedCoordinates}
              mode={bilingualMode}
              onModeChange={(nextMode) => {
                if (nextMode !== "original" && sentenceFocusMode) {
                  setSentenceFocusMode(false);
                }
                setBilingualMode(nextMode);
              }}
              activeBlockIndex={focusedBlockIndex}
              activeSentenceIndex={activeSentenceIndex}
              onSelectBlock={(blockIdx) => setFocusedBlockIndex(blockIdx)}
              existingVocabCards={snapshot.vocab_cards ?? []}
              readerContainerRef={readerBodyRef}
            />

            {activeChapterIndex > 0 && chapterQuery.isLoading ? (
              <div style={{ fontSize: 14, color: "var(--lumi-fg-muted)", padding: "12px 0" }}>
                正在载入第 {activeChapterIndex + 1} 章…
              </div>
            ) : activeChapterIndex > 0 &&
              chapterQuery.isError &&
              !isBlobMissingError(chapterQuery.error) ? (
              <StatusBanner tone="danger" message={errorText(chapterQuery.error)} />
            ) : bilingualMode !== "original" ? null : sentenceFocusMode && sentences.length > 0 ? (
              <div
                style={{
                  background: "var(--lumi-bg-surface)",
                  border: "1px solid var(--lumi-border)",
                  borderRadius: "var(--lumi-radius-lg)",
                  padding: 20,
                  display: "flex",
                  flexDirection: "column",
                  gap: 14,
                }}
              >
                <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)", fontWeight: 600 }}>
                  逐句坐标 [{activeChapterIndex} : {activeSentenceIndex + 1} / {sentences.length}]
                </div>
                <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
                  {sentences.map((sent, idx) => {
                    const focused = idx === activeSentenceIndex;
                    return (
                      <p
                        key={idx}
                        onClick={() => setActiveSentenceIndex(idx)}
                        style={{
                          margin: 0,
                          padding: "8px 10px",
                          borderRadius: "var(--lumi-radius-sm)",
                          fontFamily: "var(--lumi-font-serif)",
                          fontSize: focused ? 19 : 16,
                          lineHeight: 1.75,
                          opacity: focused ? 1 : 0.35,
                          background: focused ? "var(--lumi-accent-soft)" : "transparent",
                          cursor: "pointer",
                        }}
                      >
                        {sent}
                      </p>
                    );
                  })}
                </div>
                <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
                  <Button
                    size="sm"
                    disabled={activeSentenceIndex <= 0}
                    onClick={() => moveSentence(activeDoc, Math.max(0, activeSentenceIndex - 1))}
                  >
                    ← 上一句
                  </Button>
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={activeSentenceIndex >= sentences.length - 1}
                    onClick={() =>
                      moveSentence(
                        activeDoc,
                        Math.min(sentences.length - 1, activeSentenceIndex + 1),
                      )
                    }
                  >
                    下一句 →
                  </Button>
                </div>

                <div
                  style={{
                    borderTop: "1px solid var(--lumi-border)",
                    paddingTop: 12,
                    display: "flex",
                    gap: 8,
                    alignItems: "flex-end",
                  }}
                >
                  <div style={{ flex: 1 }}>
                    <TextField
                      label="为当前句添加坐标锚定批注"
                      value={noteDraft}
                      onChange={(e) => setNoteDraft(e.target.value)}
                      placeholder="写下你的思考，源文章过期清理后依然永久保留…"
                    />
                  </div>
                  <Button
                    variant="primary"
                    onClick={() => {
                      const quote = sentences[activeSentenceIndex] ?? "";
                      if (!quote) return;
                      const anchor = sentenceAnchor(
                        displayedCoordinates,
                        activeChapterIndex,
                        activeSentenceIndex,
                        sentences.length,
                      );
                      commitMutation.mutate([
                        {
                          op: "save_annotation",
                          id: `ann_${crypto.randomUUID()}`,
                          document_id: activeDoc.id,
                          chapter_index: anchor.chapter,
                          start_block: anchor.blockIndex,
                          start_sentence: activeSentenceIndex,
                          end_block: anchor.blockIndex,
                          end_sentence: activeSentenceIndex,
                          quote_text: quote,
                          note_text: noteDraft.trim(),
                          color: "amber",
                        },
                      ]);
                      setNoteDraft("");
                    }}
                  >
                    保存批注
                  </Button>
                </div>
              </div>
            ) : (
              <div
                ref={readerBodyRef}
                className="lumi-article-body"
                onClick={handleArticleBodyClick}
                dangerouslySetInnerHTML={{ __html: sanitizedBody }}
              />
            )}

            {docAnnotations.length > 0 ? (
              <section
                aria-label="本文坐标批注"
                style={{
                  marginTop: 32,
                  paddingTop: 16,
                  borderTop: "1px solid var(--lumi-border)",
                  display: "flex",
                  flexDirection: "column",
                  gap: 10,
                }}
              >
                <h2 style={{ fontSize: 15, margin: 0 }}>坐标划线与批注 ({docAnnotations.length})</h2>
                {docAnnotations.map((ann) => (
                  <div
                    key={ann.id}
                    style={{
                      padding: 12,
                      borderRadius: "var(--lumi-radius-md)",
                      background: "var(--lumi-bg-surface)",
                      border: "1px solid var(--lumi-border)",
                      fontSize: 13,
                    }}
                  >
                    <div style={{ fontStyle: "italic", marginBottom: 4 }}>
                      “{ann.quote_text}”{" "}
                      <span style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>
                        {ann.chapter_index > 0
                          ? `[章 #${ann.chapter_index + 1} · 句 #${ann.start_sentence + 1}]`
                          : `[句 #${ann.start_sentence + 1}]`}
                      </span>
                    </div>
                    {ann.note_text ? (
                      <div style={{ color: "var(--lumi-fg-secondary)" }}>{ann.note_text}</div>
                    ) : null}
                  </div>
                ))}
              </section>
            ) : null}
          </article>
        )}
      </main>

      <ModalDialog
        open={searchOpen}
        onOpenChange={setSearchOpen}
        title="FTS5 Trigram 全局检索"
        description="支持中英文任意片段毫秒级倒排检索与短词兜底"
      >
        <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
          <TextField
            label="搜索关键词"
            value={searchInput}
            onChange={(e) => setSearchInput(e.target.value)}
            placeholder="输入中文词组或英文片段…"
          />
          {searchQuery.isLoading ? <div>检索中…</div> : null}
          {searchQuery.data && searchQuery.data.length === 0 ? (
            <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>未找到匹配文档</div>
          ) : null}
          {searchQuery.data?.map((hit) => (
            <Button
              key={hit.document_id}
              style={{ justifyContent: "flex-start", textAlign: "left" }}
              onClick={() => {
                selectDocument(hit.document_id);
                setSearchOpen(false);
              }}
            >
              <div>
                <div style={{ fontWeight: 700 }}>{hit.title}</div>
                <div style={{ fontSize: 12, color: "var(--lumi-fg-secondary)" }}>{hit.summary}</div>
              </div>
            </Button>
          ))}
        </div>
      </ModalDialog>

      <DiscoveryCaptureModal
        key={addSession}
        open={addOpen}
        initialTab={addTab}
        onOpenChange={setAddOpen}
        transport={transport}
        nextSortOrder={snapshot.subscriptions.length + 1}
        onSubscribed={(res) => {
          setAddOpen(false);
          setPageNotice({
            tone: "success",
            message: `已订阅《${res.source.title}》，拉取入库 ${res.refresh.ingested_count} 篇文章`,
          });
          refreshReadingSurfaces();
        }}
        onManualSaved={() => {
          setAddOpen(false);
          setPageNotice({ tone: "success", message: "已保存订阅源" });
          refreshReadingSurfaces();
        }}
      />

      {filterRulesOpen ? (
        <FilterRulesModal
          open={filterRulesOpen}
          onOpenChange={setFilterRulesOpen}
          transport={transport}
          sources={snapshot.sources.map((source) => ({ id: source.id, title: source.title }))}
          fallbackRules={snapshot.filter_rules ?? []}
          onChanged={refreshReadingSurfaces}
        />
      ) : null}

      {bookshelfOpen ? (
        <BookshelfModal
          open={bookshelfOpen}
          onOpenChange={setBookshelfOpen}
          transport={transport}
          documents={snapshot.documents}
          libraryMetas={snapshot.library_metas ?? []}
          selectedDocId={activeDoc?.id ?? selectedDocId}
          missingBlobHashes={missingBlobHashes}
          onMarkBlobMissing={markBlobMissing}
          onClearBlobMissing={clearBlobMissing}
          onOpenDocument={(documentId) => {
            selectDocument(documentId);
          }}
          onImported={(res) => {
            setPageNotice({
              tone: "success",
              message: `已导入《${res.document.title}》（${res.chapters_count} 章）`,
            });
            refreshReadingSurfaces();
          }}
          onImapPulled={(res) => {
            setPageNotice({
              tone: "success",
              message: `邮箱拉取完成：检查 ${res.fetched_messages} 封，导入 ${res.imported_documents} 篇`,
            });
            refreshReadingSurfaces();
          }}
        />
      ) : null}

      {vocabOpen ? (
        <VocabDeckModal
          open={vocabOpen}
          onOpenChange={setVocabOpen}
          transport={transport}
          fallbackCards={snapshot.vocab_cards ?? []}
          onJumpToContext={handleJumpToVocabContext}
        />
      ) : null}

      {e2eeOpen ? (
        <E2eeVaultModal
          open={e2eeOpen}
          onOpenChange={setE2eeOpen}
          transport={transport}
          onSynced={(report) => {
            setPageNotice({
              tone: "success",
              message: `E2EE 同步完成：推送 ${report.pushed_packs} 包，接受 ${report.pulled_events_accepted} 条事件`,
            });
            refreshReadingSurfaces();
          }}
        />
      ) : null}

      {agentDrawerOpen ? (
        <ReadingAgentDrawer
          open={agentDrawerOpen}
          onOpenChange={setAgentDrawerOpen}
          transport={transport}
          documentId={activeDoc?.id ?? null}
          documentTitle={activeDoc?.title ?? null}
          onJumpToCitation={(anchor) => {
            setAgentDrawerOpen(false);
            handleJumpToCitation(anchor);
          }}
        />
      ) : null}

      {synthesisOpen ? (
        <KnowledgeSynthesisModal
          open={synthesisOpen}
          onOpenChange={setSynthesisOpen}
          transport={transport}
          activeDocumentId={activeDoc?.id ?? null}
          onJumpToCitation={handleJumpToCitation}
          onGraphChanged={refreshReadingSurfaces}
        />
      ) : null}

      {pluginsOpen ? (
        <PluginSandboxModal
          open={pluginsOpen}
          onOpenChange={setPluginsOpen}
          transport={transport}
          activeDocumentId={activeDoc?.id ?? null}
        />
      ) : null}

      {opmlOpen ? (
        <OpmlModal
          open={opmlOpen}
          onOpenChange={setOpmlOpen}
          transport={transport}
          onWorkspaceRefresh={() => {
            void queryClient.invalidateQueries({ queryKey: ["workspace"] });
          }}
        />
      ) : null}

      {syncSettingsOpen ? (
        <SyncSettingsModal
          open={syncSettingsOpen}
          onOpenChange={setSyncSettingsOpen}
          transport={transport}
          status={syncStatus}
        />
      ) : null}

      {adminOpen ? (
        <AdminConsoleModal
          open={adminOpen}
          onOpenChange={setAdminOpen}
          transport={transport}
          allowPublicRegistration={boot.allow_public_registration}
        />
      ) : null}
    </div>
    {activeMedia ? (
      <CleanMediaPlayerBar
        attachment={activeMedia.attachment}
        documentTitle={activeMedia.documentTitle}
        initialPositionMs={activeMedia.initialPositionMs}
        onSaveProgress={saveMediaProgress}
        onClose={() => setActiveMedia(null)}
      />
    ) : null}
    </div>
  );
}

function SourceStatusBadge({ source }: { source: Source }): React.ReactElement | null {
  const status = source.fetch_status;
  const backoffUntil = status?.backoff_until ?? source.backoff_until;
  const inBackoff = backoffUntil != null && backoffUntil > Date.now();
  if (status?.last_error || inBackoff) {
    return (
      <Badge tone="danger" title={status?.last_error ?? "退避中"}>
        退避
      </Badge>
    );
  }
  if (status?.last_http_status === 304) {
    return (
      <Badge tone="neutral" title="条件请求返回 304">
        304
      </Badge>
    );
  }
  return null;
}

function OpmlModal({
  open,
  onOpenChange,
  transport,
  onWorkspaceRefresh,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  transport: LumiTransport;
  onWorkspaceRefresh: () => void;
}): React.ReactElement {
  const [opmlXml, setOpmlXml] = useState("");
  const [defaultFolder, setDefaultFolder] = useState("默认分组");
  const [refreshAfterImport, setRefreshAfterImport] = useState(true);
  const [importResult, setImportResult] = useState<OpmlImportResponse | null>(null);
  const [importError, setImportError] = useState<string | null>(null);
  const [exportResult, setExportResult] = useState<OpmlExportResponse | null>(null);
  const [exportError, setExportError] = useState<string | null>(null);

  const importMutation = useMutation({
    mutationFn: () =>
      transport.importOpml({
        opml_xml: opmlXml,
        default_folder: defaultFolder.trim() || null,
        refresh_after_import: refreshAfterImport,
      }),
    onSuccess: (res) => {
      setImportError(null);
      setImportResult(res);
      onWorkspaceRefresh();
    },
    onError: (err) => {
      setImportError(errorText(err));
    },
  });

  const exportMutation = useMutation({
    mutationFn: () => transport.exportOpml(),
    onSuccess: (res) => {
      setExportError(null);
      setExportResult(res);
      downloadOpml(res.filename, res.opml_xml);
    },
    onError: (err) => {
      setExportError(errorText(err));
    },
  });

  const importSummary = importResult
    ? `导入完成：新增订阅源 ${importResult.imported_sources}，已存在跳过 ${importResult.skipped_existing}，无效跳过 ${importResult.skipped_invalid}，入库文章 ${importResult.ingested_documents}${
        importResult.errors.length > 0 ? `。错误：${importResult.errors.join("；")}` : ""
      }`
    : null;

  return (
    <ModalDialog
      open={open}
      onOpenChange={onOpenChange}
      title="OPML 导入/导出"
      description="OPML 2.0 订阅清单。导入按 feed URL 幂等，已存在的源会计入跳过。"
    >
      <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
        <section style={{ display: "flex", flexDirection: "column", gap: 10 }}>
          <h3 style={{ margin: 0, fontSize: 14 }}>导入</h3>
          <label style={{ display: "flex", flexDirection: "column", gap: 6, fontSize: 13, fontWeight: 600 }}>
            选择文件
            <input
              type="file"
              accept=".opml,.xml,text/xml,application/xml"
              aria-label="选择 OPML 文件"
              onChange={(event) => {
                const file = event.target.files?.[0];
                if (!file) return;
                void file.text().then((text) => {
                  setOpmlXml(text);
                  setImportResult(null);
                  setImportError(null);
                });
              }}
            />
          </label>
          <label style={{ display: "flex", flexDirection: "column", gap: 6, fontSize: 13, fontWeight: 600 }}>
            OPML XML
            <textarea
              aria-label="OPML XML 内容"
              value={opmlXml}
              rows={8}
              spellCheck={false}
              onChange={(event) => {
                setOpmlXml(event.target.value);
                setImportResult(null);
              }}
              style={xmlAreaStyle}
            />
          </label>
          <TextField
            label="默认分组"
            value={defaultFolder}
            onChange={(event) => setDefaultFolder(event.target.value)}
          />
          <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 13 }}>
            <input
              type="checkbox"
              checked={refreshAfterImport}
              onChange={(event) => setRefreshAfterImport(event.target.checked)}
            />
            导入后立即拉取文章
          </label>
          {importError ? <StatusBanner tone="danger" message={importError} /> : null}
          {importSummary ? (
            <StatusBanner
              tone={importResult && importResult.errors.length > 0 ? "warning" : "success"}
              message={importSummary}
            />
          ) : null}
          <Button
            variant="primary"
            disabled={importMutation.isPending || opmlXml.trim().length === 0}
            onClick={() => {
              if (importMutation.isPending || opmlXml.trim().length === 0) return;
              importMutation.mutate();
            }}
          >
            {importMutation.isPending ? "正在导入…" : "执行 OPML 导入"}
          </Button>
        </section>

        <section
          style={{
            borderTop: "1px solid var(--lumi-border)",
            paddingTop: 12,
            display: "flex",
            flexDirection: "column",
            gap: 10,
          }}
        >
          <h3 style={{ margin: 0, fontSize: 14 }}>导出</h3>
          <Button
            disabled={exportMutation.isPending}
            onClick={() => {
              if (exportMutation.isPending) return;
              exportMutation.mutate();
            }}
          >
            {exportMutation.isPending ? "正在导出…" : "导出 OPML 文件"}
          </Button>
          {exportError ? <StatusBanner tone="danger" message={exportError} /> : null}
          {exportResult ? (
            <>
              <div style={{ fontSize: 13 }}>
                已导出 {exportResult.subscription_count} 个订阅源（{exportResult.filename}）
              </div>
              <textarea
                aria-label="导出的 OPML XML"
                readOnly
                rows={8}
                value={exportResult.opml_xml}
                style={xmlAreaStyle}
              />
            </>
          ) : null}
        </section>
      </div>
    </ModalDialog>
  );
}

function SyncSettingsModal({
  open,
  onOpenChange,
  transport,
  status,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  transport: LumiTransport;
  status: SyncStatusSnapshot | undefined;
}): React.ReactElement {
  const queryClient = useQueryClient();
  const [serverUrl, setServerUrl] = useState(status?.server_url ?? "");
  const [username, setUsername] = useState(status?.remote_username ?? "");
  const [password, setPassword] = useState("");
  const [sessionToken, setSessionToken] = useState("");
  const [enabled, setEnabled] = useState(status?.enabled ?? false);
  const [formError, setFormError] = useState<string | null>(null);

  const configureMutation = useMutation({
    mutationFn: () =>
      transport.configureSync({
        server_url: serverUrl.trim(),
        username: username.trim() || null,
        password: password.length > 0 ? password : null,
        session_token: sessionToken.trim() || null,
        enabled,
      }),
    onSuccess: (snap) => {
      setFormError(null);
      setPassword("");
      queryClient.setQueryData(["sync-status"], snap);
      void queryClient.invalidateQueries({ queryKey: ["sync-status"] });
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
    },
    onError: (err) => {
      setFormError(errorText(err));
    },
  });

  const shown = configureMutation.data ?? status;

  return (
    <ModalDialog
      open={open}
      onOpenChange={onOpenChange}
      title="远端同步设置"
      description="桌面端把本地事件日志与自托管 lumid 增量对齐"
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          if (configureMutation.isPending) return;
          if (!serverUrl.trim()) {
            setFormError("请填写远端 lumid 地址");
            return;
          }
          setFormError(null);
          configureMutation.mutate();
        }}
        style={{ display: "flex", flexDirection: "column", gap: 12 }}
      >
        <TextField
          label="远端 lumid 地址"
          value={serverUrl}
          onChange={(event) => setServerUrl(event.target.value)}
          placeholder="https://rss.example.com"
          required
        />
        <TextField
          label="用户名"
          value={username}
          onChange={(event) => setUsername(event.target.value)}
          autoComplete="username"
        />
        <TextField
          label="密码"
          type="password"
          value={password}
          onChange={(event) => setPassword(event.target.value)}
          autoComplete="current-password"
        />
        <TextField
          label="会话令牌（可选）"
          value={sessionToken}
          onChange={(event) => setSessionToken(event.target.value)}
          placeholder="已有 session 时可代替密码"
        />
        <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 13 }}>
          <input
            type="checkbox"
            checked={enabled}
            onChange={(event) => setEnabled(event.target.checked)}
          />
          启用远端同步
        </label>
        {formError ? <StatusBanner tone="danger" message={formError} /> : null}
        {configureMutation.isSuccess ? <StatusBanner tone="success" message="远端同步配置已保存" /> : null}
        <Button type="submit" variant="primary" disabled={configureMutation.isPending}>
          {configureMutation.isPending ? "正在保存…" : "保存同步设置"}
        </Button>
        {shown ? (
          <div
            style={{
              borderTop: "1px solid var(--lumi-border)",
              paddingTop: 12,
              display: "flex",
              flexDirection: "column",
              gap: 4,
              fontSize: 12,
              color: "var(--lumi-fg-secondary)",
            }}
          >
            <div>远端账号：{shown.remote_username ?? "—"}</div>
            <div>已拉取远端序号：{shown.last_pulled_remote_seq}</div>
            <div>已推送本地序号：{shown.last_pushed_local_seq}</div>
            <div>远端头序号：{shown.remote_head_seq ?? "—"}</div>
            <div>最近错误：{shown.last_error ?? "无"}</div>
          </div>
        ) : null}
      </form>
    </ModalDialog>
  );
}

function AdminConsoleModal({
  open,
  onOpenChange,
  transport,
  allowPublicRegistration,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  transport: LumiTransport;
  allowPublicRegistration: boolean;
}): React.ReactElement {
  const queryClient = useQueryClient();
  const [inviteNote, setInviteNote] = useState("");
  const [latestInviteCode, setLatestInviteCode] = useState<string | null>(null);
  const [rebuildMsg, setRebuildMsg] = useState<string | null>(null);

  const usersQuery = useQuery({
    queryKey: ["admin-users"],
    queryFn: () => transport.listUsers(),
  });

  const createInviteMutation = useMutation({
    mutationFn: () =>
      transport.createInvite({
        note: inviteNote.trim() || null,
        expires_in_hours: 72,
      }),
    onSuccess: (res) => {
      setLatestInviteCode(res.invite_code);
      setInviteNote("");
    },
  });

  const policyMutation = useMutation({
    mutationFn: (allow: boolean) => transport.setRegistrationPolicy(allow),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ["bootstrap"] });
    },
  });

  const rebuildMutation = useMutation({
    mutationFn: () => transport.rebuildProjections(),
    onSuccess: (report) => {
      setRebuildMsg(
        `投影确定性重放完成：共重放 ${report.replayed_events} 条事件，校验文档 ${report.documents_count} 篇 / 批注 ${report.annotations_count} 条。`,
      );
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
    },
  });

  return (
    <ModalDialog
      open={open}
      onOpenChange={onOpenChange}
      title="lumid 实例管理与多账号隔离"
      description="每个账号独占独立的 data/users/<uid>/lumi.sqlite，无需外部 FreshRSS 账号池"
    >
      <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
        <div style={{ display: "flex", gap: 8, alignItems: "flex-end" }}>
          <div style={{ flex: 1 }}>
            <TextField
              label="生成一次性邀请码（72 小时有效）"
              value={inviteNote}
              onChange={(e) => setInviteNote(e.target.value)}
              placeholder="备注：例如 家人 iPad / 团队成员"
            />
          </div>
          <Button variant="primary" onClick={() => createInviteMutation.mutate()}>
            生成邀请码
          </Button>
        </div>

        {latestInviteCode ? (
          <div
            style={{
              padding: 12,
              background: "var(--lumi-accent-soft)",
              borderRadius: "var(--lumi-radius-md)",
              fontSize: 13,
              wordBreak: "break-all",
            }}
          >
            <strong>一次性邀请码（请立即复制，服务端仅存 SHA-256）：</strong>
            <div style={{ marginTop: 4, fontFamily: "monospace" }}>{latestInviteCode}</div>
          </div>
        ) : null}

        <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
          <span style={{ fontSize: 13 }}>允许公开自助注册（默认关闭）</span>
          <Button
            size="sm"
            variant={allowPublicRegistration ? "primary" : "secondary"}
            onClick={() => policyMutation.mutate(!allowPublicRegistration)}
          >
            {allowPublicRegistration ? "已开启（点击关闭）" : "已关闭（点击开启）"}
          </Button>
        </div>

        <div style={{ borderTop: "1px solid var(--lumi-border)", paddingTop: 12 }}>
          <div style={{ fontSize: 13, fontWeight: 700, marginBottom: 6 }}>
            已激活成员 ({usersQuery.data?.length ?? 0})
          </div>
          {usersQuery.data?.map((u) => (
            <div
              key={u.id}
              style={{
                fontSize: 12,
                padding: "6px 0",
                borderBottom: "1px solid var(--lumi-border)",
                display: "flex",
                justifyContent: "space-between",
              }}
            >
              <span>
                {u.username} ({u.role})
              </span>
              <span style={{ color: "var(--lumi-fg-muted)", fontFamily: "monospace" }}>
                users/{u.id.slice(0, 8)}…/lumi.sqlite
              </span>
            </div>
          ))}
        </div>

        <div style={{ borderTop: "1px solid var(--lumi-border)", paddingTop: 12 }}>
          <Button size="sm" onClick={() => rebuildMutation.mutate()}>
            验证从事件日志重放并重建当前账号投影
          </Button>
          {rebuildMsg ? (
            <div style={{ marginTop: 8, fontSize: 12, color: "var(--lumi-success)" }}>
              {rebuildMsg}
            </div>
          ) : null}
        </div>
      </div>
    </ModalDialog>
  );
}

function resolveFirstSentenceForBlock(
  coordinates: DocumentCoordinates | null | undefined,
  blockIndex: number,
): number {
  if (blockIndex <= 0 || !coordinates || coordinates.sentence_offsets.length === 0) {
    return 0;
  }
  const blockOffset = coordinates.block_offsets[blockIndex] ?? 0;
  const idx = coordinates.sentence_offsets.findIndex((off) => off >= blockOffset);
  return idx >= 0 ? idx : 0;
}

function sentenceAnchor(
  coordinates: DocumentCoordinates | null | undefined,
  chapterIndex: number,
  sentenceIndex: number,
  sentenceCount: number,
  revisionId: string | null = null,
): {
  chapter: number;
  blockIndex: number;
  cursor: ReadingCursor;
} {
  const blockIndex = resolveBlockIndexForSentence(coordinates, sentenceIndex);
  const chapter = coordinates?.chapter_index ?? chapterIndex;
  return {
    chapter,
    blockIndex,
    cursor: {
      chapter_index: chapter,
      block_index: blockIndex,
      sentence_index: sentenceIndex,
      scroll_ratio: sentenceIndex / Math.max(1, sentenceCount - 1),
      media_position_ms: null,
      revision_id: revisionId,
    },
  };
}

function describeRefresh(res: RefreshSourcesResponse): PageNotice {
  const notModified = res.outcomes.filter((item) => item.outcome === "not_modified").length;
  const failed = res.outcomes.filter((item) => item.outcome === "failed");
  const backedOff = res.outcomes.filter((item) => item.outcome === "skipped_backoff");
  const summary = `新增文章 ${res.total_ingested} 篇，304 命中 ${notModified} 个源`;
  if (failed.length === 0 && backedOff.length === 0) {
    return { tone: "success", message: summary };
  }
  const details = [...failed, ...backedOff].map(describeRefreshOutcome).join("；");
  return {
    tone: failed.length > 0 ? "danger" : "warning",
    message: `${summary}，失败 ${failed.length} 个，退避 ${backedOff.length} 个。${details}`,
  };
}

function describeRefreshOutcome(item: SourceRefreshOutcome): string {
  const reason = item.error ?? (item.outcome === "skipped_backoff" ? "仍在退避窗口内" : "拉取失败");
  const http = item.http_status != null ? `HTTP ${item.http_status}` : "";
  const backoff = item.backoff_until != null ? `退避至 ${new Date(item.backoff_until).toLocaleString()}` : "退避中";
  return [item.title, reason, http, backoff].filter((part) => part.length > 0).join(" · ");
}

function syncStateLabel(status: SyncStatusSnapshot): string {
  switch (status.state) {
    case "disabled":
      return "纯本地离线";
    case "idle":
      return `已同步 #${status.last_pulled_remote_seq}`;
    case "syncing":
      return "同步中…";
    case "backoff":
      return "断线退避重试";
    case "auth_required":
      return "认证失效";
    default: {
      const unreachable: never = status.state;
      return unreachable;
    }
  }
}

function syncBadgeTone(status: SyncStatusSnapshot): "neutral" | "accent" | "success" | "warning" | "danger" {
  switch (status.state) {
    case "disabled":
      return "neutral";
    case "idle":
      return "success";
    case "syncing":
      return "accent";
    case "backoff":
      return "warning";
    case "auth_required":
      return "danger";
    default: {
      const unreachable: never = status.state;
      return unreachable;
    }
  }
}

function errorText(err: unknown): string {
  if (err instanceof Error && err.message.trim()) return err.message;
  if (typeof err === "string" && err.trim()) return err;
  return "未知错误";
}

function isBlobMissingError(err: unknown): boolean {
  if (typeof err === "string") {
    return /\bblob_missing\b/i.test(err);
  }
  if (typeof err === "object" && err !== null) {
    if ("code" in err && (err as { code?: unknown }).code === "blob_missing") {
      return true;
    }
    if ("payload" in err) {
      const payload = (err as { payload?: unknown }).payload;
      if (
        typeof payload === "object" &&
        payload !== null &&
        "code" in payload &&
        (payload as { code?: unknown }).code === "blob_missing"
      ) {
        return true;
      }
    }
  }
  return err instanceof Error && /\bblob_missing\b/i.test(err.message);
}

function extensionForLibraryFormat(format: LibraryDocumentMeta["format"]): string {
  switch (format) {
    case "epub":
      return "epub";
    case "pdf":
      return "pdf";
    case "markdown":
      return "md";
    case "email":
      return "eml";
    default: {
      const unreachable: never = format;
      return unreachable;
    }
  }
}

function downloadBinaryBlob(filename: string, _mime: string, bytes: Uint8Array): void {
  try {
    if (typeof URL.createObjectURL !== "function") return;
    const copy = new Uint8Array(bytes.byteLength);
    copy.set(bytes);
    const blob = new Blob([copy.buffer], { type: "application/octet-stream" });
    const href = URL.createObjectURL(blob);
    const anchor = document.createElement("a");
    anchor.href = href;
    anchor.download = filename;
    anchor.rel = "noopener";
    anchor.style.display = "none";
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    URL.revokeObjectURL(href);
  } catch {
    // Non-fatal in headless or jsdom environments.
  }
}

function downloadOpml(filename: string, xml: string): void {
  try {
    if (typeof URL.createObjectURL !== "function") return;
    const blob = new Blob([xml], { type: "text/x-opml;charset=utf-8" });
    const href = URL.createObjectURL(blob);
    const anchor = document.createElement("a");
    anchor.href = href;
    anchor.download = filename;
    anchor.rel = "noopener";
    anchor.style.display = "none";
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    URL.revokeObjectURL(href);
  } catch {
    // The XML preview stays on screen when the browser cannot start a download.
  }
}

const xmlAreaStyle: React.CSSProperties = {
  width: "100%",
  minHeight: 140,
  padding: 10,
  borderRadius: "var(--lumi-radius-md)",
  border: "1px solid var(--lumi-border)",
  background: "var(--lumi-bg-surface)",
  color: "var(--lumi-fg-primary)",
  fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
  fontSize: 12,
  lineHeight: 1.45,
  resize: "vertical",
};

const centeredScreenStyle: React.CSSProperties = {
  minHeight: "100vh",
  display: "flex",
  flexDirection: "column",
  alignItems: "center",
  justifyContent: "center",
  padding: 20,
  background: "var(--lumi-bg-canvas)",
  color: "var(--lumi-fg-primary)",
};
