import React, { useEffect, useMemo, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type {
  AgentMessageView,
  AiProviderKind,
  CitationAnchor,
  CitationState,
  EgressScopeKind,
  FenceAnchorPolicy,
  FenceManifest,
  FenceSettings,
  FenceStrictness,
  KnowledgeEntityKind,
  LumiTransport,
  ReadingCursor,
} from "@lumi/contracts";
import {
  Badge,
  Button,
  CitationChip,
  DrawerDialog,
  SpoilerFenceBadge,
  StatusBanner,
  TextField,
} from "@lumi/ui";

export type ReadingAgentTab = "summary" | "cards" | "ask" | "settings";

export interface ReadingAgentDrawerProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  transport: LumiTransport;
  documentId: string | null;
  documentTitle?: string | null;
  maxCursor?: ReadingCursor | null;
  initialTab?: ReadingAgentTab;
  onJumpToCitation: (anchor: CitationAnchor) => void;
}

const DEFAULT_FENCE_SETTINGS: FenceSettings = {
  strictness: "sentence",
  anchor_policy: "follow_cursor",
  pinned_chapter: null,
  pinned_block: null,
  pinned_sentence: null,
  updated_at: 0,
};

const STRICTNESS_OPTIONS: readonly { value: FenceStrictness; label: string }[] = [
  { value: "sentence", label: "Sentence · 逐句" },
  { value: "block", label: "Block · 逐段" },
  { value: "chapter", label: "Chapter · 逐章" },
];

const ANCHOR_POLICY_OPTIONS: readonly { value: FenceAnchorPolicy; label: string }[] = [
  { value: "follow_cursor", label: "跟随当前阅读游标 (follow_cursor)" },
  { value: "session_high_water_mark", label: "会话最高水位线 (session_high_water_mark)" },
  { value: "pinned_cursor", label: "手动钉选上限坐标 (pinned_cursor)" },
];

const AI_PROVIDER_KIND_OPTIONS: readonly { value: AiProviderKind; label: string }[] = [
  { value: "local_deterministic", label: "Local Deterministic (离线)" },
  { value: "ollama", label: "Ollama (本地模型)" },
  { value: "open_ai_compatible", label: "OpenAI Compatible (BYOK)" },
  { value: "anthropic", label: "Anthropic (BYOK)" },
];

const EGRESS_SCOPE_OPTIONS: readonly { value: EgressScopeKind; label: string }[] = [
  { value: "document", label: "单篇文档 (document)" },
  { value: "source", label: "单个订阅源 (source)" },
  { value: "folder", label: "分组目录 (folder)" },
  { value: "all", label: "全部文档 (all)" },
];

const ENTITY_KIND_LABELS: Record<KnowledgeEntityKind, string> = {
  person: "人物",
  concept: "概念",
  term: "术语",
  place: "地点",
  work: "作品",
  org: "组织",
};

const CITATION_STATE_LABELS: Record<CitationState, string> = {
  verified: "已校验",
  drifted: "轻微漂移",
  out_of_fence: "越界拦截",
  unresolvable: "无法解析",
};

function errorText(err: unknown): string {
  if (err instanceof Error && err.message.trim()) return err.message;
  if (typeof err === "string" && err.trim()) return err;
  return "未知错误";
}

function parseOptionalNonNegInt(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const parsed = Number.parseInt(trimmed, 10);
  if (!Number.isSafeInteger(parsed) || parsed < 0) return null;
  return parsed;
}

function formatTime(epoch: number): string {
  if (!Number.isFinite(epoch) || epoch <= 0) return "";
  const ms = epoch > 1_000_000_000_000 ? epoch : epoch * 1000;
  return new Date(ms).toLocaleTimeString("zh-CN", {
    hour: "2-digit",
    minute: "2-digit",
  });
}

const selectStyle: React.CSSProperties = {
  minHeight: 38,
  padding: "6px 10px",
  borderRadius: "var(--lumi-radius-md)",
  border: "1px solid var(--lumi-border)",
  background: "var(--lumi-bg-surface)",
  color: "var(--lumi-fg-primary)",
  fontSize: 13,
};

export function ReadingAgentDrawer({
  open,
  onOpenChange,
  transport,
  documentId,
  documentTitle,
  maxCursor = null,
  initialTab = "summary",
  onJumpToCitation,
}: ReadingAgentDrawerProps): React.ReactElement {
  const queryClient = useQueryClient();
  const [activeTab, setActiveTab] = useState<ReadingAgentTab>(initialTab);
  const [includeFootnotes, setIncludeFootnotes] = useState(false);
  const [targetSentences, setTargetSentences] = useState(5);
  const [selectedProviderId, setSelectedProviderId] = useState<string>("");
  const [latestManifest, setLatestManifest] = useState<FenceManifest | null>(null);
  const [notice, setNotice] = useState<{
    tone: "info" | "success" | "warning" | "danger";
    message: string;
  } | null>(null);

  // Ask tab state
  const [activeThreadId, setActiveThreadId] = useState<string | null>(null);
  const [questionDraft, setQuestionDraft] = useState("");
  const [localMessages, setLocalMessages] = useState<AgentMessageView[]>([]);
  const [lastMatchedSpans, setLastMatchedSpans] = useState<number | null>(null);

  // Fence settings form state
  const [strictnessDraft, setStrictnessDraft] = useState<FenceStrictness>("sentence");
  const [anchorPolicyDraft, setAnchorPolicyDraft] = useState<FenceAnchorPolicy>("follow_cursor");
  const [pinnedChapter, setPinnedChapter] = useState("0");
  const [pinnedBlock, setPinnedBlock] = useState("0");
  const [pinnedSentence, setPinnedSentence] = useState("0");

  // AI provider form state
  const [providerName, setProviderName] = useState("");
  const [providerKind, setProviderKind] = useState<AiProviderKind>("ollama");
  const [providerEndpoint, setProviderEndpoint] = useState("http://127.0.0.1:11434");
  const [providerModel, setProviderModel] = useState("");
  const [providerApiKey, setProviderApiKey] = useState("");
  const [providerMaxChars, setProviderMaxChars] = useState("16000");
  const [providerAllowPrivate, setProviderAllowPrivate] = useState(true);
  const [providerEnabled, setProviderEnabled] = useState(true);

  // AI egress grant form state
  const [grantProviderId, setGrantProviderId] = useState("");
  const [grantScopeKind, setGrantScopeKind] = useState<EgressScopeKind>("document");
  const [grantScopeId, setGrantScopeId] = useState("");
  const [grantAllowMetadata, setGrantAllowMetadata] = useState(true);
  const [grantAllowBody, setGrantAllowBody] = useState(false);
  const [grantExpiresHours, setGrantExpiresHours] = useState("24");

  const canGetFence = typeof transport.getFenceSettings === "function";
  const canUpdateFence = typeof transport.updateFenceSettings === "function";
  const canSummarize = typeof transport.summarizeDocument === "function";
  const canCards = typeof transport.getCharacterCards === "function";
  const canAsk = typeof transport.askReadingAgent === "function";
  const canListThreads = typeof transport.listAgentThreads === "function";
  const canGetThread = typeof transport.getAgentThread === "function";
  const canListProviders = typeof transport.listAiProviders === "function";
  const canUpsertProvider = typeof transport.upsertAiProvider === "function";
  const canDeleteProvider = typeof transport.deleteAiProvider === "function";
  const canListGrants = typeof transport.listAiEgressGrants === "function";
  const canUpsertGrant = typeof transport.upsertAiEgressGrant === "function";
  const canDeleteGrant = typeof transport.deleteAiEgressGrant === "function";

  // Reset per-document ephemeral chat & manifest when document changes.
  useEffect(() => {
    setLatestManifest(null);
    setActiveThreadId(null);
    setLocalMessages([]);
    setLastMatchedSpans(null);
    setGrantScopeId(documentId ?? "");
  }, [documentId]);

  const fenceQuery = useQuery({
    queryKey: ["agent-fence-settings"],
    enabled: open && canGetFence,
    queryFn: () => {
      if (typeof transport.getFenceSettings !== "function") {
        return Promise.resolve(DEFAULT_FENCE_SETTINGS);
      }
      return transport.getFenceSettings();
    },
  });

  useEffect(() => {
    const data = fenceQuery.data;
    if (!data) return;
    setStrictnessDraft(data.strictness);
    setAnchorPolicyDraft(data.anchor_policy);
    setPinnedChapter(data.pinned_chapter !== null ? String(data.pinned_chapter) : "0");
    setPinnedBlock(data.pinned_block !== null ? String(data.pinned_block) : "0");
    setPinnedSentence(data.pinned_sentence !== null ? String(data.pinned_sentence) : "0");
  }, [fenceQuery.data]);

  const providersQuery = useQuery({
    queryKey: ["ai-providers"],
    enabled: open && canListProviders,
    queryFn: () => {
      if (typeof transport.listAiProviders !== "function") {
        return Promise.resolve([]);
      }
      return transport.listAiProviders();
    },
  });

  const grantsQuery = useQuery({
    queryKey: ["ai-egress-grants"],
    enabled: open && activeTab === "settings" && canListGrants,
    queryFn: () => {
      if (typeof transport.listAiEgressGrants !== "function") {
        return Promise.resolve([]);
      }
      return transport.listAiEgressGrants();
    },
  });

  const providerIdParam = selectedProviderId.trim() || null;

  const summaryQuery = useQuery({
    queryKey: [
      "agent-summary",
      documentId,
      targetSentences,
      includeFootnotes,
      providerIdParam,
      fenceQuery.data?.strictness ?? null,
      fenceQuery.data?.anchor_policy ?? null,
    ],
    enabled: open && activeTab === "summary" && Boolean(documentId) && canSummarize,
    queryFn: () => {
      if (!documentId || typeof transport.summarizeDocument !== "function") {
        return Promise.reject(new Error("当前环境未提供前情提要接口"));
      }
      return transport.summarizeDocument({
        document_id: documentId,
        target_sentences: targetSentences,
        include_footnotes: includeFootnotes,
        provider_id: providerIdParam,
        max_cursor: maxCursor,
      });
    },
  });

  useEffect(() => {
    if (summaryQuery.data?.manifest) {
      setLatestManifest(summaryQuery.data.manifest);
    }
  }, [summaryQuery.data]);

  const cardsQuery = useQuery({
    queryKey: [
      "agent-cards",
      documentId,
      includeFootnotes,
      fenceQuery.data?.strictness ?? null,
      fenceQuery.data?.anchor_policy ?? null,
    ],
    enabled: open && activeTab === "cards" && Boolean(documentId) && canCards,
    queryFn: () => {
      if (!documentId || typeof transport.getCharacterCards !== "function") {
        return Promise.reject(new Error("当前环境未提供人物/概念卡接口"));
      }
      return transport.getCharacterCards({
        document_id: documentId,
        max_cards: 12,
        include_footnotes: includeFootnotes,
        max_cursor: maxCursor,
      });
    },
  });

  useEffect(() => {
    if (cardsQuery.data?.manifest) {
      setLatestManifest(cardsQuery.data.manifest);
    }
  }, [cardsQuery.data]);

  const threadsQuery = useQuery({
    queryKey: ["agent-threads", documentId],
    enabled: open && activeTab === "ask" && Boolean(documentId) && canListThreads,
    queryFn: () => {
      if (typeof transport.listAgentThreads !== "function") {
        return Promise.resolve([]);
      }
      return transport.listAgentThreads(documentId ?? undefined);
    },
  });

  const threadDetailQuery = useQuery({
    queryKey: ["agent-thread-detail", activeThreadId],
    enabled: open && activeTab === "ask" && Boolean(activeThreadId) && canGetThread,
    queryFn: () => {
      if (!activeThreadId || typeof transport.getAgentThread !== "function") {
        return Promise.reject(new Error("thread unavailable"));
      }
      return transport.getAgentThread(activeThreadId);
    },
  });

  const displayedMessages = useMemo(() => {
    const remote = threadDetailQuery.data?.messages ?? [];
    if (remote.length === 0) return localMessages;
    const seen = new Set(remote.map((m) => m.id));
    const extras = localMessages.filter((m) => m.thread_id === activeThreadId && !seen.has(m.id));
    return [...remote, ...extras];
  }, [threadDetailQuery.data, localMessages, activeThreadId]);

  const updateFenceMutation = useMutation({
    mutationFn: (nextStrictness?: FenceStrictness) => {
      if (typeof transport.updateFenceSettings !== "function") {
        return Promise.reject(new Error("当前环境未提供围栏设置更新接口"));
      }
      const base = fenceQuery.data ?? DEFAULT_FENCE_SETTINGS;
      const strictness = nextStrictness ?? strictnessDraft;
      const anchorPolicy = nextStrictness ? base.anchor_policy : anchorPolicyDraft;
      return transport.updateFenceSettings({
        strictness,
        anchor_policy: anchorPolicy,
        pinned_chapter:
          anchorPolicy === "pinned_cursor"
            ? (parseOptionalNonNegInt(pinnedChapter) ?? base.pinned_chapter ?? 0)
            : null,
        pinned_block:
          anchorPolicy === "pinned_cursor"
            ? (parseOptionalNonNegInt(pinnedBlock) ?? base.pinned_block ?? 0)
            : null,
        pinned_sentence:
          anchorPolicy === "pinned_cursor"
            ? (parseOptionalNonNegInt(pinnedSentence) ?? base.pinned_sentence ?? 0)
            : null,
      });
    },
    onSuccess: (saved) => {
      queryClient.setQueryData(["agent-fence-settings"], saved);
      setStrictnessDraft(saved.strictness);
      setAnchorPolicyDraft(saved.anchor_policy);
      setNotice({ tone: "success", message: `防剧透围栏设置已更新（${saved.strictness}）` });
      void queryClient.invalidateQueries({ queryKey: ["agent-summary"] });
      void queryClient.invalidateQueries({ queryKey: ["agent-cards"] });
    },
    onError: (err) => {
      setNotice({ tone: "danger", message: errorText(err) });
    },
  });

  const askMutation = useMutation({
    mutationFn: (question: string) => {
      if (!documentId || typeof transport.askReadingAgent !== "function") {
        return Promise.reject(new Error("当前环境未提供防剧透问答接口"));
      }
      return transport.askReadingAgent({
        document_id: documentId,
        thread_id: activeThreadId,
        question,
        include_footnotes: includeFootnotes,
        provider_id: providerIdParam,
        max_cursor: maxCursor,
      });
    },
    onSuccess: (res, question) => {
      setActiveThreadId(res.thread.id);
      setLatestManifest(res.manifest);
      setLastMatchedSpans(res.matched_spans);
      const userMsg: AgentMessageView = {
        id: `local_user_${Date.now()}`,
        thread_id: res.thread.id,
        role: "user",
        content: question,
        citations: [],
        statements: [],
        created_at: Date.now(),
      };
      setLocalMessages((prev) => {
        const filtered = prev.filter((m) => m.id !== res.answer.id);
        return [...filtered, userMsg, res.answer];
      });
      setQuestionDraft("");
      void queryClient.invalidateQueries({ queryKey: ["agent-threads", documentId] });
      void queryClient.invalidateQueries({ queryKey: ["agent-thread-detail", res.thread.id] });
    },
    onError: (err) => {
      setNotice({ tone: "danger", message: errorText(err) });
    },
  });

  const upsertProviderMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.upsertAiProvider !== "function") {
        return Promise.reject(new Error("当前环境未提供 AI 模型配置接口"));
      }
      const trimmedName = providerName.trim();
      if (!trimmedName) {
        return Promise.reject(new Error("请填写模型提供方名称"));
      }
      return transport.upsertAiProvider({
        id: null,
        name: trimmedName,
        kind: providerKind,
        endpoint_url: providerEndpoint.trim() || null,
        model: providerModel.trim() || null,
        api_key: providerApiKey.length > 0 ? providerApiKey : null,
        allow_private_endpoint: providerAllowPrivate,
        enabled: providerEnabled,
        max_context_chars: parseOptionalNonNegInt(providerMaxChars),
      });
    },
    onSuccess: (saved) => {
      setProviderName("");
      setProviderApiKey("");
      if (!grantProviderId) setGrantProviderId(saved.id);
      setNotice({ tone: "success", message: `已保存 AI 模型提供方“${saved.name}”` });
      void queryClient.invalidateQueries({ queryKey: ["ai-providers"] });
    },
    onError: (err) => {
      setNotice({ tone: "danger", message: errorText(err) });
    },
  });

  const deleteProviderMutation = useMutation({
    mutationFn: (providerId: string) => {
      if (typeof transport.deleteAiProvider !== "function") {
        return Promise.reject(new Error("当前环境未提供删除 AI 模型接口"));
      }
      return transport.deleteAiProvider(providerId);
    },
    onSuccess: (_ok, providerId) => {
      if (selectedProviderId === providerId) setSelectedProviderId("");
      setNotice({ tone: "info", message: "已删除 AI 模型提供方" });
      void queryClient.invalidateQueries({ queryKey: ["ai-providers"] });
      void queryClient.invalidateQueries({ queryKey: ["ai-egress-grants"] });
    },
    onError: (err) => {
      setNotice({ tone: "danger", message: errorText(err) });
    },
  });

  const upsertGrantMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.upsertAiEgressGrant !== "function") {
        return Promise.reject(new Error("当前环境未提供 AI 外发授权接口"));
      }
      const targetProvider = grantProviderId.trim() || providersQuery.data?.[0]?.id || "";
      if (!targetProvider) {
        return Promise.reject(new Error("请先选择或添加一个 AI 模型提供方"));
      }
      return transport.upsertAiEgressGrant({
        provider_id: targetProvider,
        scope_kind: grantScopeKind,
        scope_id: grantScopeKind === "all" ? null : grantScopeId.trim() || null,
        allow_metadata: grantAllowMetadata,
        allow_body: grantAllowBody,
        expires_in_hours: parseOptionalNonNegInt(grantExpiresHours),
      });
    },
    onSuccess: () => {
      setNotice({ tone: "success", message: "已保存本地 AI 外发授权规则" });
      void queryClient.invalidateQueries({ queryKey: ["ai-egress-grants"] });
    },
    onError: (err) => {
      setNotice({ tone: "danger", message: errorText(err) });
    },
  });

  const deleteGrantMutation = useMutation({
    mutationFn: (grantId: string) => {
      if (typeof transport.deleteAiEgressGrant !== "function") {
        return Promise.reject(new Error("当前环境未提供撤销外发授权接口"));
      }
      return transport.deleteAiEgressGrant(grantId);
    },
    onSuccess: () => {
      setNotice({ tone: "info", message: "已撤销该条 AI 外发授权" });
      void queryClient.invalidateQueries({ queryKey: ["ai-egress-grants"] });
    },
    onError: (err) => {
      setNotice({ tone: "danger", message: errorText(err) });
    },
  });

  const activeManifest =
    latestManifest ?? summaryQuery.data?.manifest ?? cardsQuery.data?.manifest ?? null;
  const activeStrictness: FenceStrictness =
    fenceQuery.data?.strictness ?? strictnessDraft;
  const providers = providersQuery.data ?? [];

  return (
    <DrawerDialog
      open={open}
      onOpenChange={onOpenChange}
      title="伴读伙伴 · 防剧透阅读助手"
      description={
        documentTitle
          ? `当前文档：《${documentTitle}》 · 仅检索已读围栏内的文本片段；点击引用不会标记已读或推进游标。`
          : "仅检索已读围栏内的文本片段；点击引用不会标记已读或推进游标。"
      }
      width={560}
    >
      <SpoilerFenceBadge manifest={activeManifest} strictnessFallback={activeStrictness} />

      <div
        style={{
          display: "flex",
          flexWrap: "wrap",
          alignItems: "center",
          gap: 8,
          fontSize: 12,
        }}
      >
        <label style={{ display: "inline-flex", alignItems: "center", gap: 6 }}>
          <span style={{ color: "var(--lumi-fg-secondary)", fontWeight: 600 }}>严格度</span>
          <select
            aria-label="围栏严格度"
            value={activeStrictness}
            disabled={!canUpdateFence || updateFenceMutation.isPending}
            onChange={(event) => {
              const next = event.target.value as FenceStrictness;
              setStrictnessDraft(next);
              if (canUpdateFence) {
                updateFenceMutation.mutate(next);
              }
            }}
            style={selectStyle}
          >
            {STRICTNESS_OPTIONS.map((opt) => (
              <option key={opt.value} value={opt.value}>
                {opt.label}
              </option>
            ))}
          </select>
        </label>

        {providers.length > 0 ? (
          <label style={{ display: "inline-flex", alignItems: "center", gap: 6 }}>
            <span style={{ color: "var(--lumi-fg-secondary)", fontWeight: 600 }}>引擎</span>
            <select
              aria-label="伴读推理引擎"
              value={selectedProviderId}
              onChange={(event) => setSelectedProviderId(event.target.value)}
              style={selectStyle}
            >
              <option value="">离线 TextRank (local_deterministic)</option>
              {providers.map((p) => (
                <option key={p.id} value={p.id} disabled={!p.enabled}>
                  {p.name} ({p.kind})
                </option>
              ))}
            </select>
          </label>
        ) : null}

        <label
          style={{
            display: "inline-flex",
            alignItems: "center",
            gap: 6,
            color: "var(--lumi-fg-secondary)",
          }}
        >
          <input
            type="checkbox"
            checked={includeFootnotes}
            onChange={(event) => setIncludeFootnotes(event.target.checked)}
          />
          纳入关联脚注
        </label>
      </div>

      <div
        role="tablist"
        aria-label="伴读伙伴功能切换"
        style={{ display: "flex", flexWrap: "wrap", gap: 6 }}
      >
        {(
          [
            ["summary", "前情提要 Story So Far"],
            ["cards", "人物/概念卡 Cards"],
            ["ask", "防剧透问答 Ask"],
            ["settings", "围栏与模型设置 Fence & AI"],
          ] as const satisfies readonly [ReadingAgentTab, string][]
        ).map(([tabKey, label]) => (
          <Button
            key={tabKey}
            size="sm"
            role="tab"
            aria-selected={activeTab === tabKey}
            variant={activeTab === tabKey ? "primary" : "secondary"}
            onClick={() => setActiveTab(tabKey)}
          >
            {label}
          </Button>
        ))}
      </div>

      {notice ? (
        <StatusBanner
          tone={notice.tone}
          message={notice.message}
          onDismiss={() => setNotice(null)}
        />
      ) : null}

      {activeTab === "summary" ? (
        <section
          role="tabpanel"
          aria-label="前情提要"
          style={{ display: "flex", flexDirection: "column", gap: 12 }}
        >
          {!documentId ? (
            <StatusBanner tone="info" message="请先在阅读器中选择一篇文章或电子书章节。" />
          ) : !canSummarize ? (
            <StatusBanner tone="warning" message="当前环境未提供前情提要接口。" />
          ) : (
            <>
              <div
                style={{
                  display: "flex",
                  flexWrap: "wrap",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 8,
                }}
              >
                <label style={{ display: "inline-flex", alignItems: "center", gap: 6, fontSize: 12 }}>
                  <span>目标句数</span>
                  <select
                    aria-label="摘要目标句数"
                    value={targetSentences}
                    onChange={(event) =>
                      setTargetSentences(Number.parseInt(event.target.value, 10) || 5)
                    }
                    style={selectStyle}
                  >
                    <option value={3}>3 句（精简）</option>
                    <option value={5}>5 句（标准）</option>
                    <option value={8}>8 句（详尽）</option>
                  </select>
                </label>
                <Button
                  size="sm"
                  variant="primary"
                  disabled={summaryQuery.isFetching}
                  onClick={() => void summaryQuery.refetch()}
                >
                  {summaryQuery.isFetching ? "生成中…" : "刷新离线摘要"}
                </Button>
              </div>

              {summaryQuery.isError ? (
                <StatusBanner tone="danger" message={errorText(summaryQuery.error)} />
              ) : summaryQuery.isLoading ? (
                <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>
                  正在基于已读围栏生成 TextRank 摘要…
                </div>
              ) : summaryQuery.data ? (
                <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
                  <div
                    style={{
                      display: "flex",
                      alignItems: "center",
                      justifyContent: "space-between",
                      fontSize: 11,
                      color: "var(--lumi-fg-muted)",
                    }}
                  >
                    <span>提供方：{summaryQuery.data.provider_id}</span>
                    <span>共 {summaryQuery.data.statements.length} 条带引用陈述</span>
                  </div>
                  {summaryQuery.data.statements.length === 0 ? (
                    <div
                      style={{
                        padding: 14,
                        borderRadius: "var(--lumi-radius-md)",
                        border: "1px solid var(--lumi-border)",
                        background: "var(--lumi-bg-surface)",
                        fontSize: 13,
                        color: "var(--lumi-fg-secondary)",
                      }}
                    >
                      当前围栏内暂无可总结的已读文本。请推进阅读游标或在“围栏与模型设置”中钉选坐标。
                    </div>
                  ) : (
                    summaryQuery.data.statements.map((stmt, idx) => (
                      <div
                        key={idx}
                        style={{
                          padding: 12,
                          borderRadius: "var(--lumi-radius-md)",
                          border: "1px solid var(--lumi-border)",
                          background: "var(--lumi-bg-surface)",
                          display: "flex",
                          flexDirection: "column",
                          gap: 8,
                        }}
                      >
                        <p style={{ margin: 0, fontSize: 14, lineHeight: 1.6 }}>{stmt.text}</p>
                        <div style={{ display: "flex", flexWrap: "wrap", gap: 6, alignItems: "center" }}>
                          <Badge
                            tone={
                              stmt.state === "verified"
                                ? "success"
                                : stmt.state === "drifted"
                                  ? "warning"
                                  : "danger"
                            }
                          >
                            {CITATION_STATE_LABELS[stmt.state]}
                          </Badge>
                          {stmt.anchors.map((anchor, aIdx) => (
                            <CitationChip
                              key={`${anchor.document_id}-${anchor.chapter_index}-${anchor.block_index}-${anchor.sentence_index}-${aIdx}`}
                              anchor={anchor}
                              state={stmt.state}
                              onSelect={() => onJumpToCitation(anchor)}
                            />
                          ))}
                        </div>
                      </div>
                    ))
                  )}
                </div>
              ) : null}
            </>
          )}
        </section>
      ) : null}

      {activeTab === "cards" ? (
        <section
          role="tabpanel"
          aria-label="人物与概念卡"
          style={{ display: "flex", flexDirection: "column", gap: 12 }}
        >
          {!documentId ? (
            <StatusBanner tone="info" message="请先选择一篇文章或电子书章节。" />
          ) : !canCards ? (
            <StatusBanner tone="warning" message="当前环境未提供人物/概念卡接口。" />
          ) : (
            <>
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 8,
                }}
              >
                <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>
                  {cardsQuery.data && cardsQuery.data.proposals_created > 0
                    ? `本次新生成 ${cardsQuery.data.proposals_created} 条待确认知识提案`
                    : "仅统计已读围栏内出现过的人物、概念与术语"}
                </div>
                <Button
                  size="sm"
                  disabled={cardsQuery.isFetching}
                  onClick={() => void cardsQuery.refetch()}
                >
                  {cardsQuery.isFetching ? "提取中…" : "刷新卡片"}
                </Button>
              </div>

              {cardsQuery.isError ? (
                <StatusBanner tone="danger" message={errorText(cardsQuery.error)} />
              ) : cardsQuery.isLoading ? (
                <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>
                  正在提取已读围栏内的人物与概念卡…
                </div>
              ) : (cardsQuery.data?.cards.length ?? 0) === 0 ? (
                <div
                  style={{
                    padding: 14,
                    borderRadius: "var(--lumi-radius-md)",
                    border: "1px solid var(--lumi-border)",
                    background: "var(--lumi-bg-surface)",
                    fontSize: 13,
                    color: "var(--lumi-fg-secondary)",
                  }}
                >
                  当前已读围栏内尚未识别到高频人物或核心概念。
                </div>
              ) : (
                <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
                  {cardsQuery.data?.cards.map((card) => (
                    <article
                      key={`${card.entity_kind}-${card.canonical_name}`}
                      style={{
                        padding: 12,
                        borderRadius: "var(--lumi-radius-md)",
                        border: "1px solid var(--lumi-border)",
                        background: "var(--lumi-bg-surface)",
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
                        <strong style={{ fontSize: 14 }}>{card.canonical_name}</strong>
                        <div style={{ display: "flex", gap: 6, alignItems: "center" }}>
                          <Badge tone="accent">{ENTITY_KIND_LABELS[card.entity_kind]}</Badge>
                          <Badge tone="neutral">提及 {card.mentions} 次</Badge>
                        </div>
                      </div>
                      <p style={{ margin: 0, fontSize: 13, lineHeight: 1.55, color: "var(--lumi-fg-secondary)" }}>
                        {card.summary}
                      </p>
                      {card.co_occurring_names.length > 0 ? (
                        <div style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>
                          共现关联：{card.co_occurring_names.join("、")}
                        </div>
                      ) : null}
                      {card.anchors.length > 0 ? (
                        <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
                          {card.anchors.map((anchor, aIdx) => (
                            <CitationChip
                              key={`${anchor.document_id}-${anchor.chapter_index}-${anchor.block_index}-${anchor.sentence_index}-${aIdx}`}
                              anchor={anchor}
                              onSelect={() => onJumpToCitation(anchor)}
                            />
                          ))}
                        </div>
                      ) : null}
                    </article>
                  ))}
                </div>
              )}
            </>
          )}
        </section>
      ) : null}

      {activeTab === "ask" ? (
        <section
          role="tabpanel"
          aria-label="防剧透问答"
          style={{ display: "flex", flexDirection: "column", gap: 12 }}
        >
          {!documentId ? (
            <StatusBanner tone="info" message="请先选择一篇文章或电子书章节后再提问。" />
          ) : !canAsk ? (
            <StatusBanner tone="warning" message="当前环境未提供防剧透问答接口。" />
          ) : (
            <>
              <div
                style={{
                  display: "flex",
                  flexWrap: "wrap",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 8,
                }}
              >
                {(threadsQuery.data?.length ?? 0) > 0 ? (
                  <select
                    aria-label="历史问答会话"
                    value={activeThreadId ?? ""}
                    onChange={(event) => {
                      const next = event.target.value || null;
                      setActiveThreadId(next);
                      if (!next) setLocalMessages([]);
                    }}
                    style={{ ...selectStyle, flex: 1, minWidth: 160 }}
                  >
                    <option value="">新建对话线程</option>
                    {threadsQuery.data?.map((thread) => (
                      <option key={thread.id} value={thread.id}>
                        {thread.title} ({thread.message_count} 条)
                      </option>
                    ))}
                  </select>
                ) : (
                  <span style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>
                    所有回答均通过 OutputFenceGuard 与引用校验
                  </span>
                )}
                {activeThreadId ? (
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => {
                      setActiveThreadId(null);
                      setLocalMessages([]);
                      setLastMatchedSpans(null);
                    }}
                  >
                    新建对话
                  </Button>
                ) : null}
              </div>

              {lastMatchedSpans !== null ? (
                <div style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>
                  最近回答命中 {lastMatchedSpans} 条围栏内证据片段
                </div>
              ) : null}

              <div
                aria-label="问答消息记录"
                style={{
                  display: "flex",
                  flexDirection: "column",
                  gap: 10,
                  minHeight: 160,
                  maxHeight: 360,
                  overflowY: "auto",
                  padding: 10,
                  borderRadius: "var(--lumi-radius-md)",
                  border: "1px solid var(--lumi-border)",
                  background: "var(--lumi-bg-subtle)",
                }}
              >
                {displayedMessages.length === 0 ? (
                  <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)", textAlign: "center", padding: "24px 8px" }}>
                    输入关于已读内容的问题，例如：“到目前为止主角做了什么决定？”
                  </div>
                ) : (
                  displayedMessages.map((msg) => {
                    const isUser = msg.role === "user";
                    return (
                      <div
                        key={msg.id}
                        style={{
                          alignSelf: isUser ? "flex-end" : "stretch",
                          maxWidth: isUser ? "88%" : "100%",
                          padding: "10px 12px",
                          borderRadius: "var(--lumi-radius-md)",
                          border: isUser
                            ? "1px solid var(--lumi-accent)"
                            : "1px solid var(--lumi-border)",
                          background: isUser ? "var(--lumi-accent-soft)" : "var(--lumi-bg-surface)",
                          display: "flex",
                          flexDirection: "column",
                          gap: 6,
                        }}
                      >
                        <div
                          style={{
                            display: "flex",
                            justifyContent: "space-between",
                            fontSize: 11,
                            color: "var(--lumi-fg-muted)",
                          }}
                        >
                          <span>{isUser ? "你" : "伴读伙伴"}</span>
                          <span>{formatTime(msg.created_at)}</span>
                        </div>
                        {msg.statements.length > 0 ? (
                          <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                            {msg.statements.map((stmt, sIdx) => (
                              <div key={sIdx} style={{ display: "flex", flexDirection: "column", gap: 4 }}>
                                <p style={{ margin: 0, fontSize: 13, lineHeight: 1.55 }}>
                                  {stmt.text}
                                </p>
                                {stmt.anchors.length > 0 ? (
                                  <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
                                    {stmt.anchors.map((anchor, aIdx) => (
                                      <CitationChip
                                        key={`${anchor.document_id}-${anchor.chapter_index}-${anchor.block_index}-${anchor.sentence_index}-${aIdx}`}
                                        anchor={anchor}
                                        state={stmt.state}
                                        onSelect={() => onJumpToCitation(anchor)}
                                      />
                                    ))}
                                  </div>
                                ) : null}
                              </div>
                            ))}
                          </div>
                        ) : (
                          <>
                            <p style={{ margin: 0, fontSize: 13, lineHeight: 1.55, whiteSpace: "pre-wrap" }}>
                              {msg.content}
                            </p>
                            {msg.citations.length > 0 ? (
                              <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
                                {msg.citations.map((anchor, aIdx) => (
                                  <CitationChip
                                    key={`${anchor.document_id}-${anchor.chapter_index}-${anchor.block_index}-${anchor.sentence_index}-${aIdx}`}
                                    anchor={anchor}
                                    onSelect={() => onJumpToCitation(anchor)}
                                  />
                                ))}
                              </div>
                            ) : null}
                          </>
                        )}
                      </div>
                    );
                  })
                )}
              </div>

              <form
                onSubmit={(event) => {
                  event.preventDefault();
                  const trimmed = questionDraft.trim();
                  if (!trimmed || askMutation.isPending) return;
                  setNotice(null);
                  askMutation.mutate(trimmed);
                }}
                style={{ display: "flex", flexDirection: "column", gap: 8 }}
              >
                <TextField
                  label="防剧透提问"
                  value={questionDraft}
                  onChange={(event) => setQuestionDraft(event.target.value)}
                  placeholder="仅基于当前已读围栏回答…"
                />
                <Button
                  type="submit"
                  variant="primary"
                  disabled={askMutation.isPending || questionDraft.trim().length === 0}
                >
                  {askMutation.isPending ? "正在围栏内检索…" : "发送提问"}
                </Button>
              </form>
            </>
          )}
        </section>
      ) : null}

      {activeTab === "settings" ? (
        <section
          role="tabpanel"
          aria-label="围栏与模型设置"
          style={{ display: "flex", flexDirection: "column", gap: 16 }}
        >
          <StatusBanner
            tone="info"
            message="围栏策略、BYOK 模型密钥与 AI 外发授权均存储在本地运维表，永不通过 domain_events 同步。"
          />

          <form
            onSubmit={(event) => {
              event.preventDefault();
              if (!canUpdateFence || updateFenceMutation.isPending) return;
              updateFenceMutation.mutate(undefined);
            }}
            style={{
              display: "flex",
              flexDirection: "column",
              gap: 10,
              padding: 12,
              borderRadius: "var(--lumi-radius-md)",
              border: "1px solid var(--lumi-border)",
              background: "var(--lumi-bg-surface)",
            }}
          >
            <h3 style={{ margin: 0, fontSize: 14 }}>防剧透围栏策略</h3>
            <label style={{ display: "flex", flexDirection: "column", gap: 6, fontSize: 12, fontWeight: 600 }}>
              围栏严格度
              <select
                aria-label="设置围栏严格度"
                value={strictnessDraft}
                onChange={(event) => setStrictnessDraft(event.target.value as FenceStrictness)}
                style={selectStyle}
              >
                {STRICTNESS_OPTIONS.map((opt) => (
                  <option key={opt.value} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </label>
            <label style={{ display: "flex", flexDirection: "column", gap: 6, fontSize: 12, fontWeight: 600 }}>
              游标锚定策略
              <select
                aria-label="游标锚定策略"
                value={anchorPolicyDraft}
                onChange={(event) => setAnchorPolicyDraft(event.target.value as FenceAnchorPolicy)}
                style={selectStyle}
              >
                {ANCHOR_POLICY_OPTIONS.map((opt) => (
                  <option key={opt.value} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </label>
            {anchorPolicyDraft === "pinned_cursor" ? (
              <div style={{ display: "grid", gridTemplateColumns: "repeat(3, 1fr)", gap: 8 }}>
                <TextField
                  label="钉选章 (0-based)"
                  type="number"
                  min={0}
                  value={pinnedChapter}
                  onChange={(event) => setPinnedChapter(event.target.value)}
                />
                <TextField
                  label="钉选段 (0-based)"
                  type="number"
                  min={0}
                  value={pinnedBlock}
                  onChange={(event) => setPinnedBlock(event.target.value)}
                />
                <TextField
                  label="钉选句 (0-based)"
                  type="number"
                  min={0}
                  value={pinnedSentence}
                  onChange={(event) => setPinnedSentence(event.target.value)}
                />
              </div>
            ) : null}
            <Button
              type="submit"
              size="sm"
              variant="primary"
              disabled={!canUpdateFence || updateFenceMutation.isPending}
            >
              {updateFenceMutation.isPending ? "保存中…" : "保存围栏策略"}
            </Button>
          </form>

          <div
            style={{
              display: "flex",
              flexDirection: "column",
              gap: 10,
              padding: 12,
              borderRadius: "var(--lumi-radius-md)",
              border: "1px solid var(--lumi-border)",
              background: "var(--lumi-bg-surface)",
            }}
          >
            <h3 style={{ margin: 0, fontSize: 14 }}>BYOK / Ollama 模型提供方 ({providers.length})</h3>
            {providers.length === 0 ? (
              <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>
                尚未配置外部或 Ollama 模型，当前默认使用离线 deterministic 引擎。
              </div>
            ) : (
              <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                {providers.map((provider) => (
                  <div
                    key={provider.id}
                    style={{
                      display: "flex",
                      alignItems: "center",
                      justifyContent: "space-between",
                      gap: 8,
                      padding: 8,
                      borderRadius: "var(--lumi-radius-sm)",
                      border: "1px solid var(--lumi-border)",
                      background: "var(--lumi-bg-subtle)",
                      fontSize: 12,
                    }}
                  >
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontWeight: 700, display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
                        <span>{provider.name}</span>
                        <Badge tone="neutral">{provider.kind}</Badge>
                        {provider.has_secret ? <Badge tone="success">已存密钥</Badge> : null}
                        {!provider.enabled ? <Badge tone="warning">已停用</Badge> : null}
                      </div>
                      <div style={{ fontSize: 11, color: "var(--lumi-fg-muted)", wordBreak: "break-all" }}>
                        {provider.model ?? "默认模型"} · {provider.endpoint_url ?? "本地"} · 上限{" "}
                        {provider.max_context_chars} 字
                      </div>
                      {provider.last_error ? (
                        <div style={{ fontSize: 11, color: "var(--lumi-danger)" }}>
                          {provider.last_error}
                        </div>
                      ) : null}
                    </div>
                    {canDeleteProvider ? (
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={deleteProviderMutation.isPending}
                        onClick={() => deleteProviderMutation.mutate(provider.id)}
                      >
                        删除
                      </Button>
                    ) : null}
                  </div>
                ))}
              </div>
            )}

            {canUpsertProvider ? (
              <form
                onSubmit={(event) => {
                  event.preventDefault();
                  if (upsertProviderMutation.isPending) return;
                  upsertProviderMutation.mutate();
                }}
                style={{
                  display: "flex",
                  flexDirection: "column",
                  gap: 8,
                  borderTop: "1px solid var(--lumi-border)",
                  paddingTop: 10,
                }}
              >
                <TextField
                  label="提供方名称"
                  value={providerName}
                  onChange={(event) => setProviderName(event.target.value)}
                  placeholder="例如：本机 Ollama Qwen"
                />
                <label style={{ display: "flex", flexDirection: "column", gap: 4, fontSize: 12, fontWeight: 600 }}>
                  接口类型
                  <select
                    aria-label="模型接口类型"
                    value={providerKind}
                    onChange={(event) => setProviderKind(event.target.value as AiProviderKind)}
                    style={selectStyle}
                  >
                    {AI_PROVIDER_KIND_OPTIONS.map((opt) => (
                      <option key={opt.value} value={opt.value}>
                        {opt.label}
                      </option>
                    ))}
                  </select>
                </label>
                <TextField
                  label="端点 URL"
                  value={providerEndpoint}
                  onChange={(event) => setProviderEndpoint(event.target.value)}
                  placeholder="http://127.0.0.1:11434"
                />
                <TextField
                  label="模型 ID"
                  value={providerModel}
                  onChange={(event) => setProviderModel(event.target.value)}
                  placeholder="qwen2.5:7b / gpt-4o-mini"
                />
                <TextField
                  label="API Key（可选，加密存储于本地）"
                  type="password"
                  value={providerApiKey}
                  onChange={(event) => setProviderApiKey(event.target.value)}
                  autoComplete="new-password"
                />
                <TextField
                  label="单次最大上下文字符"
                  type="number"
                  min={500}
                  value={providerMaxChars}
                  onChange={(event) => setProviderMaxChars(event.target.value)}
                />
                <label style={{ display: "flex", alignItems: "center", gap: 6, fontSize: 12 }}>
                  <input
                    type="checkbox"
                    checked={providerAllowPrivate}
                    onChange={(event) => setProviderAllowPrivate(event.target.checked)}
                  />
                  允许本机 / 局域网端点（SSRF 白名单）
                </label>
                <label style={{ display: "flex", alignItems: "center", gap: 6, fontSize: 12 }}>
                  <input
                    type="checkbox"
                    checked={providerEnabled}
                    onChange={(event) => setProviderEnabled(event.target.checked)}
                  />
                  启用该提供方
                </label>
                <Button type="submit" size="sm" disabled={upsertProviderMutation.isPending}>
                  {upsertProviderMutation.isPending ? "保存中…" : "添加 / 保存模型提供方"}
                </Button>
              </form>
            ) : null}
          </div>

          <div
            style={{
              display: "flex",
              flexDirection: "column",
              gap: 10,
              padding: 12,
              borderRadius: "var(--lumi-radius-md)",
              border: "1px solid var(--lumi-border)",
              background: "var(--lumi-bg-surface)",
            }}
          >
            <h3 style={{ margin: 0, fontSize: 14 }}>
              AI 数据外发授权 ({grantsQuery.data?.length ?? 0})
            </h3>
            {(grantsQuery.data?.length ?? 0) === 0 ? (
              <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>
                默认禁止向外部模型发送正文。请按需为指定模型与范围授予外发权限。
              </div>
            ) : (
              <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                {grantsQuery.data?.map((grant) => (
                  <div
                    key={grant.grant_id}
                    style={{
                      display: "flex",
                      alignItems: "center",
                      justifyContent: "space-between",
                      gap: 8,
                      padding: 8,
                      borderRadius: "var(--lumi-radius-sm)",
                      border: "1px solid var(--lumi-border)",
                      background: "var(--lumi-bg-subtle)",
                      fontSize: 12,
                    }}
                  >
                    <div>
                      <div style={{ fontWeight: 600 }}>
                        {grant.provider_id} · {grant.scope_kind}:{grant.scope_id || "*"}
                      </div>
                      <div style={{ display: "flex", gap: 6, marginTop: 4 }}>
                        {grant.allow_metadata ? <Badge tone="neutral">允许元数据</Badge> : null}
                        {grant.allow_body ? (
                          <Badge tone="warning">允许围栏正文</Badge>
                        ) : (
                          <Badge tone="success">禁止正文</Badge>
                        )}
                      </div>
                    </div>
                    {canDeleteGrant ? (
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={deleteGrantMutation.isPending}
                        onClick={() => deleteGrantMutation.mutate(grant.grant_id)}
                      >
                        撤销
                      </Button>
                    ) : null}
                  </div>
                ))}
              </div>
            )}

            {canUpsertGrant ? (
              <form
                onSubmit={(event) => {
                  event.preventDefault();
                  if (upsertGrantMutation.isPending) return;
                  upsertGrantMutation.mutate();
                }}
                style={{
                  display: "flex",
                  flexDirection: "column",
                  gap: 8,
                  borderTop: "1px solid var(--lumi-border)",
                  paddingTop: 10,
                }}
              >
                <label style={{ display: "flex", flexDirection: "column", gap: 4, fontSize: 12, fontWeight: 600 }}>
                  目标提供方
                  <select
                    aria-label="授权目标提供方"
                    value={grantProviderId || providers[0]?.id || ""}
                    onChange={(event) => setGrantProviderId(event.target.value)}
                    style={selectStyle}
                  >
                    {providers.length === 0 ? <option value="">请先添加模型提供方</option> : null}
                    {providers.map((p) => (
                      <option key={p.id} value={p.id}>
                        {p.name} ({p.id})
                      </option>
                    ))}
                  </select>
                </label>
                <label style={{ display: "flex", flexDirection: "column", gap: 4, fontSize: 12, fontWeight: 600 }}>
                  授权范围类型
                  <select
                    aria-label="外发授权范围类型"
                    value={grantScopeKind}
                    onChange={(event) => setGrantScopeKind(event.target.value as EgressScopeKind)}
                    style={selectStyle}
                  >
                    {EGRESS_SCOPE_OPTIONS.map((opt) => (
                      <option key={opt.value} value={opt.value}>
                        {opt.label}
                      </option>
                    ))}
                  </select>
                </label>
                {grantScopeKind !== "all" ? (
                  <TextField
                    label="范围标识 ID（文档 / 源 / 分组）"
                    value={grantScopeId}
                    onChange={(event) => setGrantScopeId(event.target.value)}
                    placeholder={documentId ?? "输入 ID"}
                  />
                ) : null}
                <TextField
                  label="有效期（小时，留空永久）"
                  type="number"
                  min={1}
                  value={grantExpiresHours}
                  onChange={(event) => setGrantExpiresHours(event.target.value)}
                />
                <label style={{ display: "flex", alignItems: "center", gap: 6, fontSize: 12 }}>
                  <input
                    type="checkbox"
                    checked={grantAllowMetadata}
                    onChange={(event) => setGrantAllowMetadata(event.target.checked)}
                  />
                  允许发送标题与元数据
                </label>
                <label style={{ display: "flex", alignItems: "center", gap: 6, fontSize: 12 }}>
                  <input
                    type="checkbox"
                    checked={grantAllowBody}
                    onChange={(event) => setGrantAllowBody(event.target.checked)}
                  />
                  允许发送围栏内正文片段
                </label>
                <Button
                  type="submit"
                  size="sm"
                  disabled={providers.length === 0 || upsertGrantMutation.isPending}
                >
                  {upsertGrantMutation.isPending ? "保存中…" : "授予外发权限"}
                </Button>
              </form>
            ) : null}
          </div>
        </section>
      ) : null}
    </DrawerDialog>
  );
}
