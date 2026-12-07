import React, { useEffect, useMemo, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type {
  BootstrapStatus,
  DocumentView,
  LumiTransport,
  OpmlExportResponse,
  OpmlImportResponse,
  RefreshSourcesRequest,
  RefreshSourcesResponse,
  Source,
  SourceKind,
  SourceRefreshOutcome,
  SyncStatusSnapshot,
  ViewMode,
} from "@lumi/contracts";
import { Badge, Button, IconButton, ModalDialog, StatusBanner, TextField } from "@lumi/ui";
import { resolveBlockIndexForSentence, sanitizeArticleHtml, sliceCoordinateSentences } from "./lib/sanitize";
import { useUiStore, type StreamFilter, type ThemeScheme } from "./store/ui-store";
import { isTauriRuntime } from "./transport";

export interface AppProps {
  transport: LumiTransport;
}

const SOURCE_KINDS: readonly SourceKind[] = [
  "rss",
  "atom",
  "json_feed",
  "website_cms",
  "xpath",
  "newsletter",
  "book",
];

const VIEW_MODES: readonly ViewMode[] = ["article", "gallery", "social", "media", "briefing"];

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
    setFilter,
    setSelectedSubscriptionId,
    selectDocument,
    setSentenceFocusMode,
    setActiveSentenceIndex,
    setTheme,
    setEinkMode,
  } = useUiStore();

  const [searchOpen, setSearchOpen] = useState(false);
  const [searchInput, setSearchInput] = useState("");
  const [addOpen, setAddOpen] = useState(false);
  const [adminOpen, setAdminOpen] = useState(false);
  const [opmlOpen, setOpmlOpen] = useState(false);
  const [syncSettingsOpen, setSyncSettingsOpen] = useState(false);
  const [noteDraft, setNoteDraft] = useState("");
  const [pageNotice, setPageNotice] = useState<PageNotice | null>(null);
  const [addError, setAddError] = useState<string | null>(null);
  const [refreshAction, setRefreshAction] = useState<"current" | "all" | null>(null);

  const [newSubTitle, setNewSubTitle] = useState("");
  const [newSubUrl, setNewSubUrl] = useState("");
  const [newSubFolder, setNewSubFolder] = useState("默认分组");
  const [newSubKind, setNewSubKind] = useState<SourceKind>("rss");
  const [newSubView, setNewSubView] = useState<ViewMode>("article");

  const showRemoteSync = boot.habitat === "desktop_local" || transport.kind === "tauri";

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

  const commitMutation = useMutation({
    mutationFn: (commands: Parameters<typeof transport.commitEvents>[0]) =>
      transport.commitEvents(commands),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
    },
  });

  const logoutMutation = useMutation({
    mutationFn: () => transport.logout(),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ["bootstrap"] });
    },
  });

  const subscribeMutation = useMutation({
    mutationFn: (req: Parameters<typeof transport.subscribeSource>[0]) =>
      transport.subscribeSource(req),
    onSuccess: (res) => {
      setAddError(null);
      setNewSubTitle("");
      setNewSubUrl("");
      setAddOpen(false);
      setPageNotice({
        tone: "success",
        message: `已订阅《${res.source.title}》，拉取入库 ${res.refresh.ingested_count} 篇文章`,
      });
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
    },
    onError: (err) => {
      setAddError(errorText(err));
    },
  });

  const manualSourceMutation = useMutation({
    mutationFn: (commands: Parameters<typeof transport.commitEvents>[0]) =>
      transport.commitEvents(commands),
    onSuccess: () => {
      setAddError(null);
      setNewSubTitle("");
      setNewSubUrl("");
      setAddOpen(false);
      setPageNotice({ tone: "success", message: "已保存订阅源" });
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
    },
    onError: (err) => {
      setAddError(errorText(err));
    },
  });

  const refreshMutation = useMutation({
    mutationFn: (req: RefreshSourcesRequest) => transport.refreshSources(req),
    onSuccess: (res) => {
      setPageNotice(describeRefresh(res));
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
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

  const activeDoc: DocumentView | null = useMemo(() => {
    if (!snapshot) return null;
    if (selectedDocId) {
      return snapshot.documents.find((d) => d.id === selectedDocId) ?? null;
    }
    return filteredDocs[0] ?? null;
  }, [snapshot, selectedDocId, filteredDocs]);

  const docAnnotations = useMemo(() => {
    if (!snapshot || !activeDoc) return [];
    return snapshot.annotations.filter((a) => a.document_id === activeDoc.id);
  }, [snapshot, activeDoc]);

  const sentences = useMemo(() => {
    if (!activeDoc) return [];
    return sliceCoordinateSentences(
      activeDoc.plain_text,
      activeDoc.coordinates?.sentence_offsets,
    );
  }, [activeDoc]);

  const sanitizedBody = useMemo(() => {
    if (!activeDoc) return "";
    return sanitizeArticleHtml(activeDoc.content_html);
  }, [activeDoc]);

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
  const selectedSourceId = selectedSubscriptionId
    ? snapshot.subscriptions.find((s) => s.id === selectedSubscriptionId)?.source_id ?? null
    : null;
  const isLiveFeed = isLiveFeedKind(newSubKind);
  const savingSubscription = subscribeMutation.isPending || manualSourceMutation.isPending;
  const syncStatus = syncStatusQuery.data;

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
    const anchor = sentenceAnchor(doc, nextIndex, sentences.length);
    setActiveSentenceIndex(nextIndex);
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

  return (
    <div className="lumi-shell">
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
            <IconButton
              label="新增订阅源"
              onClick={() => {
                setAddError(null);
                subscribeMutation.reset();
                manualSourceMutation.reset();
                setAddOpen(true);
              }}
            >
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

      <section
        aria-label="信息流列表"
        className="lumi-pane-stream"
        style={{
          background: "var(--lumi-bg-surface)",
          borderRight: "1px solid var(--lumi-border)",
          overflowY: "auto",
          display: "flex",
          flexDirection: "column",
        }}
      >
        <header
          style={{
            padding: "12px 14px",
            borderBottom: "1px solid var(--lumi-border)",
            display: "flex",
            flexDirection: "column",
            gap: 8,
          }}
        >
          <div
            style={{
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
              gap: 8,
              flexWrap: "wrap",
            }}
          >
            <span style={{ fontSize: 13, fontWeight: 700 }}>快流筛选 ({filteredDocs.length})</span>
            <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
              <Button
                size="sm"
                disabled={refreshMutation.isPending}
                aria-busy={refreshMutation.isPending && refreshAction !== "all"}
                onClick={() => startRefresh("current")}
              >
                {refreshMutation.isPending && refreshAction !== "all" ? "刷新中…" : "刷新订阅"}
              </Button>
              {selectedSourceId ? (
                <Button
                  size="sm"
                  disabled={refreshMutation.isPending}
                  aria-busy={refreshMutation.isPending && refreshAction === "all"}
                  onClick={() => startRefresh("all")}
                >
                  {refreshMutation.isPending && refreshAction === "all" ? "刷新中…" : "刷新全部"}
                </Button>
              ) : null}
            </div>
          </div>
          {pageNotice ? (
            <StatusBanner
              tone={pageNotice.tone}
              message={pageNotice.message}
              onDismiss={() => setPageNotice(null)}
            />
          ) : null}
        </header>

        {filteredDocs.length === 0 ? (
          <div style={{ padding: 24, fontSize: 13, color: "var(--lumi-fg-muted)" }}>
            当前筛选条件下暂无条目。
          </div>
        ) : (
          filteredDocs.map((doc) => {
            const isSelected = activeDoc?.id === doc.id;
            return (
              <button
                key={doc.id}
                type="button"
                className="lumi-focusable"
                onClick={() => selectDocument(doc.id)}
                style={{
                  textAlign: "left",
                  padding: "14px",
                  border: "none",
                  borderBottom: "1px solid var(--lumi-border)",
                  background: isSelected ? "var(--lumi-accent-soft)" : "transparent",
                  color: "var(--lumi-fg-primary)",
                  cursor: "pointer",
                  display: "flex",
                  flexDirection: "column",
                  gap: 6,
                }}
              >
                <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                  {!doc.state.is_read ? (
                    <span
                      aria-label="未读"
                      style={{
                        width: 8,
                        height: 8,
                        borderRadius: "50%",
                        background: "var(--lumi-accent)",
                        flexShrink: 0,
                      }}
                    />
                  ) : null}
                  <span style={{ fontWeight: doc.state.is_read ? 500 : 700, fontSize: 14 }}>
                    {doc.title}
                  </span>
                </div>
                <div
                  style={{
                    fontSize: 12,
                    color: "var(--lumi-fg-secondary)",
                    display: "-webkit-box",
                    WebkitLineClamp: 2,
                    WebkitBoxOrient: "vertical",
                    overflow: "hidden",
                  }}
                >
                  {doc.summary}
                </div>
                <div style={{ fontSize: 11, color: "var(--lumi-fg-muted)", display: "flex", gap: 8 }}>
                  <span>{doc.kind === "library_item" ? "📚 书架馆藏" : "⚡ 快流条目"}</span>
                  {doc.state.is_starred ? <span>★ 已星标</span> : null}
                  {doc.state.read_later_at !== null ? <span>⏳ 稍后读</span> : null}
                </div>
              </button>
            );
          })
        )}
      </section>

      <main
        aria-label="精读阅读器"
        style={{
          background: "var(--lumi-bg-canvas)",
          overflowY: "auto",
          padding: "24px clamp(18px, 4vw, 56px)",
        }}
      >
        {!activeDoc ? (
          <div style={{ color: "var(--lumi-fg-muted)", fontSize: 14 }}>
            从左侧选择一篇文章或电子书章节开始阅读。
          </div>
        ) : (
          <article style={{ maxWidth: 700, margin: "0 auto" }}>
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
                onClick={() => setSentenceFocusMode(!sentenceFocusMode)}
              >
                {sentenceFocusMode ? "退出逐句专注" : "逐句专注模式"}
              </Button>
            </div>

            <h1 style={{ fontSize: 26, lineHeight: 1.35, margin: "0 0 8px" }}>{activeDoc.title}</h1>
            <div
              style={{
                fontSize: 13,
                color: "var(--lumi-fg-muted)",
                marginBottom: 24,
                display: "flex",
                flexWrap: "wrap",
                gap: 8,
                alignItems: "center",
              }}
            >
              <span>
                {activeDoc.author ? `${activeDoc.author} · ` : ""}
                坐标单元：{activeDoc.coordinates?.block_offsets.length ?? 1} 段 / {sentences.length} 句
                {activeDoc.canonical_url ? (
                  <>
                    {" · "}
                    <a
                      href={activeDoc.canonical_url}
                      target="_blank"
                      rel="noopener noreferrer"
                      style={{ color: "var(--lumi-accent)" }}
                    >
                      查看源网页
                    </a>
                  </>
                ) : null}
              </span>
              {activeDoc.has_extracted_content ? <Badge tone="accent">Readability 全文</Badge> : null}
            </div>

            {sentenceFocusMode && sentences.length > 0 ? (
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
                  逐句坐标 [0 : {activeSentenceIndex + 1} / {sentences.length}]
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
                      const anchor = sentenceAnchor(activeDoc, activeSentenceIndex, sentences.length);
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
                className="lumi-article-body"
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
                        [句 #{ann.start_sentence + 1}]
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

      <ModalDialog
        open={addOpen}
        onOpenChange={setAddOpen}
        title="新增订阅源与视图绑定"
        description="rss / atom / json_feed 会立即验证并拉取；其余类型只写入本地订阅关系"
      >
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (savingSubscription) return;
            const feedUrl = newSubUrl.trim();
            const title = newSubTitle.trim();
            if (!feedUrl) {
              setAddError("请填写源地址");
              return;
            }
            if (isLiveFeed) {
              setAddError(null);
              subscribeMutation.mutate({
                feed_url: feedUrl,
                title: title || null,
                folder: newSubFolder.trim() || "默认分组",
                view_mode: newSubView,
              });
              return;
            }
            if (!title) {
              setAddError("请填写源名称");
              return;
            }
            setAddError(null);
            const srcId = `src_${crypto.randomUUID()}`;
            const subId = `sub_${crypto.randomUUID()}`;
            manualSourceMutation.mutate([
              {
                op: "upsert_source",
                id: srcId,
                kind: newSubKind,
                title,
                site_url: null,
                feed_url: feedUrl,
              },
              {
                op: "upsert_subscription",
                id: subId,
                source_id: srcId,
                folder: newSubFolder.trim() || "默认分组",
                title_override: null,
                view_mode: newSubView,
                is_muted: false,
                is_paused: false,
                sort_order: snapshot.subscriptions.length + 1,
              },
            ]);
          }}
          style={{ display: "flex", flexDirection: "column", gap: 12 }}
        >
          <TextField
            label={isLiveFeed ? "源名称（选填）" : "源名称"}
            value={newSubTitle}
            onChange={(e) => setNewSubTitle(e.target.value)}
            placeholder={isLiveFeed ? "留空则自动探测 Feed 标题" : "例如：Rust Weekly / 少数派"}
            required={!isLiveFeed}
          />
          <TextField
            label="源地址（RSS / Atom / JSON / 网页目录 URL）"
            value={newSubUrl}
            onChange={(e) => setNewSubUrl(e.target.value)}
            placeholder="https://example.com/feed.xml"
            required
          />
          <TextField
            label="所属分组目录"
            value={newSubFolder}
            onChange={(e) => setNewSubFolder(e.target.value)}
          />
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
            {SOURCE_KINDS.map((kind) => (
              <Button
                key={kind}
                size="sm"
                variant={newSubKind === kind ? "primary" : "secondary"}
                onClick={() => setNewSubKind(kind)}
              >
                {kind}
              </Button>
            ))}
          </div>
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
            {VIEW_MODES.map((mode) => (
              <Button
                key={mode}
                size="sm"
                variant={newSubView === mode ? "primary" : "secondary"}
                onClick={() => setNewSubView(mode)}
              >
                视图: {mode}
              </Button>
            ))}
          </div>
          {addError ? <StatusBanner tone="danger" message={addError} /> : null}
          <Button type="submit" variant="primary" disabled={savingSubscription}>
            {savingSubscription
              ? isLiveFeed
                ? "正在验证并拉取订阅源…"
                : "正在保存…"
              : isLiveFeed
                ? "订阅并拉取"
                : "保存订阅"}
          </Button>
        </form>
      </ModalDialog>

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

function isLiveFeedKind(kind: SourceKind): boolean {
  return kind === "rss" || kind === "atom" || kind === "json_feed";
}

function sentenceAnchor(doc: DocumentView, sentenceIndex: number, sentenceCount: number): {
  chapter: number;
  blockIndex: number;
  cursor: {
    chapter_index: number;
    block_index: number;
    sentence_index: number;
    scroll_ratio: number;
  };
} {
  const blockIndex = resolveBlockIndexForSentence(doc.coordinates, sentenceIndex);
  const chapter = doc.coordinates?.chapter_index ?? 0;
  return {
    chapter,
    blockIndex,
    cursor: {
      chapter_index: chapter,
      block_index: blockIndex,
      sentence_index: sentenceIndex,
      scroll_ratio: sentenceIndex / Math.max(1, sentenceCount - 1),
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
  return "未知错误";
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
