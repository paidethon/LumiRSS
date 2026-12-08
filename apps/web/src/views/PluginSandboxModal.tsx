import React, { useEffect, useMemo, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type {
  Capability,
  EvaluatePluginRequest,
  EvaluatePluginResponse,
  LumiTransport,
  PluginContribution,
  PluginManifestV1,
  PluginPackageV1,
  PluginRecord,
  PluginRegistryIndexV1,
  RuntimeHabitat,
  UserRole,
} from "@lumi/contracts";
import {
  Badge,
  Button,
  ModalDialog,
  SpoilerFenceBadge,
  StatusBanner,
  TextField,
} from "@lumi/ui";

export type PluginSandboxTab = "installed" | "install" | "registry" | "trust_roots" | "audit";

export interface PluginSandboxModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  transport: LumiTransport;
  activeDocumentId?: string | null;
  initialTab?: PluginSandboxTab;
  habitat?: RuntimeHabitat;
  userRole?: UserRole | null;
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

function parsePluginPackageJson(raw: string): PluginPackageV1 {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    throw new Error("签名包 JSON 语法无效，请检查括号与引号。");
  }
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    throw new Error("签名包根节点必须是 JSON 对象。");
  }
  const obj = parsed as Record<string, unknown>;
  if (obj.package_version !== 1) {
    throw new Error("仅支持 package_version = 1 的 PluginPackageV1。");
  }
  if (typeof obj.manifest_raw_json !== "string" || !obj.manifest_raw_json.trim()) {
    throw new Error("签名包缺少有效的 manifest_raw_json 字符串。");
  }
  if (typeof obj.manifest_sha256 !== "string" || !/^[0-9a-fA-F]{64}$/.test(obj.manifest_sha256)) {
    throw new Error("签名包 manifest_sha256 必须是 64 位十六进制摘要。");
  }
  if (
    obj.wasm_base64 !== undefined &&
    obj.wasm_base64 !== null &&
    typeof obj.wasm_base64 !== "string"
  ) {
    throw new Error("签名包 wasm_base64 必须是字符串或 null。");
  }
  return obj as unknown as PluginPackageV1;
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
    second: "2-digit",
  });
}

function runtimeDisplayLabel(runtime: PluginRecord["manifest"]["runtime"]): string {
  return runtime === "wasm32" ? "WASM32" : "declarative";
}

function isValidHttpsUrl(raw: string): boolean {
  try {
    const parsed = new URL(raw.trim());
    return parsed.protocol === "https:";
  } catch {
    return false;
  }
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

const codeAreaStyle: React.CSSProperties = {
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
};

export function PluginSandboxModal({
  open,
  onOpenChange,
  transport,
  activeDocumentId = null,
  initialTab = "installed",
  habitat,
  userRole = null,
}: PluginSandboxModalProps): React.ReactElement {
  const queryClient = useQueryClient();
  const [activeTab, setActiveTab] = useState<PluginSandboxTab>(initialTab);
  const [installMode, setInstallMode] = useState<"package" | "manifest">("package");
  const [selectedPluginId, setSelectedPluginId] = useState<string | null>(null);
  const [checkedCapKeys, setCheckedCapKeys] = useState<Set<string>>(() => new Set());
  const [draftEnabled, setDraftEnabled] = useState(false);
  const [expiresInDays, setExpiresInDays] = useState("");
  const [evalContributionId, setEvalContributionId] = useState("");
  const [evalDocumentId, setEvalDocumentId] = useState(activeDocumentId ?? "");
  const [evalUserInput, setEvalUserInput] = useState("");
  const [evalSelectionText, setEvalSelectionText] = useState("");
  const [evalFuelLimit, setEvalFuelLimit] = useState("");
  const [evalResult, setEvalResult] = useState<EvaluatePluginResponse | null>(null);

  // Scoped secret vault inputs
  const [secretKeyDraft, setSecretKeyDraft] = useState("");
  const [secretValueDraft, setSecretValueDraft] = useState("");

  // Install tab inputs
  const [manifestJson, setManifestJson] = useState("");
  const [packageJson, setPackageJson] = useState("");
  const [allowUnsignedDev, setAllowUnsignedDev] = useState(false);
  const [allowDowngrade, setAllowDowngrade] = useState(false);
  const [allowPublisherChange, setAllowPublisherChange] = useState(false);

  // Registry tab inputs
  const [registryUrl, setRegistryUrl] = useState("");
  const [fetchedRegistryUrl, setFetchedRegistryUrl] = useState("");
  const [registryIndex, setRegistryIndex] = useState<PluginRegistryIndexV1 | null>(null);
  const [registryAllowDowngrade, setRegistryAllowDowngrade] = useState(false);
  const [registryAllowPublisherChange, setRegistryAllowPublisherChange] = useState(false);

  // Trust roots inputs
  const [rootKeyId, setRootKeyId] = useState("");
  const [rootLabel, setRootLabel] = useState("");
  const [rootPubkeyHex, setRootPubkeyHex] = useState("");

  // Audit filter
  const [auditFilterPluginId, setAuditFilterPluginId] = useState("");
  const [notice, setNotice] = useState<{
    tone: "info" | "success" | "warning" | "danger";
    message: string;
  } | null>(null);

  const canList = typeof transport.listPlugins === "function";
  const canInstall = typeof transport.installPlugin === "function";
  const canInstallPackage = typeof transport.installPluginPackage === "function";
  const canGrant = typeof transport.grantPluginCapabilities === "function";
  const canUninstall = typeof transport.uninstallPlugin === "function";
  const canEvaluate = typeof transport.evaluatePlugin === "function";
  const canAudit = typeof transport.listPluginAudit === "function";
  const canPutSecret = typeof transport.putPluginSecret === "function";
  const canListTrustRoots = typeof transport.listPluginTrustRoots === "function";
  const canAddTrustRoot = typeof transport.addPluginTrustRoot === "function";
  const canRevokeTrustRoot = typeof transport.revokePluginTrustRoot === "function";
  const canFetchRegistry = typeof transport.fetchPluginRegistry === "function";
  const canInstallFromRegistry = typeof transport.installPluginFromRegistry === "function";

  // Server non-admin members can inspect server trust roots read-only; Admin or DesktopLocal can manage.
  const canManageTrustRoots =
    habitat === undefined || habitat === "desktop_local" || userRole === "admin";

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

  const trustRootsQuery = useQuery({
    queryKey: ["plugin-trust-roots"],
    enabled: open && canListTrustRoots && activeTab === "trust_roots",
    queryFn: () => {
      if (typeof transport.listPluginTrustRoots !== "function") {
        return Promise.resolve([]);
      }
      return transport.listPluginTrustRoots();
    },
  });

  const plugins = useMemo(() => pluginsQuery.data ?? [], [pluginsQuery.data]);
  const trustRoots = useMemo(() => trustRootsQuery.data ?? [], [trustRootsQuery.data]);

  const selectedPlugin: PluginRecord | null = useMemo(() => {
    if (plugins.length === 0) return null;
    if (selectedPluginId) {
      return plugins.find((p) => p.plugin_id === selectedPluginId) ?? plugins[0] ?? null;
    }
    return plugins[0] ?? null;
  }, [plugins, selectedPluginId]);

  const declaredSecretKeys = useMemo(() => {
    if (!selectedPlugin) return [];
    const keys = new Set<string>();
    for (const req of selectedPlugin.manifest.capabilities) {
      if (req.capability.kind === "secret_get" && req.capability.secret_key.trim()) {
        keys.add(req.capability.secret_key.trim());
      }
    }
    return Array.from(keys);
  }, [selectedPlugin]);

  // Synchronize per-item capability checkboxes strictly from granted_capabilities (default zero-privilege: all unchecked).
  useEffect(() => {
    if (!selectedPlugin) {
      setCheckedCapKeys(new Set());
      setDraftEnabled(false);
      setEvalContributionId("");
      setEvalResult(null);
      setSecretKeyDraft("");
      setSecretValueDraft("");
      return;
    }
    setCheckedCapKeys(new Set(selectedPlugin.granted_capabilities.map(capabilityKey)));
    setDraftEnabled(selectedPlugin.enabled);
    setEvalContributionId(selectedPlugin.manifest.contributions[0]?.id ?? "");
    setEvalResult(null);
    setSecretKeyDraft("");
    setSecretValueDraft("");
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

  const installPackageMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.installPluginPackage !== "function") {
        return Promise.reject(new Error("当前环境未提供签名包安装接口"));
      }
      const pkg = parsePluginPackageJson(packageJson);
      return transport.installPluginPackage({
        package: pkg,
        allow_unsigned_dev: canManageTrustRoots ? allowUnsignedDev : false,
        allow_downgrade: allowDowngrade,
        allow_publisher_change: allowPublisherChange,
      });
    },
    onSuccess: (record) => {
      setPackageJson("");
      setAllowUnsignedDev(false);
      setAllowDowngrade(false);
      setAllowPublisherChange(false);
      setSelectedPluginId(record.plugin_id);
      setActiveTab("installed");
      setNotice({
        tone: "success",
        message: record.signature_verified
          ? `已验签并安装插件“${record.manifest.name}” (${runtimeDisplayLabel(record.manifest.runtime)} · key: ${record.publisher_key_id ?? "—"})，默认零权限。`
          : `已安装未签名开发插件“${record.manifest.name}”（默认零权限）。`,
      });
      void queryClient.invalidateQueries({ queryKey: ["plugins"] });
      void queryClient.invalidateQueries({ queryKey: ["plugin-audit"] });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const fetchRegistryMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.fetchPluginRegistry !== "function") {
        return Promise.reject(new Error("当前环境未提供插件仓库拉取接口"));
      }
      const trimmed = registryUrl.trim();
      if (!isValidHttpsUrl(trimmed)) {
        return Promise.reject(new Error("插件仓库地址必须是有效的 HTTPS URL。"));
      }
      return transport.fetchPluginRegistry({ registry_url: trimmed }).then((index) => ({
        url: trimmed,
        index,
      }));
    },
    onSuccess: ({ url, index }) => {
      setFetchedRegistryUrl(url);
      setRegistryIndex(index);
      setNotice({
        tone: "success",
        message: `已验签仓库“${index.registry_name}”（序列号 #${index.sequence}，共 ${index.plugins.length} 个插件）。`,
      });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const installFromRegistryMutation = useMutation({
    mutationFn: (pluginId: string) => {
      if (typeof transport.installPluginFromRegistry !== "function") {
        return Promise.reject(new Error("当前环境未提供仓库安装接口"));
      }
      const url = fetchedRegistryUrl || registryUrl.trim();
      if (!isValidHttpsUrl(url)) {
        return Promise.reject(new Error("缺少有效的已验签 HTTPS 仓库地址。"));
      }
      return transport.installPluginFromRegistry({
        registry_url: url,
        plugin_id: pluginId,
        allow_downgrade: registryAllowDowngrade,
        allow_publisher_change: registryAllowPublisherChange,
      });
    },
    onSuccess: (record) => {
      setSelectedPluginId(record.plugin_id);
      setActiveTab("installed");
      setNotice({
        tone: "success",
        message: `已从签名仓库安装“${record.manifest.name}” v${record.manifest.version}（默认零权限，请逐项勾选授权）。`,
      });
      void queryClient.invalidateQueries({ queryKey: ["plugins"] });
      void queryClient.invalidateQueries({ queryKey: ["plugin-audit"] });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const addTrustRootMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.addPluginTrustRoot !== "function") {
        return Promise.reject(new Error("当前环境未提供信任根添加接口"));
      }
      const key_id = rootKeyId.trim();
      const label = rootLabel.trim();
      const pubkey_hex = rootPubkeyHex.trim().toLowerCase();
      if (!key_id) {
        return Promise.reject(new Error("请填写发布者 Key ID。"));
      }
      if (!label) {
        return Promise.reject(new Error("请填写发布者标签。"));
      }
      if (!/^[0-9a-f]{64}$/.test(pubkey_hex)) {
        return Promise.reject(new Error("Ed25519 公钥必须是 64 位十六进制字符串。"));
      }
      return transport.addPluginTrustRoot({ key_id, label, pubkey_hex });
    },
    onSuccess: (root) => {
      setRootKeyId("");
      setRootLabel("");
      setRootPubkeyHex("");
      setNotice({
        tone: "success",
        message: `已钉扎发布者信任根“${root.label}” (${root.key_id}) · fp:${root.fingerprint_sha256.slice(0, 12)}…`,
      });
      void queryClient.invalidateQueries({ queryKey: ["plugin-trust-roots"] });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const revokeTrustRootMutation = useMutation({
    mutationFn: (keyId: string) => {
      if (typeof transport.revokePluginTrustRoot !== "function") {
        return Promise.reject(new Error("当前环境未提供信任根吊销接口"));
      }
      return transport.revokePluginTrustRoot(keyId);
    },
    onSuccess: (root) => {
      setNotice({
        tone: "warning",
        message: `已永久吊销信任根“${root.key_id}”（已写入不可逆指纹墓碑，关联签名插件将自动停用）。`,
      });
      void queryClient.invalidateQueries({ queryKey: ["plugin-trust-roots"] });
      void queryClient.invalidateQueries({ queryKey: ["plugins"] });
      void queryClient.invalidateQueries({ queryKey: ["plugin-audit"] });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const putSecretMutation = useMutation({
    mutationFn: (pluginId: string) => {
      if (typeof transport.putPluginSecret !== "function") {
        return Promise.reject(new Error("当前环境未提供插件密钥存储接口"));
      }
      const secret_key = secretKeyDraft.trim();
      if (!secret_key) {
        return Promise.reject(new Error("请填写密钥名称 (secret_key)。"));
      }
      if (secretValueDraft.length === 0) {
        return Promise.reject(new Error("请填写密钥值 (secret_value)。"));
      }
      return transport.putPluginSecret(pluginId, {
        secret_key,
        secret_value: secretValueDraft,
      });
    },
    onSuccess: () => {
      const savedKey = secretKeyDraft.trim();
      setSecretValueDraft("");
      setNotice({
        tone: "success",
        message: `已安全写入插件专属密钥“${savedKey}”（仅该插件获授 secret_get 后可读取，卸载时自动擦除）。`,
      });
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
      setNotice({ tone: "info", message: "已卸载插件、撤销全部本地能力授权并擦除专属密钥。" });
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
      const req: EvaluatePluginRequest = {
        document_id: evalDocumentId.trim() || null,
        contribution_id: evalContributionId.trim() || null,
        invoke_capability: null,
      };
      if (evalUserInput.trim().length > 0) {
        req.user_input = evalUserInput.trim();
      }
      if (evalSelectionText.trim().length > 0) {
        req.selection_text = evalSelectionText.trim();
      }
      const trimmedFuel = evalFuelLimit.trim();
      if (trimmedFuel.length > 0) {
        const parsedFuel = Number.parseInt(trimmedFuel, 10);
        if (!Number.isSafeInteger(parsedFuel) || parsedFuel < 10_000 || parsedFuel > 25_000_000) {
          return Promise.reject(new Error("Fuel 上限必须是 10,000 至 25,000,000 之间的整数。"));
        }
        req.fuel_limit = parsedFuel;
      }
      return transport.evaluatePlugin(pluginId, req);
    },
    onSuccess: (res) => {
      setEvalResult(res);
      setNotice({
        tone: "success",
        message:
          res.fuel_consumed != null
            ? `WASM32 插件已在围栏沙箱中完成求值（消耗 ${res.fuel_consumed.toLocaleString()} fuel）。`
            : "声明式插件贡献已在围栏沙箱中完成求值。",
      });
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
      description="支持声明式清单与 Ed25519 签名 WASM32 沙箱包。所有插件默认零权限安装，仅保存在本地运维表；请逐项核验权限理由并单独勾选授权，不提供一键全选。"
      maxWidth={840}
    >
      <div style={{ display: "flex", flexDirection: "column", gap: 14 }}>
        <div
          role="tablist"
          aria-label="插件沙箱标签页"
          style={{ display: "flex", gap: 6, flexWrap: "wrap" }}
        >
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
            安装签名包 / 清单
          </Button>
          <Button
            size="sm"
            role="tab"
            aria-selected={activeTab === "registry"}
            variant={activeTab === "registry" ? "primary" : "secondary"}
            onClick={() => setActiveTab("registry")}
          >
            签名仓库 (Registry)
          </Button>
          <Button
            size="sm"
            role="tab"
            aria-selected={activeTab === "trust_roots"}
            variant={activeTab === "trust_roots" ? "primary" : "secondary"}
            onClick={() => setActiveTab("trust_roots")}
          >
            发布者信任根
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
          <section
            role="tabpanel"
            aria-label="已安装插件"
            style={{ display: "flex", flexDirection: "column", gap: 12 }}
          >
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
                <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                  <Button size="sm" variant="primary" onClick={() => setActiveTab("install")}>
                    安装签名包 / 清单
                  </Button>
                  <Button size="sm" onClick={() => setActiveTab("registry")}>
                    浏览签名仓库
                  </Button>
                </div>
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
                      {plugin.manifest.runtime === "wasm32" ? (
                        <Badge tone="accent">WASM32</Badge>
                      ) : null}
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
                          <div
                            style={{
                              fontSize: 15,
                              fontWeight: 700,
                              display: "flex",
                              gap: 6,
                              alignItems: "center",
                              flexWrap: "wrap",
                            }}
                          >
                            <span>{selectedPlugin.manifest.name}</span>
                            <Badge tone="neutral">v{selectedPlugin.manifest.version}</Badge>
                            <Badge
                              tone={
                                selectedPlugin.manifest.runtime === "wasm32" ? "accent" : "neutral"
                              }
                            >
                              {runtimeDisplayLabel(selectedPlugin.manifest.runtime)}
                            </Badge>
                            <Badge tone={selectedPlugin.signature_verified ? "success" : "warning"}>
                              {selectedPlugin.signature_verified
                                ? "已验签 (Ed25519)"
                                : "未签名 (本地开发)"}
                            </Badge>
                            {selectedPlugin.publisher_key_id ? (
                              <Badge tone="neutral">
                                key: {selectedPlugin.publisher_key_id}
                              </Badge>
                            ) : null}
                          </div>
                          <div
                            style={{
                              fontSize: 11,
                              color: "var(--lumi-fg-muted)",
                              fontFamily: "monospace",
                              marginTop: 4,
                              wordBreak: "break-all",
                            }}
                          >
                            {selectedPlugin.plugin_id} · sha256:
                            {selectedPlugin.manifest_sha256.slice(0, 12)}…
                            {selectedPlugin.publisher_pubkey_fingerprint
                              ? ` · pubkey_fp:${selectedPlugin.publisher_pubkey_fingerprint.slice(0, 16)}…`
                              : ""}
                            {selectedPlugin.signed_at
                              ? ` · signed:${formatEpochTime(selectedPlugin.signed_at)}`
                              : ""}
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
                        <div
                          style={{
                            display: "flex",
                            gap: 6,
                            flexWrap: "wrap",
                            alignItems: "center",
                            fontSize: 11,
                          }}
                        >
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
                      <div
                        style={{
                          display: "flex",
                          justifyContent: "space-between",
                          alignItems: "center",
                          flexWrap: "wrap",
                          gap: 6,
                        }}
                      >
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
                                  style={{ marginTop: 3, minWidth: 18, minHeight: 18 }}
                                />
                                <div
                                  style={{
                                    display: "flex",
                                    flexDirection: "column",
                                    gap: 4,
                                    flex: 1,
                                    minWidth: 0,
                                  }}
                                >
                                  <div
                                    style={{
                                      display: "flex",
                                      gap: 6,
                                      alignItems: "center",
                                      flexWrap: "wrap",
                                    }}
                                  >
                                    <span
                                      style={{
                                        fontSize: 12,
                                        fontWeight: 700,
                                        fontFamily: "monospace",
                                        wordBreak: "break-word",
                                      }}
                                    >
                                      {formatCapabilityLabel(req.capability)}
                                    </span>
                                    {highRisk ? (
                                      <Badge tone="danger">高风险能力</Badge>
                                    ) : (
                                      <Badge tone="neutral">围栏受限</Badge>
                                    )}
                                  </div>
                                  <span
                                    style={{
                                      fontSize: 12,
                                      color: "var(--lumi-fg-secondary)",
                                      lineHeight: 1.45,
                                    }}
                                  >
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
                        <div
                          style={{
                            display: "flex",
                            gap: 12,
                            alignItems: "flex-end",
                            flexWrap: "wrap",
                          }}
                        >
                          <label
                            style={{
                              display: "inline-flex",
                              alignItems: "center",
                              gap: 6,
                              fontSize: 13,
                              minHeight: 44,
                            }}
                          >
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

                    {/* Scoped plugin secret storage (M5 SecretVault namespace) */}
                    {canPutSecret ? (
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
                        <div
                          style={{
                            display: "flex",
                            justifyContent: "space-between",
                            alignItems: "center",
                            flexWrap: "wrap",
                            gap: 6,
                          }}
                        >
                          <h3 style={{ margin: 0, fontSize: 14 }}>插件专属密钥 (SecretVault)</h3>
                          <span style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>
                            隔离前缀 plugin/{selectedPlugin.plugin_id}/secret/ · 卸载自动擦除
                          </span>
                        </div>
                        {declaredSecretKeys.length > 0 ? (
                          <div style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
                            <span style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>
                              清单声明密钥：
                            </span>
                            {declaredSecretKeys.map((k) => (
                              <Button
                                key={k}
                                size="sm"
                                variant={secretKeyDraft === k ? "primary" : "ghost"}
                                onClick={() => setSecretKeyDraft(k)}
                              >
                                {k}
                              </Button>
                            ))}
                          </div>
                        ) : null}
                        <div
                          style={{
                            display: "grid",
                            gridTemplateColumns: "repeat(auto-fit, minmax(200px, 1fr))",
                            gap: 8,
                          }}
                        >
                          <TextField
                            label="密钥名称 (secret_key)"
                            value={secretKeyDraft}
                            onChange={(event) => setSecretKeyDraft(event.target.value)}
                            placeholder={declaredSecretKeys[0] ?? "api_token"}
                          />
                          <TextField
                            label="密钥值 (secret_value)"
                            type="password"
                            autoComplete="new-password"
                            value={secretValueDraft}
                            onChange={(event) => setSecretValueDraft(event.target.value)}
                            placeholder="写入后不再回显明文"
                          />
                        </div>
                        <div>
                          <Button
                            size="sm"
                            disabled={
                              putSecretMutation.isPending ||
                              !secretKeyDraft.trim() ||
                              secretValueDraft.length === 0
                            }
                            onClick={() => putSecretMutation.mutate(selectedPlugin.plugin_id)}
                          >
                            {putSecretMutation.isPending ? "写入中…" : "保存插件密钥"}
                          </Button>
                        </div>
                      </div>
                    ) : null}

                    {/* Sandbox evaluation */}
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
                      <h3 style={{ margin: 0, fontSize: 14 }}>
                        {selectedPlugin.manifest.runtime === "wasm32"
                          ? "WASM32 围栏沙箱求值"
                          : "声明式贡献沙箱求值"}
                      </h3>
                      <div
                        style={{
                          display: "grid",
                          gridTemplateColumns: "repeat(auto-fit, minmax(220px, 1fr))",
                          gap: 8,
                        }}
                      >
                        <label
                          style={{
                            display: "flex",
                            flexDirection: "column",
                            gap: 4,
                            fontSize: 12,
                            fontWeight: 600,
                          }}
                        >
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

                      {selectedPlugin.manifest.runtime === "wasm32" ? (
                        <div
                          style={{
                            display: "grid",
                            gridTemplateColumns: "repeat(auto-fit, minmax(180px, 1fr))",
                            gap: 8,
                          }}
                        >
                          <TextField
                            label="用户输入（可选）"
                            value={evalUserInput}
                            onChange={(event) => setEvalUserInput(event.target.value)}
                            placeholder="传给 guest 的输入参数"
                          />
                          <TextField
                            label="选中文本（可选）"
                            value={evalSelectionText}
                            onChange={(event) => setEvalSelectionText(event.target.value)}
                            placeholder="当前选中片段"
                          />
                          <TextField
                            label="Fuel 上限（可选）"
                            type="number"
                            min={10_000}
                            max={25_000_000}
                            value={evalFuelLimit}
                            onChange={(event) => setEvalFuelLimit(event.target.value)}
                            placeholder="默认 5000000"
                          />
                        </div>
                      ) : null}

                      <Button
                        size="sm"
                        disabled={!canEvaluate || evaluateMutation.isPending}
                        onClick={() => evaluateMutation.mutate(selectedPlugin.plugin_id)}
                      >
                        {evaluateMutation.isPending ? "求值中…" : "在沙箱中运行贡献"}
                      </Button>
                      {evalResult ? (
                        <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                          {(evalResult.fuel_consumed != null || evalResult.runtime) ? (
                            <div style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
                              {evalResult.runtime ? (
                                <Badge tone={evalResult.runtime === "wasm32" ? "accent" : "neutral"}>
                                  runtime: {runtimeDisplayLabel(evalResult.runtime)}
                                </Badge>
                              ) : null}
                              {evalResult.fuel_consumed != null ? (
                                <Badge tone="accent">
                                  fuel_consumed: {evalResult.fuel_consumed.toLocaleString()}
                                </Badge>
                              ) : null}
                            </div>
                          ) : null}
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
                              fontFamily:
                                "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
                              fontSize: 12,
                              whiteSpace: "pre-wrap",
                              wordBreak: "break-word",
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
          <section
            role="tabpanel"
            aria-label="安装插件清单"
            style={{ display: "flex", flexDirection: "column", gap: 12 }}
          >
            <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
              <Button
                size="sm"
                variant={installMode === "package" ? "primary" : "secondary"}
                onClick={() => setInstallMode("package")}
              >
                签名包 (PluginPackageV1)
              </Button>
              <Button
                size="sm"
                variant={installMode === "manifest" ? "primary" : "secondary"}
                onClick={() => setInstallMode("manifest")}
              >
                本地清单 (PluginManifestV1)
              </Button>
            </div>

            {installMode === "package" ? (
              <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
                {!canInstallPackage ? (
                  <StatusBanner tone="warning" message="当前环境未提供签名包安装接口。" />
                ) : null}
                <div
                  style={{
                    display: "flex",
                    justifyContent: "space-between",
                    alignItems: "center",
                    flexWrap: "wrap",
                    gap: 8,
                  }}
                >
                  <span style={{ fontSize: 13, fontWeight: 600 }}>
                    上传或粘贴已签名的 PluginPackageV1 JSON（支持 declarative / wasm32）
                  </span>
                  <label style={{ fontSize: 12, color: "var(--lumi-fg-secondary)" }}>
                    选择 .json 包{" "}
                    <input
                      type="file"
                      accept=".json,application/json"
                      aria-label="选择 PluginPackageV1 文件"
                      onChange={(event) => {
                        const file = event.target.files?.[0];
                        if (!file) return;
                        void file.text().then((text) => setPackageJson(text));
                      }}
                    />
                  </label>
                </div>
                <textarea
                  aria-label="PluginPackageV1 JSON"
                  value={packageJson}
                  rows={10}
                  spellCheck={false}
                  onChange={(event) => setPackageJson(event.target.value)}
                  placeholder='{"package_version": 1, "manifest_raw_json": "{...}", "manifest_sha256": "<64-hex>", "wasm_base64": "...", "signature": {"alg": "ed25519", "publisher_key_id": "...", "pubkey_hex": "...", "signature_hex": "...", "signed_at": 1700000000000}}'
                  style={codeAreaStyle}
                />
                <div style={{ display: "flex", flexDirection: "column", gap: 6, fontSize: 12 }}>
                  {canManageTrustRoots ? (
                    <label style={{ display: "inline-flex", alignItems: "center", gap: 8, minHeight: 36 }}>
                      <input
                        type="checkbox"
                        checked={allowUnsignedDev}
                        onChange={(event) => setAllowUnsignedDev(event.target.checked)}
                      />
                      允许未签名本地开发包（allow_unsigned_dev，仅桌面本地或管理员可用）
                    </label>
                  ) : null}
                  <label style={{ display: "inline-flex", alignItems: "center", gap: 8, minHeight: 36 }}>
                    <input
                      type="checkbox"
                      checked={allowDowngrade}
                      onChange={(event) => setAllowDowngrade(event.target.checked)}
                    />
                    允许 SemVer 版本降级（allow_downgrade）
                  </label>
                  <label style={{ display: "inline-flex", alignItems: "center", gap: 8, minHeight: 36 }}>
                    <input
                      type="checkbox"
                      checked={allowPublisherChange}
                      onChange={(event) => setAllowPublisherChange(event.target.checked)}
                    />
                    允许更换发布者信任根（将自动重置全部授权并擦除旧插件密钥）
                  </label>
                </div>
                <Button
                  variant="primary"
                  disabled={
                    !canInstallPackage ||
                    installPackageMutation.isPending ||
                    packageJson.trim().length === 0
                  }
                  onClick={() => {
                    setNotice(null);
                    installPackageMutation.mutate();
                  }}
                >
                  {installPackageMutation.isPending ? "验签安装中…" : "验签并安装签名包"}
                </Button>
              </div>
            ) : (
              <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
                <div
                  style={{
                    display: "flex",
                    justifyContent: "space-between",
                    alignItems: "center",
                    flexWrap: "wrap",
                    gap: 8,
                  }}
                >
                  <span style={{ fontSize: 13, fontWeight: 600 }}>粘贴 PluginManifestV1 JSON</span>
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() =>
                      setManifestJson(JSON.stringify(SAMPLE_DECLARATIVE_MANIFEST, null, 2))
                    }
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
                  style={codeAreaStyle}
                />
                <Button
                  variant="primary"
                  disabled={
                    !canInstall || installMutation.isPending || manifestJson.trim().length === 0
                  }
                  onClick={() => {
                    setNotice(null);
                    installMutation.mutate();
                  }}
                >
                  {installMutation.isPending ? "安装中…" : "零权限安装插件"}
                </Button>
              </div>
            )}
          </section>
        ) : null}

        {activeTab === "registry" ? (
          <section
            role="tabpanel"
            aria-label="签名插件仓库"
            style={{ display: "flex", flexDirection: "column", gap: 12 }}
          >
            {!canFetchRegistry ? (
              <StatusBanner tone="warning" message="当前环境未提供插件仓库拉取接口。" />
            ) : null}
            <div style={{ display: "flex", gap: 8, alignItems: "flex-end", flexWrap: "wrap" }}>
              <div style={{ flex: "1 1 280px" }}>
                <TextField
                  label="签名仓库 HTTPS URL"
                  type="url"
                  value={registryUrl}
                  onChange={(event) => setRegistryUrl(event.target.value)}
                  placeholder="https://plugins.example.com/registry-v1.json"
                />
              </div>
              <Button
                variant="primary"
                disabled={
                  !canFetchRegistry ||
                  fetchRegistryMutation.isPending ||
                  registryUrl.trim().length === 0
                }
                onClick={() => {
                  setNotice(null);
                  fetchRegistryMutation.mutate();
                }}
              >
                {fetchRegistryMutation.isPending ? "拉取验签中…" : "拉取并验签仓库索引"}
              </Button>
            </div>
            <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>
              仅允许公开 HTTPS 端点（服务端强制 SSRF 防护、禁用重定向、校验 Ed25519 签名、过期时间与单调递增值水位线防回滚）。
            </div>

            {registryIndex ? (
              <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
                <div
                  style={{
                    padding: 12,
                    borderRadius: "var(--lumi-radius-md)",
                    border: "1px solid var(--lumi-border)",
                    background: "var(--lumi-bg-subtle)",
                    display: "flex",
                    flexDirection: "column",
                    gap: 6,
                  }}
                >
                  <div style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
                    <strong style={{ fontSize: 14 }}>{registryIndex.registry_name}</strong>
                    <Badge tone="success">Ed25519 已验签 · 防回滚</Badge>
                    <Badge tone="neutral">序列号 #{registryIndex.sequence}</Badge>
                    <Badge tone="neutral">key: {registryIndex.signature.publisher_key_id}</Badge>
                  </div>
                  <div style={{ fontSize: 11, color: "var(--lumi-fg-secondary)" }}>
                    签发：{formatEpochTime(registryIndex.issued_at)} · 过期：
                    {formatEpochTime(registryIndex.expires_at)}
                  </div>
                </div>

                <div style={{ display: "flex", gap: 12, flexWrap: "wrap", fontSize: 12 }}>
                  <label style={{ display: "inline-flex", alignItems: "center", gap: 6 }}>
                    <input
                      type="checkbox"
                      checked={registryAllowDowngrade}
                      onChange={(event) => setRegistryAllowDowngrade(event.target.checked)}
                    />
                    允许降级
                  </label>
                  <label style={{ display: "inline-flex", alignItems: "center", gap: 6 }}>
                    <input
                      type="checkbox"
                      checked={registryAllowPublisherChange}
                      onChange={(event) => setRegistryAllowPublisherChange(event.target.checked)}
                    />
                    允许更换发布者（重置授权与密钥）
                  </label>
                </div>

                {registryIndex.plugins.length === 0 ? (
                  <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>
                    该仓库索引暂未收录插件。
                  </div>
                ) : (
                  registryIndex.plugins.map((entry) => (
                    <div
                      key={`${entry.id}@${entry.version}`}
                      style={{
                        padding: 12,
                        borderRadius: "var(--lumi-radius-md)",
                        border: "1px solid var(--lumi-border)",
                        background: "var(--lumi-bg-surface)",
                        display: "flex",
                        justifyContent: "space-between",
                        alignItems: "flex-start",
                        gap: 10,
                        flexWrap: "wrap",
                      }}
                    >
                      <div style={{ flex: "1 1 260px", minWidth: 0, display: "flex", flexDirection: "column", gap: 4 }}>
                        <div style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
                          <strong style={{ fontSize: 14 }}>{entry.name}</strong>
                          <Badge tone="neutral">v{entry.version}</Badge>
                          <Badge tone={entry.runtime === "wasm32" ? "accent" : "neutral"}>
                            {runtimeDisplayLabel(entry.runtime)}
                          </Badge>
                          <Badge tone="neutral">key: {entry.publisher_key_id}</Badge>
                        </div>
                        <div style={{ fontSize: 12, color: "var(--lumi-fg-secondary)" }}>
                          {entry.description}
                        </div>
                        <div
                          style={{
                            fontSize: 11,
                            color: "var(--lumi-fg-muted)",
                            fontFamily: "monospace",
                            wordBreak: "break-all",
                          }}
                        >
                          {entry.id} · manifest:{entry.manifest_sha256.slice(0, 12)}…
                          {entry.entry_sha256 ? ` · wasm:${entry.entry_sha256.slice(0, 12)}…` : ""}
                        </div>
                      </div>
                      <Button
                        size="sm"
                        variant="primary"
                        disabled={!canInstallFromRegistry || installFromRegistryMutation.isPending}
                        onClick={() => installFromRegistryMutation.mutate(entry.id)}
                      >
                        {installFromRegistryMutation.isPending ? "安装中…" : "从仓库安装"}
                      </Button>
                    </div>
                  ))
                )}
              </div>
            ) : null}
          </section>
        ) : null}

        {activeTab === "trust_roots" ? (
          <section
            role="tabpanel"
            aria-label="发布者信任根"
            style={{ display: "flex", flexDirection: "column", gap: 12 }}
          >
            <StatusBanner
              tone={canManageTrustRoots ? "warning" : "info"}
              message={
                canManageTrustRoots
                  ? "安全机制：信任根按 Key ID 与 SHA-256 公钥指纹双重钉扎。吊销操作为永久墓碑（不可删除、不可用同一 Key ID 或公钥指纹重新注册），关联签名插件将在每次求值与租户加载时自动停用。"
                  : "当前为普通成员账号：仅实例管理员可添加或永久吊销服务端发布者信任根（当前为只读视图）。"
              }
            />

            {canManageTrustRoots && canAddTrustRoot ? (
              <form
                onSubmit={(event) => {
                  event.preventDefault();
                  if (addTrustRootMutation.isPending) return;
                  setNotice(null);
                  addTrustRootMutation.mutate();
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
                <h3 style={{ margin: 0, fontSize: 14 }}>添加 Ed25519 发布者信任根</h3>
                <div
                  style={{
                    display: "grid",
                    gridTemplateColumns: "repeat(auto-fit, minmax(190px, 1fr))",
                    gap: 8,
                  }}
                >
                  <TextField
                    label="Key ID"
                    value={rootKeyId}
                    onChange={(event) => setRootKeyId(event.target.value)}
                    placeholder="pub.lumirss.official-2026"
                    required
                  />
                  <TextField
                    label="发布者标签"
                    value={rootLabel}
                    onChange={(event) => setRootLabel(event.target.value)}
                    placeholder="LumiRSS Official Publisher"
                    required
                  />
                </div>
                <TextField
                  label="Ed25519 公钥 (64 位 Hex)"
                  value={rootPubkeyHex}
                  onChange={(event) => setRootPubkeyHex(event.target.value)}
                  placeholder="64 个十六进制字符..."
                  style={{ fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace" }}
                  required
                />
                <div>
                  <Button
                    type="submit"
                    size="sm"
                    variant="primary"
                    disabled={addTrustRootMutation.isPending}
                  >
                    {addTrustRootMutation.isPending ? "添加中…" : "添加信任根"}
                  </Button>
                </div>
              </form>
            ) : null}

            {!canListTrustRoots ? (
              <StatusBanner tone="warning" message="当前环境未提供信任根列表接口。" />
            ) : trustRootsQuery.isError ? (
              <StatusBanner tone="danger" message={errorText(trustRootsQuery.error)} />
            ) : trustRootsQuery.isLoading ? (
              <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>正在加载信任根…</div>
            ) : trustRoots.length === 0 ? (
              <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>
                尚未配置任何发布者信任根。
              </div>
            ) : (
              <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                {trustRoots.map((root) => {
                  const revoked = root.revoked_at !== null;
                  return (
                    <div
                      key={root.key_id}
                      style={{
                        padding: 12,
                        borderRadius: "var(--lumi-radius-md)",
                        border: revoked
                          ? "1px solid color-mix(in srgb, var(--lumi-danger) 40%, var(--lumi-border))"
                          : "1px solid var(--lumi-border)",
                        background: revoked ? "var(--lumi-bg-subtle)" : "var(--lumi-bg-surface)",
                        display: "flex",
                        justifyContent: "space-between",
                        alignItems: "flex-start",
                        gap: 10,
                        flexWrap: "wrap",
                      }}
                    >
                      <div style={{ flex: "1 1 260px", minWidth: 0, display: "flex", flexDirection: "column", gap: 4 }}>
                        <div style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
                          <strong style={{ fontSize: 13 }}>{root.label}</strong>
                          <Badge tone="neutral">{root.key_id}</Badge>
                          <Badge tone={revoked ? "danger" : "success"}>
                            {revoked ? "已永久吊销 (墓碑)" : "已信任"}
                          </Badge>
                        </div>
                        <div
                          style={{
                            fontSize: 11,
                            color: "var(--lumi-fg-muted)",
                            fontFamily: "monospace",
                            wordBreak: "break-all",
                          }}
                        >
                          fp: {root.fingerprint_sha256}
                        </div>
                        <div style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>
                          添加：{formatEpochTime(root.added_at)}
                          {revoked ? ` · 吊销于：${formatEpochTime(root.revoked_at)}` : ""}
                        </div>
                      </div>
                      {canManageTrustRoots && canRevokeTrustRoot && !revoked ? (
                        <Button
                          size="sm"
                          variant="danger"
                          disabled={revokeTrustRootMutation.isPending}
                          onClick={() => revokeTrustRootMutation.mutate(root.key_id)}
                        >
                          永久吊销
                        </Button>
                      ) : null}
                    </div>
                  );
                })}
              </div>
            )}
          </section>
        ) : null}

        {activeTab === "audit" ? (
          <section
            role="tabpanel"
            aria-label="能力审计日志"
            style={{ display: "flex", flexDirection: "column", gap: 10 }}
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
              <div
                style={{
                  overflowX: "auto",
                  border: "1px solid var(--lumi-border)",
                  borderRadius: "var(--lumi-radius-md)",
                }}
              >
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
                        <td style={tdStyle}>{formatEpochTime(entry.created_at)}</td>
                        <td style={{ ...tdStyle, fontFamily: "monospace" }}>{entry.plugin_id}</td>
                        <td style={{ ...tdStyle, fontFamily: "monospace" }}>{entry.capability}</td>
                        <td style={tdStyle}>
                          <Badge tone={entry.decision === "allow" ? "success" : "danger"}>
                            {entry.decision}
                          </Badge>
                        </td>
                        <td style={tdStyle}>{entry.reason}</td>
                        <td
                          style={{
                            ...tdStyle,
                            fontFamily: "monospace",
                            color: "var(--lumi-fg-muted)",
                          }}
                        >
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
