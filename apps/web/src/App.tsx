import React, { useMemo, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type {
  BootstrapStatus,
  DocumentView,
  LumiTransport,
  SourceKind,
  ViewMode,
} from "@lumi/contracts";
import { Button, IconButton, ModalDialog, TextField } from "@lumi/ui";
import { sanitizeArticleHtml, sliceCoordinateSentences } from "./lib/sanitize";
import { useUiStore, type StreamFilter, type ThemeScheme } from "./store/ui-store";

export interface AppProps {
  transport: LumiTransport;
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
          无法加载系统状态：{bootstrapQuery.error instanceof Error ? bootstrapQuery.error.message : "未知错误"}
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
  const [noteDraft, setNoteDraft] = useState("");

  const [newSubTitle, setNewSubTitle] = useState("");
  const [newSubUrl, setNewSubUrl] = useState("");
  const [newSubFolder, setNewSubFolder] = useState("默认分组");
  const [newSubKind, setNewSubKind] = useState<SourceKind>("rss");
  const [newSubView, setNewSubView] = useState<ViewMode>("article");

  const workspaceQuery = useQuery({
    queryKey: ["workspace"],
    queryFn: () => transport.getWorkspace(),
  });

  const searchQuery = useQuery({
    queryKey: ["search", searchInput],
    queryFn: () => transport.search(searchInput),
    enabled: searchOpen && searchInput.trim().length > 0,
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
          读取工作台失败：{workspaceQuery.error instanceof Error ? workspaceQuery.error.message : "错误"}
        </p>
        <Button variant="primary" onClick={() => void workspaceQuery.refetch()}>
          重新加载
        </Button>
      </div>
    );
  }

  const unreadCount = snapshot.documents.filter((d) => !d.state.is_read).length;

  return (
    <div className="lumi-shell">
      {/* Pane 1: Sidebar */}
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
            <IconButton label="新增订阅源" onClick={() => setAddOpen(true)}>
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
              fontSize: 11,
              fontWeight: 700,
              color: "var(--lumi-fg-muted)",
              marginBottom: 6,
            }}
          >
            订阅关系 ({snapshot.subscriptions.length})
          </div>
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
                    style={{ justifyContent: "space-between" }}
                    onClick={() => setSelectedSubscriptionId(sub.id)}
                  >
                    <span style={{ overflow: "hidden", textOverflow: "ellipsis" }}>{label}</span>
                    <span style={{ fontSize: 11, opacity: 0.75 }}>{sub.view_mode}</span>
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
        </div>
      </aside>

      {/* Pane 2: Fast Stream Timeline */}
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
            fontSize: 13,
            fontWeight: 700,
            display: "flex",
            justifyContent: "space-between",
            alignItems: "center",
          }}
        >
          <span>快流筛选 ({filteredDocs.length})</span>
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

      {/* Pane 3: Calm Coordinate Reader */}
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
            {/* Reader Action Bar — strict set semantics */}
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

              <Button
                size="sm"
                variant={sentenceFocusMode ? "primary" : "secondary"}
                onClick={() => setSentenceFocusMode(!sentenceFocusMode)}
              >
                {sentenceFocusMode ? "退出逐句专注" : "逐句专注模式"}
              </Button>
            </div>

            <h1 style={{ fontSize: 26, lineHeight: 1.35, margin: "0 0 8px" }}>
              {activeDoc.title}
            </h1>
            <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)", marginBottom: 24 }}>
              {activeDoc.author ? `${activeDoc.author} · ` : ""}
              坐标单元：{activeDoc.coordinates?.block_offsets.length ?? 1} 段 /{" "}
              {sentences.length} 句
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
                    onClick={() => {
                      const next = Math.max(0, activeSentenceIndex - 1);
                      setActiveSentenceIndex(next);
                      commitMutation.mutate([
                        {
                          op: "set_document_state",
                          document_id: activeDoc.id,
                          is_read: null,
                          is_starred: null,
                          read_later: null,
                          progress_observed_at: Date.now(),
                          cursor: {
                            chapter_index: 0,
                            block_index: 0,
                            sentence_index: next,
                            scroll_ratio: next / Math.max(1, sentences.length - 1),
                          },
                        },
                      ]);
                    }}
                  >
                    ← 上一句
                  </Button>
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={activeSentenceIndex >= sentences.length - 1}
                    onClick={() => {
                      const next = Math.min(sentences.length - 1, activeSentenceIndex + 1);
                      setActiveSentenceIndex(next);
                      commitMutation.mutate([
                        {
                          op: "set_document_state",
                          document_id: activeDoc.id,
                          is_read: null,
                          is_starred: null,
                          read_later: null,
                          progress_observed_at: Date.now(),
                          cursor: {
                            chapter_index: 0,
                            block_index: 0,
                            sentence_index: next,
                            scroll_ratio: next / Math.max(1, sentences.length - 1),
                          },
                        },
                      ]);
                    }}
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
                      commitMutation.mutate([
                        {
                          op: "save_annotation",
                          id: `ann_${Date.now()}`,
                          document_id: activeDoc.id,
                          chapter_index: 0,
                          start_block: 0,
                          start_sentence: activeSentenceIndex,
                          end_block: 0,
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
                <h2 style={{ fontSize: 15, margin: 0 }}>
                  坐标划线与批注 ({docAnnotations.length})
                </h2>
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

      {/* Search Modal */}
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
                <div style={{ fontSize: 12, color: "var(--lumi-fg-secondary)" }}>
                  {hit.summary}
                </div>
              </div>
            </Button>
          ))}
        </div>
      </ModalDialog>

      {/* Add Subscription Modal */}
      <ModalDialog
        open={addOpen}
        onOpenChange={setAddOpen}
        title="新增订阅源与视图绑定"
        description="订阅源元数据（Source）与个人阅读视图（Subscription）解耦存储"
      >
        <form
          onSubmit={(e) => {
            e.preventDefault();
            const srcId = `src_${Date.now()}`;
            const subId = `sub_${Date.now()}`;
            commitMutation.mutate(
              [
                {
                  op: "upsert_source",
                  id: srcId,
                  kind: newSubKind,
                  title: newSubTitle.trim(),
                  site_url: null,
                  feed_url: newSubUrl.trim() || null,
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
              ],
              {
                onSuccess: () => {
                  setNewSubTitle("");
                  setNewSubUrl("");
                  setAddOpen(false);
                },
              },
            );
          }}
          style={{ display: "flex", flexDirection: "column", gap: 12 }}
        >
          <TextField
            label="源名称"
            value={newSubTitle}
            onChange={(e) => setNewSubTitle(e.target.value)}
            placeholder="例如：Rust Weekly / 少数派"
            required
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
            {(["rss", "website_cms", "xpath", "newsletter", "book"] as const).map((k) => (
              <Button
                key={k}
                size="sm"
                variant={newSubKind === k ? "primary" : "secondary"}
                onClick={() => setNewSubKind(k)}
              >
                {k}
              </Button>
            ))}
          </div>
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
            {(["article", "gallery", "social", "media", "briefing"] as const).map((vm) => (
              <Button
                key={vm}
                size="sm"
                variant={newSubView === vm ? "primary" : "secondary"}
                onClick={() => setNewSubView(vm)}
              >
                视图: {vm}
              </Button>
            ))}
          </div>
          <Button type="submit" variant="primary">
            保存订阅
          </Button>
        </form>
      </ModalDialog>

      {/* Admin Modal */}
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
