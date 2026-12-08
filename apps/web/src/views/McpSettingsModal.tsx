import React, { useEffect, useMemo, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type {
  BackupManifestV1,
  BackupVerifyReport,
  CreateMcpTokenResponse,
  LumiTransport,
  McpAccessScope,
  RuntimeHabitat,
} from "@lumi/contracts";
import { Badge, Button, ModalDialog, StatusBanner, TextField } from "@lumi/ui";

export type McpSettingsTab = "tokens" | "cli" | "skill" | "backup";

export interface McpSettingsModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  transport: LumiTransport;
  habitat: RuntimeHabitat;
  serverOrigin?: string;
  initialTab?: McpSettingsTab;
}

const SCOPE_META: Record<
  McpAccessScope,
  { label: string; shortLabel: string; description: string; tone: "success" | "warning" }
> = {
  read_fenced_only: {
    label: "ReadFencedOnly（仅防剧透只读 · 强制本地确定性）",
    shortLabel: "ReadFencedOnly",
    description: "仅允许读取防剧透围栏内上下文、知识图谱与简报，禁止任何写入与远端模型调用。",
    tone: "success",
  },
  read_and_propose: {
    label: "ReadAndPropose（防剧透只读 + 提交待确认提案）",
    shortLabel: "ReadAndPropose",
    description: "允许额外调用 lumi_submit_proposal 提交待确认提案；仍需人工在知识图谱中点击“确认入库”。",
    tone: "warning",
  },
};

const SAFE_BACKUP_NAME_RE = /^[A-Za-z0-9_-]{1,64}$/;

function errorText(err: unknown): string {
  if (err instanceof Error && err.message.trim()) return err.message;
  if (typeof err === "string" && err.trim()) return err;
  return "未知错误";
}

function formatEpochTime(epoch: number | null | undefined): string {
  if (epoch == null || !Number.isFinite(epoch) || epoch <= 0) return "—";
  const ms = epoch > 1_000_000_000_000 ? epoch : epoch * 1000;
  return new Date(ms).toLocaleString("zh-CN", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
}

function resolveOrigin(override?: string): string {
  if (override && override.trim()) return override.trim().replace(/\/+$/, "");
  if (typeof window !== "undefined" && window.location?.origin && window.location.origin !== "null") {
    return window.location.origin.replace(/\/+$/, "");
  }
  return "https://rss.example.com";
}

async function copyText(text: string): Promise<boolean> {
  try {
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fall through to manual copy notice.
  }
  return false;
}

function downloadMarkdown(filename: string, content: string): void {
  try {
    if (typeof URL.createObjectURL !== "function") return;
    const blob = new Blob([content], { type: "text/markdown;charset=utf-8" });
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
    // Non-fatal in headless/jsdom environments.
  }
}

const selectStyle: React.CSSProperties = {
  minHeight: 44,
  padding: "8px 10px",
  borderRadius: "var(--lumi-radius-md)",
  border: "1px solid var(--lumi-border)",
  background: "var(--lumi-bg-surface)",
  color: "var(--lumi-fg-primary)",
  fontSize: 13,
};

const codeBlockStyle: React.CSSProperties = {
  margin: 0,
  padding: 12,
  maxHeight: 280,
  overflow: "auto",
  borderRadius: "var(--lumi-radius-md)",
  border: "1px solid var(--lumi-border)",
  background: "var(--lumi-bg-subtle)",
  color: "var(--lumi-fg-primary)",
  fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
  fontSize: 12,
  lineHeight: 1.5,
  whiteSpace: "pre-wrap",
  wordBreak: "break-word",
};

export function McpSettingsModal({
  open,
  onOpenChange,
  transport,
  habitat,
  serverOrigin,
  initialTab,
}: McpSettingsModalProps): React.ReactElement {
  const queryClient = useQueryClient();
  const isServer = habitat === "server";
  const defaultTab: McpSettingsTab = initialTab ?? (isServer ? "tokens" : "cli");
  const [activeTab, setActiveTab] = useState<McpSettingsTab>(defaultTab);

  // Server PAT form state
  const [tokenLabel, setTokenLabel] = useState("");
  const [tokenScope, setTokenScope] = useState<McpAccessScope>("read_fenced_only");
  const [tokenExpiryDays, setTokenExpiryDays] = useState("90");
  const [mintedToken, setMintedToken] = useState<CreateMcpTokenResponse | null>(null);

  // CLI stdio snippet state
  const [localDbPath, setLocalDbPath] = useState("/path/to/lumi.sqlite");
  const [cliReadOnly, setCliReadOnly] = useState(true);

  // Backup state
  const [selfCheckReport, setSelfCheckReport] = useState<BackupVerifyReport | null>(null);
  const [backupName, setBackupName] = useState(
    () => `lumi-backup-${new Date().toISOString().slice(0, 10)}`,
  );
  const [localBackupManifest, setLocalBackupManifest] = useState<BackupManifestV1 | null>(null);
  const [localVerifyReport, setLocalVerifyReport] = useState<BackupVerifyReport | null>(null);

  const [notice, setNotice] = useState<{
    tone: "info" | "success" | "warning" | "danger";
    message: string;
  } | null>(null);

  // Clear one-time plaintext token whenever the dialog closes.
  useEffect(() => {
    if (!open) {
      setMintedToken(null);
    }
  }, [open]);

  const canListTokens = isServer && typeof transport.listMcpTokens === "function";
  const canCreateToken = isServer && typeof transport.createMcpToken === "function";
  const canRevokeToken = isServer && typeof transport.revokeMcpToken === "function";
  const canRevokeAll = isServer && typeof transport.revokeAllMcpTokens === "function";
  const canGetSkill = typeof transport.getMcpSkillMarkdown === "function";
  const canSelfCheck = typeof transport.runBackupSelfCheck === "function";
  const canLocalBackup =
    !isServer && typeof transport.createLocalBackup === "function";
  const canVerifyLocalBackup =
    !isServer && typeof transport.verifyLocalBackup === "function";

  const tokensQuery = useQuery({
    queryKey: ["mcp-tokens"],
    enabled: open && activeTab === "tokens" && canListTokens,
    queryFn: () => {
      if (typeof transport.listMcpTokens !== "function") {
        return Promise.resolve([]);
      }
      return transport.listMcpTokens();
    },
  });

  const skillQuery = useQuery({
    queryKey: ["mcp-skill-markdown"],
    enabled: open && activeTab === "skill" && canGetSkill,
    queryFn: () => {
      if (typeof transport.getMcpSkillMarkdown !== "function") {
        return Promise.reject(new Error("当前环境未提供 SKILL.md 接口"));
      }
      return transport.getMcpSkillMarkdown();
    },
  });

  const createTokenMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.createMcpToken !== "function") {
        return Promise.reject(new Error("当前环境未提供 MCP 令牌签发接口"));
      }
      const label = tokenLabel.trim();
      if (!label) {
        return Promise.reject(new Error("请填写令牌标签（例如 Claude Desktop）。"));
      }
      const trimmedDays = tokenExpiryDays.trim();
      let expires_in_days: number | null = 90;
      if (trimmedDays) {
        const parsed = Number.parseInt(trimmedDays, 10);
        if (!Number.isSafeInteger(parsed) || parsed < 1 || parsed > 365) {
          return Promise.reject(new Error("令牌有效期必须是 1 至 365 之间的整数天。"));
        }
        expires_in_days = parsed;
      }
      return transport.createMcpToken({
        label,
        scope: tokenScope,
        expires_in_days,
      });
    },
    onSuccess: (res) => {
      setMintedToken(res);
      setTokenLabel("");
      setNotice({
        tone: "success",
        message: `已签发 MCP 令牌“${res.token.label}”（${SCOPE_META[res.token.scope].shortLabel}）。明文令牌仅显示这一次，请立即复制保存。`,
      });
      void queryClient.invalidateQueries({ queryKey: ["mcp-tokens"] });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const revokeTokenMutation = useMutation({
    mutationFn: (tokenId: string) => {
      if (typeof transport.revokeMcpToken !== "function") {
        return Promise.reject(new Error("当前环境未提供 MCP 令牌吊销接口"));
      }
      return transport.revokeMcpToken(tokenId);
    },
    onSuccess: () => {
      setNotice({ tone: "info", message: "已吊销该 MCP 访问令牌。" });
      void queryClient.invalidateQueries({ queryKey: ["mcp-tokens"] });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const revokeAllMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.revokeAllMcpTokens !== "function") {
        return Promise.reject(new Error("当前环境未提供全部吊销接口"));
      }
      return transport.revokeAllMcpTokens();
    },
    onSuccess: (count) => {
      setMintedToken(null);
      setNotice({ tone: "warning", message: `已吊销当前账号下全部 ${count} 个活跃 MCP 令牌。` });
      void queryClient.invalidateQueries({ queryKey: ["mcp-tokens"] });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const selfCheckMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.runBackupSelfCheck !== "function") {
        return Promise.reject(new Error("当前环境未提供热备份自检接口"));
      }
      return transport.runBackupSelfCheck();
    },
    onSuccess: (report) => {
      setSelfCheckReport(report);
      setNotice({
        tone: report.ok ? "success" : "danger",
        message: report.ok
          ? `在线热备份自检通过（seq #${report.head_seq}，校验 ${report.verified_blobs} 个 CAS Blob，耗时 ${report.elapsed_ms} ms）。`
          : "在线热备份自检未通过，请检查报告详情。",
      });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const createLocalBackupMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.createLocalBackup !== "function") {
        return Promise.reject(new Error("仅桌面本地模式支持命名目录热备份"));
      }
      const trimmed = backupName.trim();
      if (!SAFE_BACKUP_NAME_RE.test(trimmed)) {
        return Promise.reject(
          new Error("备份名称仅允许字母、数字、下划线与连字符（1–64 字符，禁止点与路径分隔符）。"),
        );
      }
      return transport.createLocalBackup(trimmed);
    },
    onSuccess: (manifest) => {
      setLocalBackupManifest(manifest);
      setNotice({
        tone: "success",
        message: `已创建本地热备份（seq #${manifest.head_seq}，${manifest.documents_count} 篇文档，${manifest.blobs.length} 个 Blob）。`,
      });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const verifyLocalBackupMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.verifyLocalBackup !== "function") {
        return Promise.reject(new Error("仅桌面本地模式支持命名目录备份校验"));
      }
      const trimmed = backupName.trim();
      if (!SAFE_BACKUP_NAME_RE.test(trimmed)) {
        return Promise.reject(
          new Error("备份名称仅允许字母、数字、下划线与连字符（1–64 字符，禁止点与路径分隔符）。"),
        );
      }
      return transport.verifyLocalBackup(trimmed);
    },
    onSuccess: (report) => {
      setLocalVerifyReport(report);
      setNotice({
        tone: report.ok ? "success" : "danger",
        message: report.ok
          ? `本地备份校验通过（SHA-256 完整，校验 ${report.verified_blobs} 个 Blob）。`
          : "本地备份校验失败。",
      });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const origin = resolveOrigin(serverOrigin);
  const mcpEndpointUrl = `${origin}/api/v1/mcp`;
  const effectiveTokenForSnippet = mintedToken?.plaintext_token ?? "<YOUR_LUMI_MCP_TOKEN>";

  const httpConfigSnippet = useMemo(
    () =>
      JSON.stringify(
        {
          mcpServers: {
            lumirss: {
              url: mcpEndpointUrl,
              transport: "http",
              headers: {
                Authorization: `Bearer ${effectiveTokenForSnippet}`,
              },
            },
          },
        },
        null,
        2,
      ),
    [mcpEndpointUrl, effectiveTokenForSnippet],
  );

  const normalizedDbPath = localDbPath.trim() || "/path/to/lumi.sqlite";
  const cliCommand = cliReadOnly
    ? `lumi mcp serve --db ${normalizedDbPath} --read-only`
    : `lumi mcp serve --db ${normalizedDbPath}`;

  const stdioConfigSnippet = useMemo(() => {
    const args = ["mcp", "serve", "--db", normalizedDbPath];
    if (cliReadOnly) args.push("--read-only");
    return JSON.stringify(
      {
        mcpServers: {
          "lumirss-local": {
            command: "lumi",
            args,
          },
        },
      },
      null,
      2,
    );
  }, [normalizedDbPath, cliReadOnly]);

  const handleCopy = async (label: string, text: string): Promise<void> => {
    const ok = await copyText(text);
    setNotice({
      tone: ok ? "success" : "info",
      message: ok ? `已复制${label}到剪贴板。` : `当前环境禁止自动写入剪贴板，请手动选中复制${label}。`,
    });
  };

  const tokens = tokensQuery.data ?? [];
  const activeTokenCount = tokens.filter(
    (t) => t.revoked_at === null && t.expires_at > Date.now(),
  ).length;

  return (
    <ModalDialog
      open={open}
      onOpenChange={onOpenChange}
      title="MCP 服务与在线热备份"
      description="所有 MCP 工具均通过 ScopedFencedView 强制执行防剧透围栏隔离，永不暴露未读剧透内容，且外部提案必须经人工确认入库。"
      maxWidth={820}
    >
      <div style={{ display: "flex", flexDirection: "column", gap: 14 }}>
        <div
          role="tablist"
          aria-label="MCP 与备份标签页"
          style={{ display: "flex", gap: 6, flexWrap: "wrap" }}
        >
          {isServer ? (
            <Button
              size="sm"
              role="tab"
              aria-selected={activeTab === "tokens"}
              variant={activeTab === "tokens" ? "primary" : "secondary"}
              onClick={() => setActiveTab("tokens")}
            >
              MCP 访问令牌 ({activeTokenCount})
            </Button>
          ) : null}
          <Button
            size="sm"
            role="tab"
            aria-selected={activeTab === "cli"}
            variant={activeTab === "cli" ? "primary" : "secondary"}
            onClick={() => setActiveTab("cli")}
          >
            {isServer ? "客户端接入配置" : "本地 stdio 配置"}
          </Button>
          <Button
            size="sm"
            role="tab"
            aria-selected={activeTab === "skill"}
            variant={activeTab === "skill" ? "primary" : "secondary"}
            onClick={() => setActiveTab("skill")}
          >
            SKILL.md 指南
          </Button>
          <Button
            size="sm"
            role="tab"
            aria-selected={activeTab === "backup"}
            variant={activeTab === "backup" ? "primary" : "secondary"}
            onClick={() => setActiveTab("backup")}
          >
            在线热备份自检
          </Button>
        </div>

        {notice ? (
          <StatusBanner
            tone={notice.tone}
            message={notice.message}
            onDismiss={() => setNotice(null)}
          />
        ) : null}

        {isServer && activeTab === "tokens" ? (
          <section
            role="tabpanel"
            aria-label="MCP 访问令牌管理"
            style={{ display: "flex", flexDirection: "column", gap: 12 }}
          >
            <StatusBanner
              tone="info"
              message="POST /api/v1/mcp 仅接受 Authorization: Bearer lumi_mcp_... 令牌认证（拒绝浏览器 Cookie），限流 60 次/分钟，拒绝 JSON-RPC 批处理数组。"
            />

            {mintedToken ? (
              <div
                role="status"
                aria-label="新签发的一次性 MCP 明文令牌"
                style={{
                  padding: 14,
                  borderRadius: "var(--lumi-radius-md)",
                  border: "1px solid var(--lumi-accent)",
                  background: "var(--lumi-accent-soft)",
                  display: "flex",
                  flexDirection: "column",
                  gap: 10,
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
                  <strong style={{ fontSize: 13 }}>
                    一次性明文令牌（仅显示这一次，服务端仅存 SHA-256 哈希）：
                  </strong>
                  <div style={{ display: "flex", gap: 6 }}>
                    <Button
                      size="sm"
                      variant="primary"
                      onClick={() => void handleCopy("MCP 明文令牌", mintedToken.plaintext_token)}
                    >
                      复制令牌
                    </Button>
                    <Button size="sm" variant="ghost" onClick={() => setMintedToken(null)}>
                      我已保存
                    </Button>
                  </div>
                </div>
                <code
                  data-testid="mcp-plaintext-token"
                  style={{
                    display: "block",
                    padding: "8px 10px",
                    borderRadius: "var(--lumi-radius-sm)",
                    background: "var(--lumi-bg-surface)",
                    border: "1px solid var(--lumi-border)",
                    fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
                    fontSize: 12,
                    wordBreak: "break-all",
                    userSelect: "all",
                  }}
                >
                  {mintedToken.plaintext_token}
                </code>
                <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", flexWrap: "wrap", gap: 6 }}>
                  <span style={{ fontSize: 12, fontWeight: 600 }}>
                    claude_desktop_config.json / HTTP /api/v1/mcp 配置片段：
                  </span>
                  <Button
                    size="sm"
                    onClick={() => void handleCopy("HTTP MCP 配置", httpConfigSnippet)}
                  >
                    复制 HTTP 配置
                  </Button>
                </div>
                <pre aria-label="带新令牌的 HTTP MCP 配置" style={codeBlockStyle}>
                  {httpConfigSnippet}
                </pre>
              </div>
            ) : null}

            <form
              onSubmit={(event) => {
                event.preventDefault();
                if (createTokenMutation.isPending) return;
                setNotice(null);
                createTokenMutation.mutate();
              }}
              style={{
                padding: 12,
                borderRadius: "var(--lumi-radius-md)",
                border: "1px solid var(--lumi-border)",
                background: "var(--lumi-bg-surface)",
                display: "flex",
                flexDirection: "column",
                gap: 10,
              }}
            >
              <h3 style={{ margin: 0, fontSize: 14 }}>签发新的作用域 MCP 令牌 (PAT)</h3>
              <div
                style={{
                  display: "grid",
                  gridTemplateColumns: "repeat(auto-fit, minmax(200px, 1fr))",
                  gap: 10,
                }}
              >
                <TextField
                  label="令牌标签"
                  value={tokenLabel}
                  onChange={(event) => setTokenLabel(event.target.value)}
                  placeholder="例如：Claude Desktop / Cursor"
                  required
                />
                <label
                  style={{
                    display: "flex",
                    flexDirection: "column",
                    gap: 6,
                    fontSize: 13,
                    fontWeight: 600,
                    color: "var(--lumi-fg-secondary)",
                  }}
                >
                  权限范围 (Scope)
                  <select
                    aria-label="MCP 权限范围"
                    value={tokenScope}
                    onChange={(event) => setTokenScope(event.target.value as McpAccessScope)}
                    style={selectStyle}
                  >
                    <option value="read_fenced_only">{SCOPE_META.read_fenced_only.label}</option>
                    <option value="read_and_propose">{SCOPE_META.read_and_propose.label}</option>
                  </select>
                </label>
                <TextField
                  label="有效期（天，1–365）"
                  type="number"
                  min={1}
                  max={365}
                  value={tokenExpiryDays}
                  onChange={(event) => setTokenExpiryDays(event.target.value)}
                  required
                />
              </div>
              <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>
                {SCOPE_META[tokenScope].description}
              </div>
              <div>
                <Button
                  type="submit"
                  size="sm"
                  variant="primary"
                  disabled={!canCreateToken || createTokenMutation.isPending}
                >
                  {createTokenMutation.isPending ? "签发中…" : "签发 MCP 令牌"}
                </Button>
              </div>
            </form>

            <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
              <div
                style={{
                  display: "flex",
                  justifyContent: "space-between",
                  alignItems: "center",
                  gap: 8,
                  flexWrap: "wrap",
                }}
              >
                <h3 style={{ margin: 0, fontSize: 14 }}>已签发令牌 ({tokens.length})</h3>
                {canRevokeAll && activeTokenCount > 0 ? (
                  <Button
                    size="sm"
                    variant="danger"
                    disabled={revokeAllMutation.isPending}
                    onClick={() => revokeAllMutation.mutate()}
                  >
                    {revokeAllMutation.isPending ? "吊销中…" : "吊销全部令牌"}
                  </Button>
                ) : null}
              </div>

              {!canListTokens ? (
                <StatusBanner tone="warning" message="当前环境未提供 MCP 令牌列表接口。" />
              ) : tokensQuery.isError ? (
                <StatusBanner tone="danger" message={errorText(tokensQuery.error)} />
              ) : tokensQuery.isLoading ? (
                <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>正在加载令牌列表…</div>
              ) : tokens.length === 0 ? (
                <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>
                  尚未签发任何 MCP 访问令牌。
                </div>
              ) : (
                tokens.map((tok) => {
                  const isRevoked = tok.revoked_at !== null;
                  const isExpired = !isRevoked && tok.expires_at <= Date.now();
                  const scopeMeta = SCOPE_META[tok.scope];
                  return (
                    <div
                      key={tok.id}
                      style={{
                        padding: 12,
                        borderRadius: "var(--lumi-radius-md)",
                        border: "1px solid var(--lumi-border)",
                        background: isRevoked ? "var(--lumi-bg-subtle)" : "var(--lumi-bg-surface)",
                        display: "flex",
                        justifyContent: "space-between",
                        alignItems: "flex-start",
                        gap: 10,
                        flexWrap: "wrap",
                      }}
                    >
                      <div
                        style={{
                          flex: "1 1 260px",
                          minWidth: 0,
                          display: "flex",
                          flexDirection: "column",
                          gap: 4,
                        }}
                      >
                        <div style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
                          <strong style={{ fontSize: 13 }}>{tok.label}</strong>
                          <Badge tone={scopeMeta.tone}>{scopeMeta.shortLabel}</Badge>
                          <Badge tone={isRevoked ? "danger" : isExpired ? "warning" : "success"}>
                            {isRevoked ? "已吊销" : isExpired ? "已过期" : "有效"}
                          </Badge>
                        </div>
                        <div
                          style={{
                            fontSize: 11,
                            color: "var(--lumi-fg-muted)",
                            fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
                          }}
                        >
                          前缀: {tok.token_prefix} · ID: {tok.id}
                        </div>
                        <div style={{ fontSize: 11, color: "var(--lumi-fg-secondary)" }}>
                          创建：{formatEpochTime(tok.created_at)} · 到期：
                          {formatEpochTime(tok.expires_at)} · 最近使用：
                          {tok.last_used_at ? formatEpochTime(tok.last_used_at) : "尚未使用"}
                          {isRevoked ? ` · 吊销于：${formatEpochTime(tok.revoked_at)}` : ""}
                        </div>
                      </div>
                      {canRevokeToken && !isRevoked ? (
                        <Button
                          size="sm"
                          variant="danger"
                          disabled={revokeTokenMutation.isPending}
                          onClick={() => revokeTokenMutation.mutate(tok.id)}
                        >
                          吊销
                        </Button>
                      ) : null}
                    </div>
                  );
                })
              )}
            </div>
          </section>
        ) : null}

        {activeTab === "cli" ? (
          <section
            role="tabpanel"
            aria-label="MCP 客户端配置"
            style={{ display: "flex", flexDirection: "column", gap: 12 }}
          >
            {!isServer ? (
              <StatusBanner
                tone="info"
                message="桌面本地模式 (desktop_local) 无需多租户 HTTP 令牌：直接通过无头 CLI `lumi mcp serve` 以本地 stdio 管道接入 Claude Desktop / Cursor / OpenClaw。"
              />
            ) : null}

            <div
              style={{
                padding: 12,
                borderRadius: "var(--lumi-radius-md)",
                border: "1px solid var(--lumi-border)",
                background: "var(--lumi-bg-surface)",
                display: "flex",
                flexDirection: "column",
                gap: 10,
              }}
            >
              <h3 style={{ margin: 0, fontSize: 14 }}>CLI stdio 本地接入配置</h3>
              <TextField
                label="本地 lumi.sqlite 路径"
                value={localDbPath}
                onChange={(event) => setLocalDbPath(event.target.value)}
                placeholder="/path/to/lumi.sqlite"
                style={{ fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace" }}
              />
              <label style={{ display: "inline-flex", alignItems: "center", gap: 8, fontSize: 13, minHeight: 36 }}>
                <input
                  type="checkbox"
                  checked={cliReadOnly}
                  onChange={(event) => setCliReadOnly(event.target.checked)}
                />
                启用 --read-only（推荐：强制 ReadFencedOnly，零写入）
              </label>
              <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                <span style={{ fontSize: 12, fontWeight: 600 }}>命令行启动</span>
                <Button size="sm" onClick={() => void handleCopy("CLI 启动命令", cliCommand)}>
                  复制命令
                </Button>
              </div>
              <pre aria-label="lumi mcp serve 命令" style={codeBlockStyle}>
                {cliCommand}
              </pre>
              <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                <span style={{ fontSize: 12, fontWeight: 600 }}>
                  claude_desktop_config.json (stdio)
                </span>
                <Button
                  size="sm"
                  onClick={() => void handleCopy("stdio JSON 配置", stdioConfigSnippet)}
                >
                  复制 stdio 配置
                </Button>
              </div>
              <pre aria-label="stdio claude_desktop_config.json 片段" style={codeBlockStyle}>
                {stdioConfigSnippet}
              </pre>
            </div>

            {isServer ? (
              <div
                style={{
                  padding: 12,
                  borderRadius: "var(--lumi-radius-md)",
                  border: "1px solid var(--lumi-border)",
                  background: "var(--lumi-bg-surface)",
                  display: "flex",
                  flexDirection: "column",
                  gap: 10,
                }}
              >
                <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                  <h3 style={{ margin: 0, fontSize: 14 }}>
                    自托管 HTTP MCP 接入 ({mcpEndpointUrl})
                  </h3>
                  <Button
                    size="sm"
                    onClick={() => void handleCopy("HTTP MCP 配置", httpConfigSnippet)}
                  >
                    复制 HTTP 配置
                  </Button>
                </div>
                <pre aria-label="HTTP claude_desktop_config.json 片段" style={codeBlockStyle}>
                  {httpConfigSnippet}
                </pre>
              </div>
            ) : null}
          </section>
        ) : null}

        {activeTab === "skill" ? (
          <section
            role="tabpanel"
            aria-label="MCP SKILL.md 指南"
            style={{ display: "flex", flexDirection: "column", gap: 10 }}
          >
            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
              <span style={{ fontSize: 13, fontWeight: 600 }}>
                内置 Agent 接入说明书 (SKILL.md)
              </span>
              <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                <Button
                  size="sm"
                  disabled={!canGetSkill || skillQuery.isFetching}
                  onClick={() => void skillQuery.refetch()}
                >
                  {skillQuery.isFetching ? "刷新中…" : "刷新"}
                </Button>
                <Button
                  size="sm"
                  variant="primary"
                  disabled={!skillQuery.data}
                  onClick={() => {
                    if (skillQuery.data) {
                      void handleCopy("SKILL.md", skillQuery.data);
                    }
                  }}
                >
                  复制 SKILL.md
                </Button>
                <Button
                  size="sm"
                  disabled={!skillQuery.data}
                  onClick={() => {
                    if (skillQuery.data) {
                      downloadMarkdown("SKILL.md", skillQuery.data);
                    }
                  }}
                >
                  下载 SKILL.md
                </Button>
              </div>
            </div>
            {!canGetSkill ? (
              <StatusBanner tone="warning" message="当前环境未提供 SKILL.md 接口。" />
            ) : skillQuery.isError ? (
              <StatusBanner tone="danger" message={errorText(skillQuery.error)} />
            ) : skillQuery.isLoading ? (
              <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>
                正在加载内置 SKILL.md…
              </div>
            ) : (
              <pre aria-label="MCP SKILL.md 预览" style={{ ...codeBlockStyle, maxHeight: 380 }}>
                {skillQuery.data ?? ""}
              </pre>
            )}
          </section>
        ) : null}

        {activeTab === "backup" ? (
          <section
            role="tabpanel"
            aria-label="在线热备份自检"
            style={{ display: "flex", flexDirection: "column", gap: 12 }}
          >
            <div
              style={{
                padding: 12,
                borderRadius: "var(--lumi-radius-md)",
                border: "1px solid var(--lumi-border)",
                background: "var(--lumi-bg-surface)",
                display: "flex",
                flexDirection: "column",
                gap: 10,
              }}
            >
              <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                <div>
                  <h3 style={{ margin: 0, fontSize: 14 }}>非阻塞在线热备份自检</h3>
                  <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)", marginTop: 2 }}>
                    使用独立只读 SQLite 连接执行 VACUUM INTO + CAS 共享 GC 锁 + 防御性 SHA-256 完整性校验。
                  </div>
                </div>
                <Button
                  size="sm"
                  variant="primary"
                  disabled={!canSelfCheck || selfCheckMutation.isPending}
                  onClick={() => {
                    setNotice(null);
                    selfCheckMutation.mutate();
                  }}
                >
                  {selfCheckMutation.isPending ? "自检中…" : "运行热备份自检"}
                </Button>
              </div>
              {selfCheckReport ? <BackupVerifyCard report={selfCheckReport} /> : null}
            </div>

            {!isServer && (canLocalBackup || canVerifyLocalBackup) ? (
              <div
                style={{
                  padding: 12,
                  borderRadius: "var(--lumi-radius-md)",
                  border: "1px solid var(--lumi-border)",
                  background: "var(--lumi-bg-surface)",
                  display: "flex",
                  flexDirection: "column",
                  gap: 10,
                }}
              >
                <h3 style={{ margin: 0, fontSize: 14 }}>桌面端本地快照目录</h3>
                <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>
                  快照严格限定保存在应用数据目录 <code>backups/&lt;名称&gt;</code> 内。
                </div>
                <TextField
                  label="备份目录名称"
                  value={backupName}
                  onChange={(event) => setBackupName(event.target.value)}
                  placeholder="lumi-backup-2026-12-08"
                />
                <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                  {canLocalBackup ? (
                    <Button
                      size="sm"
                      variant="primary"
                      disabled={createLocalBackupMutation.isPending || !backupName.trim()}
                      onClick={() => {
                        setNotice(null);
                        createLocalBackupMutation.mutate();
                      }}
                    >
                      {createLocalBackupMutation.isPending ? "备份中…" : "创建本地热备份"}
                    </Button>
                  ) : null}
                  {canVerifyLocalBackup ? (
                    <Button
                      size="sm"
                      disabled={verifyLocalBackupMutation.isPending || !backupName.trim()}
                      onClick={() => {
                        setNotice(null);
                        verifyLocalBackupMutation.mutate();
                      }}
                    >
                      {verifyLocalBackupMutation.isPending ? "校验中…" : "校验本地备份"}
                    </Button>
                  ) : null}
                </div>
                {localBackupManifest ? (
                  <div
                    style={{
                      padding: 10,
                      borderRadius: "var(--lumi-radius-sm)",
                      border: "1px solid var(--lumi-border)",
                      background: "var(--lumi-bg-subtle)",
                      fontSize: 12,
                      display: "flex",
                      flexDirection: "column",
                      gap: 4,
                    }}
                  >
                    <div style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
                      <Badge tone="success">格式 v{localBackupManifest.format_version}</Badge>
                      <span>应用 v{localBackupManifest.app_version}</span>
                      <span>seq #{localBackupManifest.head_seq}</span>
                    </div>
                    <div>
                      事件 {localBackupManifest.events_count} · 文档{" "}
                      {localBackupManifest.documents_count} · SQLite{" "}
                      {formatBytes(localBackupManifest.sqlite_byte_length)} · Blobs{" "}
                      {localBackupManifest.blobs.length}
                    </div>
                    <div
                      style={{
                        fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
                        fontSize: 11,
                        color: "var(--lumi-fg-muted)",
                        wordBreak: "break-all",
                      }}
                    >
                      sqlite_sha256: {localBackupManifest.sqlite_sha256}
                    </div>
                  </div>
                ) : null}
                {localVerifyReport ? <BackupVerifyCard report={localVerifyReport} /> : null}
              </div>
            ) : null}
          </section>
        ) : null}
      </div>
    </ModalDialog>
  );
}

function BackupVerifyCard({ report }: { report: BackupVerifyReport }): React.ReactElement {
  return (
    <dl
      aria-label="热备份校验报告"
      style={{
        margin: 0,
        padding: 10,
        borderRadius: "var(--lumi-radius-sm)",
        border: "1px solid var(--lumi-border)",
        background: "var(--lumi-bg-subtle)",
        display: "grid",
        gridTemplateColumns: "repeat(auto-fit, minmax(150px, 1fr))",
        gap: "8px 12px",
        fontSize: 12,
      }}
    >
      <div>
        <dt style={{ color: "var(--lumi-fg-muted)", fontWeight: 600 }}>校验结果</dt>
        <dd style={{ margin: "2px 0 0" }}>
          <Badge tone={report.ok ? "success" : "danger"}>{report.ok ? "OK · 通过" : "失败"}</Badge>
        </dd>
      </div>
      <div>
        <dt style={{ color: "var(--lumi-fg-muted)", fontWeight: 600 }}>事件头序号</dt>
        <dd style={{ margin: "2px 0 0", fontWeight: 600 }}>
          #{report.head_seq}（{report.events_count} 条事件）
        </dd>
      </div>
      <div>
        <dt style={{ color: "var(--lumi-fg-muted)", fontWeight: 600 }}>文档 / 已验 Blobs</dt>
        <dd style={{ margin: "2px 0 0" }}>
          {report.documents_count} 篇 / {report.verified_blobs} 个
        </dd>
      </div>
      <div>
        <dt style={{ color: "var(--lumi-fg-muted)", fontWeight: 600 }}>SQLite 体积 / 耗时</dt>
        <dd style={{ margin: "2px 0 0" }}>
          {formatBytes(report.sqlite_byte_length)} · {report.elapsed_ms} ms
        </dd>
      </div>
      <div>
        <dt style={{ color: "var(--lumi-fg-muted)", fontWeight: 600 }}>未缓存远端 Blobs</dt>
        <dd style={{ margin: "2px 0 0" }}>{report.uncached_remote_blobs.length}</dd>
      </div>
      <div style={{ gridColumn: "1 / -1" }}>
        <dt style={{ color: "var(--lumi-fg-muted)", fontWeight: 600 }}>SQLite SHA-256 / Epoch</dt>
        <dd
          style={{
            margin: "2px 0 0",
            fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
            fontSize: 11,
            wordBreak: "break-all",
          }}
        >
          {report.sqlite_sha256} · epoch:{report.store_epoch}
        </dd>
      </div>
    </dl>
  );
}
