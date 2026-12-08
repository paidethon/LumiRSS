import React, { useEffect, useMemo, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type {
  Capability,
  EvaluatePluginResponse,
  LumiTransport,
  PluginContribution,
  PluginManifestV1,
  PluginRecord,
} from "@lumi/contracts";
import {
  Badge,
  Button,
  ModalDialog,
  SpoilerFenceBadge,
  StatusBanner,
  TextField,
} from "@lumi/ui";

export type PluginSandboxTab = "installed" | "install" | "audit";

export interface PluginSandboxModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  transport: LumiTransport;
  activeDocumentId?: string | null;
  initialTab?: PluginSandboxTab;
}

const SAMPLE_DECLARATIVE_MANIFEST: PluginManifestV1 = {
  schema_version: 1,
  id: "sample.quote-recap",
  name: "围栏金句摘录面板",
  version: "1.0.0",
  runtime: "declarative",
  domains: ["reader"],
  capabilities: [
    {
      capability: { kind: "read_fenced_context", max_spans: 6 },
      rationale: "仅读取当前防剧透围栏内最多 6 条已读片段以渲染摘录面板。",
    },
  ],
  contributions: [
    {
      kind: "reader_panel",
      id: "recap-panel",
      title: "已读摘录",
      max_spans: 6,
      template_body: "{{spans}}",
    },
  ],
  services: [],
  entry_sha256: null,
  min_core_version: 1,
};

function errorText(err: unknown): string {
  if (err instanceof Error && err.message.trim()) return err.message;
  if (typeof err === "string" && err.trim()) return err;
  return "未知错误";
}

/** Deterministic key matching a requested capability against granted capabilities. */
export function capabilityKey(cap: Capability): string {
  switch (cap.kind) {
    case "read_fenced_context":
      return `read_fenced_context:${cap.max_spans}`;
    case "save_agent_proposal":
      return "save_agent_proposal";
    case "read_annotations":
      return "read_annotations";
    case "read_vocab_cards":
      return "read_vocab_cards";
    case "emit_export":
      return "emit_export";
    case "network_fetch_allowlisted":
      return `network_fetch_allowlisted:${[...cap.hosts].sort().join(",")}`;
    case "secret_get":
      return `secret_get:${cap.secret_key}`;
    case "llm_invoke":
      return `llm_invoke:${[...cap.provider_ids].sort().join(",")}:${cap.max_tokens_per_call}:${cap.max_calls_per_day}`;
    case "emit_domain_command":
      return `emit_domain_command:${[...cap.ops].sort().join(",")}`;
    default: {
      const unreachable: never = cap;
      return String(unreachable);
    }
  }
}

export function isHighRiskCapability(cap: Capability): boolean {
  switch (cap.kind) {
    case "network_fetch_allowlisted":
    case "secret_get":
    case "llm_invoke":
    case "emit_domain_command":
      return true;
    case "read_fenced_context":
    case "save_agent_proposal":
    case "read_annotations":
    case "read_vocab_cards":
    case "emit_export":
      return false;
    default: {
      const unreachable: never = cap;
      return Boolean(unreachable);
    }
  }
}

function formatCapabilityLabel(cap: Capability): string {
  switch (cap.kind) {
    case "read_fenced_context":
      return `read_fenced_context (上限 ${cap.max_spans} 片段)`;
    case "save_agent_proposal":
      return "save_agent_proposal (提交待确认提案)";
    case "read_annotations":
      return "read_annotations (读取围栏内批注)";
    case "read_vocab_cards":
      return "read_vocab_cards (读取生词卡片)";
    case "emit_export":
      return "emit_export (生成导出内容)";
    case "network_fetch_allowlisted":
      return `network_fetch_allowlisted (白名单主机: ${cap.hosts.join(", ") || "无"})`;
    case "secret_get":
      return `secret_get (读取密钥: ${cap.secret_key})`;
    case "llm_invoke":
      return `llm_invoke (模型: ${cap.provider_ids.join(", ") || "无"} · ${cap.max_tokens_per_call} tok / ${cap.max_calls_per_day} 次/日)`;
    case "emit_domain_command":
      return `emit_domain_command (事件命令: ${cap.ops.join(", ") || "无"})`;
    default: {
      const unreachable: never = cap;
      return String(unreachable);
    }
  }
}

function contributionLabel(contribution: PluginContribution): string {
  switch (contribution.kind) {
    case "reader_panel":
      return `阅读面板 · ${contribution.title} (${contribution.id})`;
    case "agent_prompt_tool":
      return `伴读工具 · ${contribution.name} (${contribution.id})`;
    case "note_section":
      return `笔记区块 · ${contribution.heading} (${contribution.id})`;
    case "rule_preset":
      return `规则预设 · ${contribution.name} (${contribution.id})`;
    case "entity_glossary":
      return `实体词表 · ${contribution.entries.length} 项 (${contribution.id})`;
    default: {
      const unreachable: never = contribution;
      return String(unreachable);
    }
  }
}

function parseManifestJson(raw: string): PluginManifestV1 {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    throw new Error("清单 JSON 语法无效，请检查括号与引号。");
  }
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    throw new Error("清单根节点必须是 JSON 对象。");
  }
  const obj = parsed as Record<string, unknown>;
  if (obj.schema_version !== 1) {
    throw new Error("仅支持 schema_version = 1 的 PluginManifestV1。");
  }
  if (typeof obj.id !== "string" || !obj.id.trim()) {
    throw new Error("清单缺少有效的 id 字段。");
  }
  if (typeof obj.name !== "string" || !obj.name.trim()) {
    throw new Error("清单缺少有效的 name 字段。");
  }
  if (typeof obj.version !== "string" || !obj.version.trim()) {
    throw new Error("清单缺少有效的 version 字段。");
  }
  if (obj.runtime !== "declarative" && obj.runtime !== "wasm32") {
    throw new Error("runtime 必须是 declarative 或 wasm32。");
  }
  if (!Array.isArray(obj.capabilities) || !Array.isArray(obj.contributions)) {
    throw new Error("清单必须包含 capabilities 与 contributions 数组。");
  }
  return obj as unknown as PluginManifestV1;
}

function formatAuditTime(epoch: number): string {
  if (!Number.isFinite(epoch) || epoch <= 0) return "—";
  const ms = epoch > 1_000_000_000_000 ? epoch : epoch * 1000;
  return new Date(ms).toLocaleString("zh-CN", {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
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

export function PluginSandboxModal({
  open,
  onOpenChange,
  transport,
  activeDocumentId = null,
  initialTab = "installed",
}: PluginSandboxModalProps): React.ReactElement {
  const queryClient = useQueryClient();
  const [activeTab, setActiveTab] = useState<PluginSandboxTab>(initialTab);
  const [selectedPluginId, setSelectedPluginId] = useState<string | null>(null);
  const [checkedCapKeys, setCheckedCapKeys] = useState<Set<string>>(() => new Set());
  const [draftEnabled, setDraftEnabled] = useState(false);
  const [expiresInDays, setExpiresInDays] = useState("");
  const [evalContributionId, setEvalContributionId] = useState("");
  const [evalDocumentId, setEvalDocumentId] = useState(activeDocumentId ?? "");
  const [evalResult, setEvalResult] = useState<EvaluatePluginResponse | null>(null);
  const [manifestJson, setManifestJson] = useState("");
  const [auditFilterPluginId, setAuditFilterPluginId] = useState("");
  const [notice, setNotice] = useState<{
    tone: "info" | "success" | "warning" | "danger";
    message: string;
  } | null>(null);

  const canList = typeof transport.listPlugins === "function";
  const canInstall = typeof transport.installPlugin === "function";
  const canGrant = typeof transport.grantPluginCapabilities === "function";
  const canUninstall = typeof transport.uninstallPlugin === "function";
  const canEvaluate = typeof transport.evaluatePlugin === "function";
  const canAudit = typeof transport.listPluginAudit === "function";

  useEffect(() => {
    setEvalDocumentId(activeDocumentId ?? "");
  }, [activeDocumentId]);

  const pluginsQuery = useQuery({
    queryKey: ["plugins"],
    enabled: open && canList,
    queryFn: () => {
      if (typeof transport.listPlugins !== "function") {
        return Promise.resolve([]);
      }
      return transport.listPlugins();
    },
  });

  const plugins = useMemo(() => pluginsQuery.data ?? [], [pluginsQuery.data]);

  const selectedPlugin: PluginRecord | null = useMemo(() => {
    if (plugins.length === 0) return null;
    if (selectedPluginId) {
      return plugins.find((p) => p.plugin_id === selectedPluginId) ?? plugins[0] ?? null;
    }
    return plugins[0] ?? null;
  }, [plugins, selectedPluginId]);

  // Synchronize per-item capability checkboxes strictly from granted_capabilities (default zero-privilege: all unchecked).
  useEffect(() => {
    if (!selectedPlugin) {
      setCheckedCapKeys(new Set());
      setDraftEnabled(false);
      setEvalContributionId("");
      setEvalResult(null);
      return;
    }
    setCheckedCapKeys(new Set(selectedPlugin.granted_capabilities.map(capabilityKey)));
    setDraftEnabled(selectedPlugin.enabled);
    setEvalContributionId(selectedPlugin.manifest.contributions[0]?.id ?? "");
    setEvalResult(null);
  }, [selectedPlugin]);

  const auditQuery = useQuery({
    queryKey: ["plugin-audit", auditFilterPluginId],
    enabled: open && activeTab === "audit" && canAudit,
    queryFn: () => {
      if (typeof transport.listPluginAudit !== "function") {
        return Promise.resolve([]);
      }
      return transport.listPluginAudit(auditFilterPluginId || undefined, 100);
    },
  });

  const installMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.installPlugin !== "function") {
        return Promise.reject(new Error("当前环境未提供插件安装接口"));
      }
      const manifest = parseManifestJson(manifestJson);
      return transport.installPlugin({ manifest });
    },
    onSuccess: (record) => {
      setManifestJson("");
      setSelectedPluginId(record.plugin_id);
      setActiveTab("installed");
      setNotice({
        tone: "success",
        message: `已安装插件“${record.manifest.name}”（零权限默认状态：所有能力均未授权，请逐项勾选）。`,
      });
      void queryClient.invalidateQueries({ queryKey: ["plugins"] });
      void queryClient.invalidateQueries({ queryKey: ["plugin-audit"] });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const grantMutation = useMutation({
    mutationFn: (plugin: PluginRecord) => {
      if (typeof transport.grantPluginCapabilities !== "function") {
        return Promise.reject(new Error("当前环境未提供插件授权接口"));
      }
      const granted = plugin.manifest.capabilities
        .map((req) => req.capability)
        .filter((cap) => checkedCapKeys.has(capabilityKey(cap)));
      const trimmedDays = expiresInDays.trim();
      let parsedDays: number | null = null;
      if (trimmedDays) {
        const val = Number.parseInt(trimmedDays, 10);
        if (!Number.isSafeInteger(val) || val <= 0) {
          return Promise.reject(new Error("授权有效期天数必须是正整数"));
        }
        parsedDays = val;
      }
      return transport.grantPluginCapabilities(plugin.plugin_id, {
        capabilities: granted,
        enabled: draftEnabled,
        expires_in_days: parsedDays,
      });
    },
    onSuccess: (updated) => {
      setNotice({
        tone: "success",
        message: `已更新插件“${updated.manifest.name}”授权（已授予 ${updated.granted_capabilities.length} 项能力，状态：${updated.enabled ? "已启用" : "未启用"}）。`,
      });
      void queryClient.invalidateQueries({ queryKey: ["plugins"] });
      void queryClient.invalidateQueries({ queryKey: ["plugin-audit"] });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const uninstallMutation = useMutation({
    mutationFn: (pluginId: string) => {
      if (typeof transport.uninstallPlugin !== "function") {
        return Promise.reject(new Error("当前环境未提供插件卸载接口"));
      }
      return transport.uninstallPlugin(pluginId);
    },
    onSuccess: () => {
      setSelectedPluginId(null);
      setEvalResult(null);
      setNotice({ tone: "info", message: "已卸载插件并撤销全部本地能力授权。" });
      void queryClient.invalidateQueries({ queryKey: ["plugins"] });
      void queryClient.invalidateQueries({ queryKey: ["plugin-audit"] });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const evaluateMutation = useMutation({
    mutationFn: (pluginId: string) => {
      if (typeof transport.evaluatePlugin !== "function") {
        return Promise.reject(new Error("当前环境未提供插件试运行接口"));
      }
      return transport.evaluatePlugin(pluginId, {
        document_id: evalDocumentId.trim() || null,
        contribution_id: evalContributionId.trim() || null,
        invoke_capability: null,
      });
    },
    onSuccess: (res) => {
      setEvalResult(res);
      setNotice({ tone: "success", message: "声明式插件贡献已在围栏沙箱中完成求值。" });
      void queryClient.invalidateQueries({ queryKey: ["plugin-audit"] });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const toggleCapability = (cap: Capability): void => {
    const key = capabilityKey(cap);
    setCheckedCapKeys((prev) => {
      const next = new Set(prev);
      if (next.has(key)) {
        next.delete(key);
      } else {
        next.add(key);
      }
      return next;
    });
  };

  const auditEntries = auditQuery.data ?? [];

  return (
    <ModalDialog
      open={open}
      onOpenChange={onOpenChange}
      title="零权限插件沙箱"
      description="所有插件默认零权限安装，仅保存在本地运维表。请逐项核验权限理由并单独勾选授权；为防止过度授权，不提供一键全选。"
      maxWidth={780}
    >
      <div style={{ display: "flex", flexDirection: "column", gap: 14 }}>
        <div role="tablist" aria-label="插件沙箱标签页" style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
          <Button
            size="sm"
            role="tab"
            aria-selected={activeTab === "installed"}
            variant={activeTab === "installed" ? "primary" : "secondary"}
            onClick={() => setActiveTab("installed")}
          >
            已安装与授权 ({plugins.length})
          </Button>
          <Button
            size="sm"
            role="tab"
            aria-selected={activeTab === "install"}
            variant={activeTab === "install" ? "primary" : "secondary"}
            onClick={() => setActiveTab("install")}
          >
            安装清单 (Manifest V1)
          </Button>
          <Button
            size="sm"
            role="tab"
            aria-selected={activeTab === "audit"}
            variant={activeTab === "audit" ? "primary" : "secondary"}
            onClick={() => setActiveTab("audit")}
          >
            能力审计日志
          </Button>
        </div>

        {notice ? (
          <StatusBanner
            tone={notice.tone}
            message={notice.message}
            onDismiss={() => setNotice(null)}
          />
        ) : null}

        {activeTab === "installed" ? (
          <section role="tabpanel" aria-label="已安装插件" style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            {!canList ? (
              <StatusBanner tone="warning" message="当前环境未提供插件列表接口。" />
            ) : pluginsQuery.isError ? (
              <StatusBanner tone="danger" message={errorText(pluginsQuery.error)} />
            ) : pluginsQuery.isLoading ? (
              <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>正在加载插件列表…</div>
            ) : plugins.length === 0 ? (
              <div
                style={{
                  padding: 18,
                  borderRadius: "var(--lumi-radius-md)",
                  border: "1px solid var(--lumi-border)",
                  background: "var(--lumi-bg-surface)",
                  fontSize: 13,
                  color: "var(--lumi-fg-secondary)",
                  display: "flex",
                  flexDirection: "column",
                  alignItems: "center",
                  gap: 10,
                }}
              >
                <span>尚未安装任何插件。</span>
                <Button size="sm" variant="primary" onClick={() => setActiveTab("install")}>
                  安装 PluginManifestV1
                </Button>
              </div>
            ) : (
              <>
                <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                  {plugins.map((plugin) => (
                    <Button
                      key={plugin.plugin_id}
                      size="sm"
                      variant={
                        selectedPlugin?.plugin_id === plugin.plugin_id ? "primary" : "secondary"
                      }
                      onClick={() => setSelectedPluginId(plugin.plugin_id)}
                    >
                      <span>{plugin.manifest.name}</span>
                      <Badge tone={plugin.enabled ? "success" : "neutral"}>
                        {plugin.enabled ? "启用" : "停用"}
                      </Badge>
                    </Button>
                  ))}
                </div>

                {selectedPlugin ? (
                  <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
                    <div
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
                          justifyContent: "space-between",
                          alignItems: "flex-start",
                          gap: 8,
                          flexWrap: "wrap",
                        }}
                      >
                        <div>
                          <div style={{ fontSize: 15, fontWeight: 700, display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
                            <span>{selectedPlugin.manifest.name}</span>
                            <Badge tone="neutral">v{selectedPlugin.manifest.version}</Badge>
                            <Badge tone={selectedPlugin.manifest.runtime === "declarative" ? "accent" : "warning"}>
                              {selectedPlugin.manifest.runtime}
                            </Badge>
                          </div>
                          <div style={{ fontSize: 11, color: "var(--lumi-fg-muted)", fontFamily: "monospace", marginTop: 4 }}>
                            {selectedPlugin.plugin_id} · sha256:{selectedPlugin.manifest_sha256.slice(0, 12)}…
                          </div>
                        </div>
                        {canUninstall ? (
                          <Button
                            size="sm"
                            variant="danger"
                            disabled={uninstallMutation.isPending}
                            onClick={() => uninstallMutation.mutate(selectedPlugin.plugin_id)}
                          >
                            卸载插件
                          </Button>
                        ) : null}
                      </div>

                      {selectedPlugin.manifest.domains.length > 0 ? (
                        <div style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center", fontSize: 11 }}>
                          <span style={{ color: "var(--lumi-fg-muted)" }}>作用领域：</span>
                          {selectedPlugin.manifest.domains.map((domain) => (
                            <Badge key={domain} tone="neutral">
                              {domain}
                            </Badge>
                          ))}
                        </div>
                      ) : null}
                    </div>

                    {/* Per-capability explicit opt-in grants (strictly NO Allow All button) */}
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
                      <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", flexWrap: "wrap", gap: 6 }}>
                        <h3 style={{ margin: 0, fontSize: 14 }}>
                          逐项能力授权（已勾选 {checkedCapKeys.size} /{" "}
                          {selectedPlugin.manifest.capabilities.length}）
                        </h3>
                        <span style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>
                          默认全部拒绝 · 需逐项确认
                        </span>
                      </div>

                      {selectedPlugin.manifest.capabilities.length === 0 ? (
                        <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>
                          该插件未声明任何额外能力请求。
                        </div>
                      ) : (
                        <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                          {selectedPlugin.manifest.capabilities.map((req, idx) => {
                            const key = capabilityKey(req.capability);
                            const checked = checkedCapKeys.has(key);
                            const highRisk = isHighRiskCapability(req.capability);
                            return (
                              <label
                                key={`${key}-${idx}`}
                                style={{
                                  display: "flex",
                                  alignItems: "flex-start",
                                  gap: 10,
                                  padding: 10,
                                  borderRadius: "var(--lumi-radius-sm)",
                                  border: highRisk
                                    ? "1px solid color-mix(in srgb, var(--lumi-danger) 45%, var(--lumi-border))"
                                    : "1px solid var(--lumi-border)",
                                  background: "var(--lumi-bg-subtle)",
                                  cursor: "pointer",
                                }}
                              >
                                <input
                                  type="checkbox"
                                  checked={checked}
                                  onChange={() => toggleCapability(req.capability)}
                                  style={{ marginTop: 3 }}
                                />
                                <div style={{ display: "flex", flexDirection: "column", gap: 4, flex: 1, minWidth: 0 }}>
                                  <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
                                    <span style={{ fontSize: 12, fontWeight: 700, fontFamily: "monospace" }}>
                                      {formatCapabilityLabel(req.capability)}
                                    </span>
                                    {highRisk ? (
                                      <Badge tone="danger">高风险能力</Badge>
                                    ) : (
                                      <Badge tone="neutral">围栏受限</Badge>
                                    )}
                                  </div>
                                  <span style={{ fontSize: 12, color: "var(--lumi-fg-secondary)", lineHeight: 1.45 }}>
                                    理由：{req.rationale || "未提供理由"}
                                  </span>
                                </div>
                              </label>
                            );
                          })}
                        </div>
                      )}

                      <div
                        style={{
                          display: "flex",
                          flexWrap: "wrap",
                          alignItems: "flex-end",
                          justifyContent: "space-between",
                          gap: 10,
                          borderTop: "1px solid var(--lumi-border)",
                          paddingTop: 10,
                        }}
                      >
                        <div style={{ display: "flex", gap: 12, alignItems: "flex-end", flexWrap: "wrap" }}>
                          <label style={{ display: "inline-flex", alignItems: "center", gap: 6, fontSize: 13, minHeight: 40 }}>
                            <input
                              type="checkbox"
                              checked={draftEnabled}
                              onChange={(event) => setDraftEnabled(event.target.checked)}
                            />
                            启用该插件
                          </label>
                          <div style={{ width: 150 }}>
                            <TextField
                              label="有效期（天，可选）"
                              type="number"
                              min={1}
                              value={expiresInDays}
                              onChange={(event) => setExpiresInDays(event.target.value)}
                              placeholder="留空不过期"
                            />
                          </div>
                        </div>
                        <Button
                          size="sm"
                          variant="primary"
                          disabled={!canGrant || grantMutation.isPending}
                          onClick={() => grantMutation.mutate(selectedPlugin)}
                        >
                          {grantMutation.isPending ? "保存中…" : "保存逐项授权"}
                        </Button>
                      </div>
                    </div>

                    {/* Declarative contribution evaluation */}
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
                      <h3 style={{ margin: 0, fontSize: 14 }}>声明式贡献沙箱求值</h3>
                      <div style={{ display: "grid", gridTemplateColumns: "repeat(auto-fit, minmax(220px, 1fr))", gap: 8 }}>
                        <label style={{ display: "flex", flexDirection: "column", gap: 4, fontSize: 12, fontWeight: 600 }}>
                          选择贡献项
                          <select
                            aria-label="选择插件贡献项"
                            value={evalContributionId}
                            onChange={(event) => setEvalContributionId(event.target.value)}
                            style={selectStyle}
                          >
                            {selectedPlugin.manifest.contributions.length === 0 ? (
                              <option value="">无声明式贡献</option>
                            ) : null}
                            {selectedPlugin.manifest.contributions.map((c) => (
                              <option key={c.id} value={c.id}>
                                {contributionLabel(c)}
                              </option>
                            ))}
                          </select>
                        </label>
                        <TextField
                          label="目标文档 ID（可选）"
                          value={evalDocumentId}
                          onChange={(event) => setEvalDocumentId(event.target.value)}
                          placeholder={activeDocumentId ?? "doc_..."}
                        />
                      </div>
                      <Button
                        size="sm"
                        disabled={!canEvaluate || evaluateMutation.isPending}
                        onClick={() => evaluateMutation.mutate(selectedPlugin.plugin_id)}
                      >
                        {evaluateMutation.isPending ? "求值中…" : "在沙箱中运行贡献"}
                      </Button>
                      {evalResult ? (
                        <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                          {evalResult.manifest ? (
                            <SpoilerFenceBadge manifest={evalResult.manifest} compact />
                          ) : null}
                          <pre
                            aria-label="插件沙箱输出"
                            style={{
                              margin: 0,
                              padding: 10,
                              maxHeight: 200,
                              overflow: "auto",
                              borderRadius: "var(--lumi-radius-sm)",
                              border: "1px solid var(--lumi-border)",
                              background: "var(--lumi-bg-subtle)",
                              fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
                              fontSize: 12,
                              whiteSpace: "pre-wrap",
                            }}
                          >
                            {evalResult.rendered_output}
                          </pre>
                        </div>
                      ) : null}
                    </div>
                  </div>
                ) : null}
              </>
            )}
          </section>
        ) : null}

        {activeTab === "install" ? (
          <section role="tabpanel" aria-label="安装插件清单" style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", flexWrap: "wrap", gap: 8 }}>
              <span style={{ fontSize: 13, fontWeight: 600 }}>粘贴 PluginManifestV1 JSON</span>
              <Button
                size="sm"
                variant="ghost"
                onClick={() => setManifestJson(JSON.stringify(SAMPLE_DECLARATIVE_MANIFEST, null, 2))}
              >
                填入声明式示例
              </Button>
            </div>
            <textarea
              aria-label="PluginManifestV1 JSON"
              value={manifestJson}
              rows={12}
              spellCheck={false}
              onChange={(event) => setManifestJson(event.target.value)}
              placeholder='{"schema_version": 1, "id": "...", "name": "...", "version": "1.0.0", "runtime": "declarative", ...}'
              style={{
                width: "100%",
                padding: 10,
                borderRadius: "var(--lumi-radius-md)",
                border: "1px solid var(--lumi-border)",
                background: "var(--lumi-bg-surface)",
                color: "var(--lumi-fg-primary)",
                fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
                fontSize: 12,
                lineHeight: 1.45,
                resize: "vertical",
              }}
            />
            <Button
              variant="primary"
              disabled={!canInstall || installMutation.isPending || manifestJson.trim().length === 0}
              onClick={() => {
                setNotice(null);
                installMutation.mutate();
              }}
            >
              {installMutation.isPending ? "安装中…" : "零权限安装插件"}
            </Button>
          </section>
        ) : null}

        {activeTab === "audit" ? (
          <section role="tabpanel" aria-label="能力审计日志" style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
              <select
                aria-label="按插件筛选审计日志"
                value={auditFilterPluginId}
                onChange={(event) => setAuditFilterPluginId(event.target.value)}
                style={selectStyle}
              >
                <option value="">全部插件</option>
                {plugins.map((p) => (
                  <option key={p.plugin_id} value={p.plugin_id}>
                    {p.manifest.name} ({p.plugin_id})
                  </option>
                ))}
              </select>
              <Button
                size="sm"
                disabled={!canAudit || auditQuery.isFetching}
                onClick={() => void auditQuery.refetch()}
              >
                {auditQuery.isFetching ? "刷新中…" : "刷新审计日志"}
              </Button>
            </div>

            {!canAudit ? (
              <StatusBanner tone="warning" message="当前环境未提供插件审计日志接口。" />
            ) : auditQuery.isError ? (
              <StatusBanner tone="danger" message={errorText(auditQuery.error)} />
            ) : auditQuery.isLoading ? (
              <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>正在加载审计记录…</div>
            ) : auditEntries.length === 0 ? (
              <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>暂无能力审计记录。</div>
            ) : (
              <div style={{ overflowX: "auto", border: "1px solid var(--lumi-border)", borderRadius: "var(--lumi-radius-md)" }}>
                <table
                  aria-label="plugin_capability_audit 审计表"
                  style={{
                    width: "100%",
                    borderCollapse: "collapse",
                    fontSize: 12,
                    background: "var(--lumi-bg-surface)",
                  }}
                >
                  <thead>
                    <tr style={{ background: "var(--lumi-bg-subtle)", textAlign: "left" }}>
                      <th style={thStyle}>时间</th>
                      <th style={thStyle}>插件</th>
                      <th style={thStyle}>能力</th>
                      <th style={thStyle}>裁决</th>
                      <th style={thStyle}>原因</th>
                      <th style={thStyle}>载荷 SHA-256</th>
                    </tr>
                  </thead>
                  <tbody>
                    {auditEntries.map((entry) => (
                      <tr key={entry.id} style={{ borderTop: "1px solid var(--lumi-border)" }}>
                        <td style={tdStyle}>{formatAuditTime(entry.created_at)}</td>
                        <td style={{ ...tdStyle, fontFamily: "monospace" }}>{entry.plugin_id}</td>
                        <td style={{ ...tdStyle, fontFamily: "monospace" }}>{entry.capability}</td>
                        <td style={tdStyle}>
                          <Badge tone={entry.decision === "allow" ? "success" : "danger"}>
                            {entry.decision}
                          </Badge>
                        </td>
                        <td style={tdStyle}>{entry.reason}</td>
                        <td style={{ ...tdStyle, fontFamily: "monospace", color: "var(--lumi-fg-muted)" }}>
                          {entry.payload_sha256 ? `${entry.payload_sha256.slice(0, 10)}…` : "—"}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </section>
        ) : null}
      </div>
    </ModalDialog>
  );
}

const thStyle: React.CSSProperties = {
  padding: "8px 10px",
  fontWeight: 700,
  color: "var(--lumi-fg-secondary)",
  whiteSpace: "nowrap",
};

const tdStyle: React.CSSProperties = {
  padding: "8px 10px",
  color: "var(--lumi-fg-primary)",
  verticalAlign: "top",
};
