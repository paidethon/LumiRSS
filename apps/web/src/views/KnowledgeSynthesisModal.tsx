import React, { useMemo, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type {
  AgentProposal,
  AgentProposalKind,
  AgentProposerKind,
  CitationAnchor,
  DirectoryExportReport,
  ExportTargetKind,
  KnowledgeEdge,
  KnowledgeEntity,
  KnowledgeEntityKind,
  KnowledgeRelation,
  LumiTransport,
  ProposedDomainCommand,
  SynthesisExportBundle,
  SynthesisNoteKind,
} from "@lumi/contracts";
import {
  Badge,
  Button,
  CitationChip,
  ModalDialog,
  StatusBanner,
  TextField,
} from "@lumi/ui";

export type KnowledgeSynthesisTab = "graph" | "digests" | "export";

export interface KnowledgeSynthesisModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  transport: LumiTransport;
  activeDocumentId?: string | null;
  initialTab?: KnowledgeSynthesisTab;
  onJumpToCitation: (anchor: CitationAnchor) => void;
  onGraphChanged?: () => void;
}

const ENTITY_KIND_LABELS: Record<KnowledgeEntityKind, string> = {
  person: "人物",
  concept: "概念",
  term: "术语",
  place: "地点",
  work: "作品",
  org: "组织",
};

const RELATION_LABELS: Record<KnowledgeRelation, string> = {
  related_to: "相关",
  co_occurs_with: "共现",
  cites: "引用",
  derived_from: "衍生自",
  contradicts: "矛盾",
};

const PROPOSAL_KIND_LABELS: Record<AgentProposalKind, string> = {
  entity: "实体提案",
  edge: "关系提案",
  note: "笔记提案",
  annotation: "批注提案",
  vocab_card: "生词卡提案",
};

const PROPOSER_KIND_META: Record<
  AgentProposerKind,
  { label: string; tone: "neutral" | "warning" | "accent" }
> = {
  synthesis: { label: "synthesis · 内置合成", tone: "neutral" },
  plugin: { label: "plugin · 插件沙箱", tone: "warning" },
  mcp: { label: "mcp · 外部 MCP", tone: "accent" },
};

const NOTE_KIND_LABELS: Record<SynthesisNoteKind, string> = {
  synthesis: "综合笔记",
  character_card: "人物卡",
  thesis_card: "论点卡",
  highlight_digest: "划线摘录",
  daily_digest: "每日简报",
};

const PROPOSED_OP_NAMES: Record<ProposedDomainCommand["op"], string> = {
  propose_knowledge_entity: "ProposeKnowledgeEntity",
  propose_knowledge_edge: "ProposeKnowledgeEdge",
  propose_synthesis_note: "ProposeSynthesisNote",
  propose_annotation: "ProposeAnnotation",
  propose_vocab_card: "ProposeVocabCard",
};

interface ParsedProposalPreview {
  title: string | null;
  summaryMd: string | null;
  citations: CitationAnchor[];
  command: ProposedDomainCommand | null;
  legacyEntries: Array<[string, string]>;
}

function isCitationAnchorArray(val: unknown): val is CitationAnchor[] {
  if (!Array.isArray(val)) return false;
  return val.every(
    (item) =>
      typeof item === "object" &&
      item !== null &&
      typeof (item as Record<string, unknown>).document_id === "string" &&
      typeof (item as Record<string, unknown>).chapter_index === "number" &&
      typeof (item as Record<string, unknown>).block_index === "number" &&
      typeof (item as Record<string, unknown>).sentence_index === "number" &&
      typeof (item as Record<string, unknown>).quote_prefix === "string",
  );
}

function asProposedDomainCommand(val: unknown): ProposedDomainCommand | null {
  if (typeof val !== "object" || val === null || Array.isArray(val)) return null;
  const obj = val as Record<string, unknown>;
  switch (obj.op) {
    case "propose_knowledge_entity":
      if (typeof obj.canonical_name === "string" && typeof obj.entity_kind === "string") {
        return {
          op: "propose_knowledge_entity",
          entity_kind: obj.entity_kind as KnowledgeEntityKind,
          canonical_name: obj.canonical_name,
          aliases: Array.isArray(obj.aliases)
            ? obj.aliases.filter((a): a is string => typeof a === "string")
            : [],
          description: typeof obj.description === "string" ? obj.description : "",
          base_updated_hlc:
            typeof obj.base_updated_hlc === "number" ? obj.base_updated_hlc : null,
        };
      }
      return null;
    case "propose_knowledge_edge":
      if (
        typeof obj.relation === "string" &&
        typeof obj.from_entity_id === "string" &&
        typeof obj.to_entity_id === "string"
      ) {
        return {
          op: "propose_knowledge_edge",
          relation: obj.relation as KnowledgeRelation,
          from_entity_id: obj.from_entity_id,
          to_entity_id: obj.to_entity_id,
          strength_milli: typeof obj.strength_milli === "number" ? obj.strength_milli : 500,
          evidence: isCitationAnchorArray(obj.evidence) ? obj.evidence : [],
          base_updated_hlc:
            typeof obj.base_updated_hlc === "number" ? obj.base_updated_hlc : null,
        };
      }
      return null;
    case "propose_synthesis_note":
      if (typeof obj.title === "string" && typeof obj.markdown === "string") {
        return {
          op: "propose_synthesis_note",
          title: obj.title,
          note_kind: (typeof obj.note_kind === "string"
            ? obj.note_kind
            : "synthesis") as SynthesisNoteKind,
          markdown: obj.markdown,
          entity_ids: Array.isArray(obj.entity_ids)
            ? obj.entity_ids.filter((id): id is string => typeof id === "string")
            : [],
          anchors: isCitationAnchorArray(obj.anchors) ? obj.anchors : [],
        };
      }
      return null;
    case "propose_annotation":
      if (typeof obj.document_id === "string" && typeof obj.quote_text === "string") {
        return {
          op: "propose_annotation",
          document_id: obj.document_id,
          chapter_index: typeof obj.chapter_index === "number" ? obj.chapter_index : 0,
          start_block: typeof obj.start_block === "number" ? obj.start_block : 0,
          start_sentence: typeof obj.start_sentence === "number" ? obj.start_sentence : 0,
          end_block: typeof obj.end_block === "number" ? obj.end_block : 0,
          end_sentence: typeof obj.end_sentence === "number" ? obj.end_sentence : 0,
          quote_text: obj.quote_text,
          note_text: typeof obj.note_text === "string" ? obj.note_text : "",
          color: typeof obj.color === "string" ? obj.color : "amber",
          revision_id: typeof obj.revision_id === "string" ? obj.revision_id : null,
        };
      }
      return null;
    case "propose_vocab_card":
      if (typeof obj.word === "string" && typeof obj.definition === "string") {
        return {
          op: "propose_vocab_card",
          word: obj.word,
          normalized_lemma:
            typeof obj.normalized_lemma === "string" ? obj.normalized_lemma : obj.word,
          phonetic: typeof obj.phonetic === "string" ? obj.phonetic : null,
          definition: obj.definition,
          translation: typeof obj.translation === "string" ? obj.translation : null,
          document_id: typeof obj.document_id === "string" ? obj.document_id : null,
          chapter_index: typeof obj.chapter_index === "number" ? obj.chapter_index : 0,
          block_index: typeof obj.block_index === "number" ? obj.block_index : 0,
          sentence_index: typeof obj.sentence_index === "number" ? obj.sentence_index : 0,
          context_sentence: typeof obj.context_sentence === "string" ? obj.context_sentence : "",
          source_title: typeof obj.source_title === "string" ? obj.source_title : null,
        };
      }
      return null;
    default:
      return null;
  }
}

function parseProposalPayload(proposal: AgentProposal): ParsedProposalPreview {
  try {
    const parsed: unknown = JSON.parse(proposal.payload_json);
    if (typeof parsed === "object" && parsed !== null && !Array.isArray(parsed)) {
      const record = parsed as Record<string, unknown>;
      const directCommand = asProposedDomainCommand(record);
      if (directCommand) {
        return {
          title: null,
          summaryMd: null,
          citations: [],
          command: directCommand,
          legacyEntries: [],
        };
      }
      const wrappedCommand = asProposedDomainCommand(record.command);
      if (wrappedCommand) {
        return {
          title: typeof record.title === "string" && record.title.trim() ? record.title.trim() : null,
          summaryMd:
            typeof record.summary_md === "string" && record.summary_md.trim()
              ? record.summary_md.trim()
              : null,
          citations: isCitationAnchorArray(record.citations) ? record.citations : [],
          command: wrappedCommand,
          legacyEntries: [],
        };
      }
      const legacyEntries: Array<[string, string]> = [];
      for (const [k, v] of Object.entries(record)) {
        if (v === null || v === undefined) continue;
        const formatted =
          typeof v === "string"
            ? v
            : Array.isArray(v)
              ? v.map((item) => (typeof item === "string" ? item : JSON.stringify(item))).join("、")
              : typeof v === "object"
                ? JSON.stringify(v)
                : String(v);
        if (formatted.length > 0) {
          legacyEntries.push([
            k,
            formatted.length > 180 ? `${formatted.slice(0, 180)}…` : formatted,
          ]);
        }
      }
      return {
        title: null,
        summaryMd: null,
        citations: isCitationAnchorArray(record.citations) ? record.citations : [],
        command: null,
        legacyEntries,
      };
    }
  } catch {
    // Fall back to raw text preview
  }
  return {
    title: null,
    summaryMd: null,
    citations: [],
    command: null,
    legacyEntries: [],
  };
}

function errorText(err: unknown): string {
  if (err instanceof Error && err.message.trim()) return err.message;
  if (typeof err === "string" && err.trim()) return err;
  return "未知错误";
}

function summarizeProposalPayload(proposal: AgentProposal): string {
  try {
    const parsed: unknown = JSON.parse(proposal.payload_json);
    if (typeof parsed === "object" && parsed !== null) {
      const record = parsed as Record<string, unknown>;
      const title =
        typeof record.canonical_name === "string"
          ? record.canonical_name
          : typeof record.title === "string"
            ? record.title
            : typeof record.relation === "string"
              ? `${String(record.from_entity_id ?? "?")} —[${record.relation}]→ ${String(record.to_entity_id ?? "?")}`
              : null;
      const desc =
        typeof record.description === "string" && record.description.trim()
          ? `：${record.description.trim()}`
          : "";
      if (title) return `${title}${desc}`;
    }
  } catch {
    // Fall back to raw JSON preview
  }
  return proposal.payload_json.length > 180
    ? `${proposal.payload_json.slice(0, 180)}…`
    : proposal.payload_json;
}

function triggerZipDownload(filename: string, bytes: Uint8Array): void {
  try {
    if (typeof URL.createObjectURL !== "function") return;
    const copy = new Uint8Array(bytes.byteLength);
    copy.set(bytes);
    const blob = new Blob([copy.buffer], { type: "application/zip" });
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
  minHeight: 40,
  padding: "6px 10px",
  borderRadius: "var(--lumi-radius-md)",
  border: "1px solid var(--lumi-border)",
  background: "var(--lumi-bg-surface)",
  color: "var(--lumi-fg-primary)",
  fontSize: 13,
};

export function KnowledgeSynthesisModal({
  open,
  onOpenChange,
  transport,
  activeDocumentId = null,
  initialTab = "graph",
  onJumpToCitation,
  onGraphChanged,
}: KnowledgeSynthesisModalProps): React.ReactElement {
  const queryClient = useQueryClient();
  const [activeTab, setActiveTab] = useState<KnowledgeSynthesisTab>(initialTab);
  const [notice, setNotice] = useState<{
    tone: "info" | "success" | "warning" | "danger";
    message: string;
  } | null>(null);

  // Entity merge state
  const [mergeEntityId, setMergeEntityId] = useState<string | null>(null);
  const [mergeTargetName, setMergeTargetName] = useState("");
  const [mergeExtraAliases, setMergeExtraAliases] = useState("");

  // Digest state
  const [digestDate, setDigestDate] = useState("");
  const [digestForce, setDigestForce] = useState(false);

  // Export state
  const [exportFormat, setExportFormat] = useState<ExportTargetKind>("obsidian_vault");
  const [includeDigests, setIncludeDigests] = useState(true);
  const [overwriteConflicts, setOverwriteConflicts] = useState(false);
  const [exportBundle, setExportBundle] = useState<SynthesisExportBundle | null>(null);
  const [selectedExportPath, setSelectedExportPath] = useState<string | null>(null);
  const [directoryPath, setDirectoryPath] = useState("");
  const [directoryReport, setDirectoryReport] = useState<DirectoryExportReport | null>(null);

  const canGetGraph = typeof transport.getKnowledgeGraph === "function";
  const canExtract = typeof transport.extractKnowledge === "function";
  const canConfirm = typeof transport.confirmAgentProposal === "function";
  const canDiscard = typeof transport.discardAgentProposal === "function";
  const canMerge = typeof transport.mergeKnowledgeEntity === "function";
  const canListDigests = typeof transport.listDailyDigests === "function";
  const canGenerateDigest = typeof transport.generateDailyDigest === "function";
  const canExportBundle = typeof transport.exportSynthesisBundle === "function";
  const canDownloadZip = typeof transport.downloadSynthesisZip === "function";
  const canExportDir = typeof transport.exportSynthesisDirectory === "function";

  const graphQuery = useQuery({
    queryKey: ["knowledge-graph"],
    enabled: open && activeTab === "graph" && canGetGraph,
    queryFn: () => {
      if (typeof transport.getKnowledgeGraph !== "function") {
        return Promise.reject(new Error("getKnowledgeGraph unavailable"));
      }
      return transport.getKnowledgeGraph();
    },
  });

  const digestsQuery = useQuery({
    queryKey: ["daily-digests"],
    enabled: open && activeTab === "digests" && canListDigests,
    queryFn: () => {
      if (typeof transport.listDailyDigests !== "function") {
        return Promise.resolve([]);
      }
      return transport.listDailyDigests(14);
    },
  });

  const entityNameMap = useMemo(() => {
    const map = new Map<string, string>();
    for (const entity of graphQuery.data?.entities ?? []) {
      map.set(entity.id, entity.canonical_name);
    }
    return map;
  }, [graphQuery.data]);

  const pendingProposals = useMemo(
    () =>
      (graphQuery.data?.proposals ?? []).filter(
        (p) => p.state === "draft" || p.state === "needs_confirmation",
      ),
    [graphQuery.data],
  );

  const extractMutation = useMutation({
    mutationFn: (documentIds: string[] | null) => {
      if (typeof transport.extractKnowledge !== "function") {
        return Promise.reject(new Error("当前环境未提供知识提取接口"));
      }
      return transport.extractKnowledge({
        document_ids: documentIds,
        auto_confirm: false,
      });
    },
    onSuccess: (res) => {
      setNotice({
        tone: "success",
        message: `已扫描 ${res.evaluated_documents} 篇文档（${res.fenced_spans_scanned} 条围栏片段），生成 ${res.proposals_created} 条待确认提案。`,
      });
      void queryClient.invalidateQueries({ queryKey: ["knowledge-graph"] });
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
      onGraphChanged?.();
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const confirmMutation = useMutation({
    mutationFn: (proposalId: string) => {
      if (typeof transport.confirmAgentProposal !== "function") {
        return Promise.reject(new Error("当前环境未提供提案确认接口"));
      }
      return transport.confirmAgentProposal(proposalId);
    },
    onSuccess: (res) => {
      setNotice({
        tone: "success",
        message: `提案已确认并提交至事件日志（head_seq #${res.head_seq}）`,
      });
      void queryClient.invalidateQueries({ queryKey: ["knowledge-graph"] });
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
      onGraphChanged?.();
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const discardMutation = useMutation({
    mutationFn: (proposalId: string) => {
      if (typeof transport.discardAgentProposal !== "function") {
        return Promise.reject(new Error("当前环境未提供提案丢弃接口"));
      }
      return transport.discardAgentProposal(proposalId);
    },
    onSuccess: () => {
      setNotice({ tone: "info", message: "已丢弃该条 Agent 提案" });
      void queryClient.invalidateQueries({ queryKey: ["knowledge-graph"] });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const mergeMutation = useMutation({
    mutationFn: () => {
      if (!mergeEntityId || typeof transport.mergeKnowledgeEntity !== "function") {
        return Promise.reject(new Error("当前环境未提供实体合并接口"));
      }
      const canonical = mergeTargetName.trim();
      if (!canonical) {
        return Promise.reject(new Error("请填写合并后的标准名称"));
      }
      const aliases = mergeExtraAliases
        .split(/[,，]/)
        .map((s) => s.trim())
        .filter(Boolean);
      return transport.mergeKnowledgeEntity({
        old_entity_id: mergeEntityId,
        new_canonical_name: canonical,
        extra_aliases: aliases.length > 0 ? aliases : null,
      });
    },
    onSuccess: (res) => {
      setMergeEntityId(null);
      setMergeTargetName("");
      setMergeExtraAliases("");
      setNotice({ tone: "success", message: `实体已合并（head_seq #${res.head_seq}）` });
      void queryClient.invalidateQueries({ queryKey: ["knowledge-graph"] });
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
      onGraphChanged?.();
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const generateDigestMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.generateDailyDigest !== "function") {
        return Promise.reject(new Error("当前环境未提供每日简报生成接口"));
      }
      return transport.generateDailyDigest({
        digest_date: digestDate.trim() || null,
        force: digestForce,
        provider_id: null,
      });
    },
    onSuccess: (record) => {
      setNotice({ tone: "success", message: `已生成每日简报《${record.title}》` });
      queryClient.setQueryData(
        ["daily-digests"],
        (prev: typeof digestsQuery.data) => {
          const list = prev ?? [];
          return [record, ...list.filter((item) => item.id !== record.id)];
        },
      );
      void queryClient.invalidateQueries({ queryKey: ["daily-digests"] });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const exportBundleMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.exportSynthesisBundle !== "function") {
        return Promise.reject(new Error("当前环境未提供 Markdown 包导出接口"));
      }
      return transport.exportSynthesisBundle({
        format: exportFormat,
        include_digests: includeDigests,
        overwrite_conflicts: overwriteConflicts,
      });
    },
    onSuccess: (bundle) => {
      setExportBundle(bundle);
      setSelectedExportPath(bundle.files[0]?.rel_path ?? null);
      setNotice({
        tone: "success",
        message: `已生成 ${bundle.files.length} 个 Markdown 文件（${bundle.entity_count} 实体 · ${bundle.note_count} 笔记 · ${bundle.digest_count} 简报）`,
      });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const downloadZipMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.downloadSynthesisZip !== "function") {
        return Promise.reject(new Error("当前环境未提供 Vault ZIP 下载接口"));
      }
      return transport.downloadSynthesisZip({
        format: exportFormat,
        include_digests: includeDigests,
        overwrite_conflicts: overwriteConflicts,
      });
    },
    onSuccess: (bytes) => {
      const filename =
        exportFormat === "obsidian_vault" ? "lumirss-obsidian-vault.zip" : "lumirss-markdown.zip";
      triggerZipDownload(filename, bytes);
      setNotice({
        tone: "success",
        message: `已导出 ${filename}（${bytes.byteLength.toLocaleString()} 字节）`,
      });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const exportDirMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.exportSynthesisDirectory !== "function") {
        return Promise.reject(new Error("仅桌面本地模式支持直接写入本地目录"));
      }
      const root = directoryPath.trim();
      if (!root) {
        return Promise.reject(new Error("请填写目标本地目录路径"));
      }
      return transport.exportSynthesisDirectory(root, {
        format: exportFormat,
        include_digests: includeDigests,
        overwrite_conflicts: overwriteConflicts,
      });
    },
    onSuccess: (report) => {
      setDirectoryReport(report);
      setNotice({
        tone: report.conflicts.length > 0 ? "warning" : "success",
        message: `目录导出完成：写入 ${report.written_files}，跳过未变更 ${report.skipped_unchanged}，保留用户区块 ${report.preserved_user_sections}，冲突 ${report.conflicts.length}`,
      });
    },
    onError: (err) => setNotice({ tone: "danger", message: errorText(err) }),
  });

  const handleCitationJump = (anchor: CitationAnchor): void => {
    onOpenChange(false);
    onJumpToCitation(anchor);
  };

  const selectedFile =
    exportBundle?.files.find((f) => f.rel_path === selectedExportPath) ??
    exportBundle?.files[0] ??
    null;

  const graph = graphQuery.data;
  const digests = digestsQuery.data ?? [];

  return (
    <ModalDialog
      open={open}
      onOpenChange={onOpenChange}
      title="知识图谱与简报"
      description="基于防剧透围栏的实体关系图谱、待确认 Agent 提案、带引用每日简报与 Obsidian Vault 导出。"
      maxWidth={780}
    >
      <div style={{ display: "flex", flexDirection: "column", gap: 14 }}>
        <div role="tablist" aria-label="知识合成视图切换" style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
          <Button
            size="sm"
            role="tab"
            aria-selected={activeTab === "graph"}
            variant={activeTab === "graph" ? "primary" : "secondary"}
            onClick={() => setActiveTab("graph")}
          >
            知识图谱与提案
          </Button>
          <Button
            size="sm"
            role="tab"
            aria-selected={activeTab === "digests"}
            variant={activeTab === "digests" ? "primary" : "secondary"}
            onClick={() => setActiveTab("digests")}
          >
            每日简报 ({digests.length})
          </Button>
          <Button
            size="sm"
            role="tab"
            aria-selected={activeTab === "export"}
            variant={activeTab === "export" ? "primary" : "secondary"}
            onClick={() => setActiveTab("export")}
          >
            Obsidian / Markdown 导出
          </Button>
        </div>

        {notice ? (
          <StatusBanner
            tone={notice.tone}
            message={notice.message}
            onDismiss={() => setNotice(null)}
          />
        ) : null}

        {activeTab === "graph" ? (
          <section role="tabpanel" aria-label="知识图谱与提案" style={{ display: "flex", flexDirection: "column", gap: 14 }}>
            {!canGetGraph ? (
              <StatusBanner tone="warning" message="当前环境未提供知识图谱接口。" />
            ) : graphQuery.isError ? (
              <StatusBanner tone="danger" message={errorText(graphQuery.error)} />
            ) : (
              <>
                <dl
                  aria-label="知识图谱统计"
                  style={{
                    margin: 0,
                    display: "grid",
                    gridTemplateColumns: "repeat(auto-fit, minmax(96px, 1fr))",
                    gap: 8,
                    padding: "10px 12px",
                    borderRadius: "var(--lumi-radius-md)",
                    border: "1px solid var(--lumi-border)",
                    background: "var(--lumi-bg-subtle)",
                  }}
                >
                  <StatCell label="实体" value={graph?.entities.length ?? 0} />
                  <StatCell label="关系边" value={graph?.edges.length ?? 0} />
                  <StatCell label="主题聚类" value={graph?.clusters.length ?? 0} />
                  <StatCell label="综合笔记" value={graph?.notes.length ?? 0} />
                  <StatCell
                    label="待确认提案"
                    value={pendingProposals.length}
                    accent={pendingProposals.length > 0}
                  />
                </dl>

                <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                  {activeDocumentId && canExtract ? (
                    <Button
                      size="sm"
                      variant="primary"
                      disabled={extractMutation.isPending}
                      onClick={() => extractMutation.mutate([activeDocumentId])}
                    >
                      {extractMutation.isPending ? "提取中…" : "扫描当前文档"}
                    </Button>
                  ) : null}
                  {canExtract ? (
                    <Button
                      size="sm"
                      disabled={extractMutation.isPending}
                      onClick={() => extractMutation.mutate(null)}
                    >
                      {extractMutation.isPending ? "提取中…" : "扫描全部已读围栏"}
                    </Button>
                  ) : null}
                </div>

                {graphQuery.isLoading ? (
                  <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>
                    正在加载知识图谱投影…
                  </div>
                ) : null}

                {/* Pending AgentProposals */}
                <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                  <h3 style={{ margin: 0, fontSize: 14 }}>
                    待确认 Agent 提案 ({pendingProposals.length})
                  </h3>
                  {pendingProposals.length === 0 ? (
                    <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>
                      暂无待确认提案。点击“扫描当前文档”或“扫描全部已读围栏”生成候选实体与关系。
                    </div>
                  ) : (
                    pendingProposals.map((proposal) => {
                      const proposerMeta = PROPOSER_KIND_META[proposal.proposer_kind] ?? {
                        label: String(proposal.proposer_kind),
                        tone: "neutral" as const,
                      };
                      return (
                        <div
                          key={proposal.id}
                          style={{
                            padding: 12,
                            borderRadius: "var(--lumi-radius-md)",
                            border: "1px solid var(--lumi-accent)",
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
                              alignItems: "center",
                              gap: 8,
                              flexWrap: "wrap",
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
                              <Badge tone="accent">
                                {PROPOSAL_KIND_LABELS[proposal.proposal_kind]}
                              </Badge>
                              <Badge tone={proposerMeta.tone}>{proposerMeta.label}</Badge>
                              <Badge tone="neutral" title={`提案者 ID: ${proposal.proposer_id}`}>
                                {proposal.proposer_id}
                              </Badge>
                              <Badge tone={proposal.scan_scope === "full" ? "success" : "warning"}>
                                {proposal.scan_scope === "full" ? "全量扫描" : "围栏局部"}
                              </Badge>
                              <Badge tone="neutral">{proposal.state}</Badge>
                            </div>
                            <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                              <Button
                                size="sm"
                                variant="primary"
                                disabled={!canConfirm || confirmMutation.isPending}
                                onClick={() => confirmMutation.mutate(proposal.id)}
                              >
                                确认入库
                              </Button>
                              <Button
                                size="sm"
                                variant="ghost"
                                disabled={!canDiscard || discardMutation.isPending}
                                onClick={() => discardMutation.mutate(proposal.id)}
                              >
                                丢弃
                              </Button>
                            </div>
                          </div>
                          <ProposalCommandPreview
                            proposal={proposal}
                            entities={graph?.entities ?? []}
                            edges={graph?.edges ?? []}
                            entityNameMap={entityNameMap}
                            onJumpToCitation={handleCitationJump}
                          />
                          <div
                            style={{
                              fontSize: 11,
                              color: "var(--lumi-fg-muted)",
                              fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
                            }}
                          >
                            id: {proposal.id} · fence: {proposal.fence_fingerprint.slice(0, 12)}
                            {proposal.fence_fingerprint.length > 12 ? "…" : ""}
                          </div>
                        </div>
                      );
                    })
                  )}
                </div>

                {/* Topic Clusters */}
                {(graph?.clusters.length ?? 0) > 0 ? (
                  <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                    <h3 style={{ margin: 0, fontSize: 14 }}>
                      主题聚类 ({graph?.clusters.length ?? 0})
                    </h3>
                    <div style={{ display: "grid", gridTemplateColumns: "repeat(auto-fit, minmax(210px, 1fr))", gap: 8 }}>
                      {graph?.clusters.map((cluster) => (
                        <div
                          key={cluster.cluster_id}
                          style={{
                            padding: 10,
                            borderRadius: "var(--lumi-radius-md)",
                            border: "1px solid var(--lumi-border)",
                            background: "var(--lumi-bg-surface)",
                            display: "flex",
                            flexDirection: "column",
                            gap: 4,
                            fontSize: 12,
                          }}
                        >
                          <div style={{ display: "flex", justifyContent: "space-between", gap: 6 }}>
                            <strong>{cluster.label}</strong>
                            <Badge tone="neutral">
                              {cluster.size} 项 · {Math.round(cluster.cohesion * 100)}%
                            </Badge>
                          </div>
                          <div style={{ color: "var(--lumi-fg-secondary)" }}>
                            {cluster.entity_ids
                              .map((id) => entityNameMap.get(id) ?? id)
                              .join("、")}
                          </div>
                        </div>
                      ))}
                    </div>
                  </div>
                ) : null}

                {/* Entities */}
                <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                  <h3 style={{ margin: 0, fontSize: 14 }}>
                    已确认实体 ({graph?.entities.length ?? 0})
                  </h3>
                  {(graph?.entities.length ?? 0) === 0 ? (
                    <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>
                      暂无已确认实体。
                    </div>
                  ) : (
                    graph?.entities.map((entity) => (
                      <div
                        key={entity.id}
                        style={{
                          padding: 10,
                          borderRadius: "var(--lumi-radius-md)",
                          border: "1px solid var(--lumi-border)",
                          background: "var(--lumi-bg-surface)",
                          display: "flex",
                          flexDirection: "column",
                          gap: 6,
                        }}
                      >
                        <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                          <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
                            <strong style={{ fontSize: 14 }}>{entity.canonical_name}</strong>
                            <Badge tone="accent">{ENTITY_KIND_LABELS[entity.entity_kind]}</Badge>
                            {entity.aliases.length > 0 ? (
                              <span style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>
                                别名：{entity.aliases.join(" / ")}
                              </span>
                            ) : null}
                          </div>
                          {canMerge ? (
                            <Button
                              size="sm"
                              variant="ghost"
                              onClick={() => {
                                if (mergeEntityId === entity.id) {
                                  setMergeEntityId(null);
                                } else {
                                  setMergeEntityId(entity.id);
                                  setMergeTargetName(entity.canonical_name);
                                  setMergeExtraAliases("");
                                }
                              }}
                            >
                              {mergeEntityId === entity.id ? "取消合并" : "合并 / 重命名"}
                            </Button>
                          ) : null}
                        </div>
                        {entity.description ? (
                          <div style={{ fontSize: 13, color: "var(--lumi-fg-secondary)" }}>
                            {entity.description}
                          </div>
                        ) : null}
                        {mergeEntityId === entity.id ? (
                          <form
                            onSubmit={(event) => {
                              event.preventDefault();
                              if (mergeMutation.isPending) return;
                              mergeMutation.mutate();
                            }}
                            style={{
                              display: "flex",
                              flexDirection: "column",
                              gap: 8,
                              paddingTop: 8,
                              borderTop: "1px solid var(--lumi-border)",
                            }}
                          >
                            <TextField
                              label="新标准名称"
                              value={mergeTargetName}
                              onChange={(event) => setMergeTargetName(event.target.value)}
                            />
                            <TextField
                              label="附加别名（逗号分隔，可选）"
                              value={mergeExtraAliases}
                              onChange={(event) => setMergeExtraAliases(event.target.value)}
                            />
                            <Button type="submit" size="sm" variant="primary" disabled={mergeMutation.isPending}>
                              {mergeMutation.isPending ? "合并中…" : "确认合并实体"}
                            </Button>
                          </form>
                        ) : null}
                      </div>
                    ))
                  )}
                </div>

                {/* Edges */}
                {(graph?.edges.length ?? 0) > 0 ? (
                  <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                    <h3 style={{ margin: 0, fontSize: 14 }}>
                      实体关系边 ({graph?.edges.length ?? 0})
                    </h3>
                    {graph?.edges.map((edge) => (
                      <div
                        key={edge.id}
                        style={{
                          padding: 10,
                          borderRadius: "var(--lumi-radius-md)",
                          border: "1px solid var(--lumi-border)",
                          background: "var(--lumi-bg-surface)",
                          display: "flex",
                          flexDirection: "column",
                          gap: 6,
                          fontSize: 13,
                        }}
                      >
                        <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
                          <strong>{entityNameMap.get(edge.from_entity_id) ?? edge.from_entity_id}</strong>
                          <Badge tone="neutral">{RELATION_LABELS[edge.relation]}</Badge>
                          <strong>{entityNameMap.get(edge.to_entity_id) ?? edge.to_entity_id}</strong>
                          <span style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>
                            强度 {(edge.strength_milli / 1000).toFixed(2)}
                          </span>
                        </div>
                        {edge.evidence.length > 0 ? (
                          <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
                            {edge.evidence.map((anchor, aIdx) => (
                              <CitationChip
                                key={`${edge.id}-${aIdx}`}
                                anchor={anchor}
                                onSelect={() => handleCitationJump(anchor)}
                              />
                            ))}
                          </div>
                        ) : null}
                      </div>
                    ))}
                  </div>
                ) : null}
              </>
            )}
          </section>
        ) : null}

        {activeTab === "digests" ? (
          <section role="tabpanel" aria-label="每日简报" style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            <div
              style={{
                display: "flex",
                flexWrap: "wrap",
                alignItems: "flex-end",
                gap: 8,
                padding: 12,
                borderRadius: "var(--lumi-radius-md)",
                border: "1px solid var(--lumi-border)",
                background: "var(--lumi-bg-subtle)",
              }}
            >
              <div style={{ minWidth: 160 }}>
                <TextField
                  label="简报日期（可选 YYYY-MM-DD）"
                  value={digestDate}
                  onChange={(event) => setDigestDate(event.target.value)}
                  placeholder="留空默认今日"
                />
              </div>
              <label style={{ display: "inline-flex", alignItems: "center", gap: 6, fontSize: 12, minHeight: 44 }}>
                <input
                  type="checkbox"
                  checked={digestForce}
                  onChange={(event) => setDigestForce(event.target.checked)}
                />
                强制重新生成
              </label>
              <Button
                variant="primary"
                disabled={!canGenerateDigest || generateDigestMutation.isPending}
                onClick={() => generateDigestMutation.mutate()}
              >
                {generateDigestMutation.isPending ? "生成中…" : "生成每日简报"}
              </Button>
            </div>

            {digestsQuery.isError ? (
              <StatusBanner tone="danger" message={errorText(digestsQuery.error)} />
            ) : digestsQuery.isLoading ? (
              <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>正在加载每日简报…</div>
            ) : digests.length === 0 ? (
              <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)", padding: "12px 0" }}>
                暂无每日简报。点击“生成每日简报”汇总未读流、围栏书籍与待复习生词。
              </div>
            ) : (
              digests.map((digest) => (
                <article
                  key={digest.id}
                  style={{
                    padding: 14,
                    borderRadius: "var(--lumi-radius-md)",
                    border: "1px solid var(--lumi-border)",
                    background: "var(--lumi-bg-surface)",
                    display: "flex",
                    flexDirection: "column",
                    gap: 10,
                  }}
                >
                  <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                    <h3 style={{ margin: 0, fontSize: 15 }}>{digest.title}</h3>
                    <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                      <Badge tone="neutral">{digest.digest_date}</Badge>
                      <Badge tone="accent">未读流 {digest.unread_stream_count}</Badge>
                      <Badge tone="neutral">围栏书 {digest.fenced_book_count}</Badge>
                      <Badge tone="neutral">待复习词 {digest.due_vocab_count}</Badge>
                    </div>
                  </div>
                  {digest.statements.length > 0 ? (
                    <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                      {digest.statements.map((stmt, idx) => (
                        <div key={idx} style={{ display: "flex", flexDirection: "column", gap: 4 }}>
                          <p style={{ margin: 0, fontSize: 13, lineHeight: 1.6 }}>{stmt.text}</p>
                          {stmt.anchors.length > 0 ? (
                            <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
                              {stmt.anchors.map((anchor, aIdx) => (
                                <CitationChip
                                  key={`${digest.id}-${idx}-${aIdx}`}
                                  anchor={anchor}
                                  state={stmt.state}
                                  onSelect={() => handleCitationJump(anchor)}
                                />
                              ))}
                            </div>
                          ) : null}
                        </div>
                      ))}
                    </div>
                  ) : (
                    <pre
                      style={{
                        margin: 0,
                        whiteSpace: "pre-wrap",
                        fontSize: 12,
                        fontFamily: "var(--lumi-font-sans)",
                        color: "var(--lumi-fg-secondary)",
                      }}
                    >
                      {digest.markdown}
                    </pre>
                  )}
                </article>
              ))
            )}
          </section>
        ) : null}

        {activeTab === "export" ? (
          <section role="tabpanel" aria-label="Obsidian 导出" style={{ display: "flex", flexDirection: "column", gap: 12 }}>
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
              <label style={{ display: "flex", flexDirection: "column", gap: 6, fontSize: 13, fontWeight: 600 }}>
                导出格式
                <select
                  aria-label="导出格式"
                  value={exportFormat}
                  onChange={(event) => setExportFormat(event.target.value as ExportTargetKind)}
                  style={selectStyle}
                >
                  <option value="obsidian_vault">Obsidian Vault（双向链接 + Frontmatter）</option>
                  <option value="markdown_dir">标准 Markdown 目录</option>
                </select>
              </label>

              <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 13 }}>
                <input
                  type="checkbox"
                  checked={includeDigests}
                  onChange={(event) => setIncludeDigests(event.target.checked)}
                />
                包含每日简报 (Daily Digests)
              </label>

              <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 13 }}>
                <input
                  type="checkbox"
                  checked={overwriteConflicts}
                  onChange={(event) => setOverwriteConflicts(event.target.checked)}
                />
                覆盖本地已修改的冲突文件（默认保留 sidecar）
              </label>

              <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                <Button
                  variant="primary"
                  disabled={!canDownloadZip || downloadZipMutation.isPending}
                  onClick={() => downloadZipMutation.mutate()}
                >
                  {downloadZipMutation.isPending ? "打包中…" : "下载 Obsidian Vault (.zip)"}
                </Button>
                <Button
                  disabled={!canExportBundle || exportBundleMutation.isPending}
                  onClick={() => exportBundleMutation.mutate()}
                >
                  {exportBundleMutation.isPending ? "生成中…" : "预览 Markdown 导出包"}
                </Button>
              </div>
            </div>

            {canExportDir ? (
              <div
                style={{
                  display: "flex",
                  flexDirection: "column",
                  gap: 8,
                  padding: 12,
                  borderRadius: "var(--lumi-radius-md)",
                  border: "1px solid var(--lumi-border)",
                  background: "var(--lumi-bg-surface)",
                }}
              >
                <h3 style={{ margin: 0, fontSize: 14 }}>桌面端直写本地目录</h3>
                <TextField
                  label="目标 Vault 目录路径"
                  value={directoryPath}
                  onChange={(event) => setDirectoryPath(event.target.value)}
                  placeholder="例如：C:/Users/you/Documents/ObsidianVault/LumiRSS"
                />
                <Button
                  size="sm"
                  disabled={exportDirMutation.isPending || directoryPath.trim().length === 0}
                  onClick={() => exportDirMutation.mutate()}
                >
                  {exportDirMutation.isPending ? "写入中…" : "增量导出到本地目录"}
                </Button>
                {directoryReport ? (
                  <div style={{ fontSize: 12, color: "var(--lumi-fg-secondary)" }}>
                    已写入 {directoryReport.written_files} · 跳过未变更{" "}
                    {directoryReport.skipped_unchanged} · 保留用户区{" "}
                    {directoryReport.preserved_user_sections} · 冲突{" "}
                    {directoryReport.conflicts.length}
                  </div>
                ) : null}
              </div>
            ) : null}

            {exportBundle ? (
              <div
                style={{
                  display: "flex",
                  flexDirection: "column",
                  gap: 10,
                  padding: 12,
                  borderRadius: "var(--lumi-radius-md)",
                  border: "1px solid var(--lumi-border)",
                  background: "var(--lumi-bg-subtle)",
                }}
              >
                <div style={{ fontSize: 12, fontWeight: 600 }}>
                  导出包预览：{exportBundle.files.length} 个文件（实体 {exportBundle.entity_count} ·
                  笔记 {exportBundle.note_count} · 简报 {exportBundle.digest_count}）
                </div>
                <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
                  {exportBundle.files.map((file) => (
                    <Button
                      key={file.rel_path}
                      size="sm"
                      variant={selectedFile?.rel_path === file.rel_path ? "primary" : "secondary"}
                      onClick={() => setSelectedExportPath(file.rel_path)}
                    >
                      <span>{file.rel_path}</span>
                      {file.spoiler_risk ? <Badge tone="warning">含剧透风险</Badge> : null}
                    </Button>
                  ))}
                </div>
                {selectedFile ? (
                  <pre
                    aria-label={`导出文件 ${selectedFile.rel_path} 内容`}
                    style={{
                      margin: 0,
                      padding: 10,
                      maxHeight: 240,
                      overflow: "auto",
                      borderRadius: "var(--lumi-radius-sm)",
                      border: "1px solid var(--lumi-border)",
                      background: "var(--lumi-bg-surface)",
                      fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
                      fontSize: 12,
                      whiteSpace: "pre-wrap",
                    }}
                  >
                    {selectedFile.content}
                  </pre>
                ) : null}
              </div>
            ) : null}
          </section>
        ) : null}
      </div>
    </ModalDialog>
  );
}

function ProposalCommandPreview({
  proposal,
  entities,
  edges,
  entityNameMap,
  onJumpToCitation,
}: {
  proposal: AgentProposal;
  entities: readonly KnowledgeEntity[];
  edges: readonly KnowledgeEdge[];
  entityNameMap: Map<string, string>;
  onJumpToCitation: (anchor: CitationAnchor) => void;
}): React.ReactElement {
  const parsed = useMemo(() => parseProposalPayload(proposal), [proposal]);
  const cmd = parsed.command;

  if (!cmd) {
    return (
      <div
        aria-label="待确认命令预览"
        style={{
          padding: 10,
          borderRadius: "var(--lumi-radius-sm)",
          border: "1px solid var(--lumi-border)",
          background: "var(--lumi-bg-subtle)",
          display: "flex",
          flexDirection: "column",
          gap: 6,
          fontSize: 13,
          lineHeight: 1.5,
          wordBreak: "break-word",
        }}
      >
        <div style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
          <Badge tone="neutral">LegacyPayload</Badge>
          {parsed.legacyEntries.length === 0 ? (
            <span>{summarizeProposalPayload(proposal)}</span>
          ) : null}
        </div>
        {parsed.legacyEntries.length > 0 ? (
          <dl style={previewGridStyle}>
            {parsed.legacyEntries.map(([key, value]) => (
              <PreviewField key={key} label={key} value={value} />
            ))}
          </dl>
        ) : null}
      </div>
    );
  }

  const wrapperHeader =
    parsed.title || parsed.summaryMd ? (
      <div style={{ display: "flex", flexDirection: "column", gap: 2 }}>
        {parsed.title ? <strong style={{ fontSize: 13 }}>{parsed.title}</strong> : null}
        {parsed.summaryMd ? (
          <div style={{ fontSize: 12, color: "var(--lumi-fg-secondary)", lineHeight: 1.45 }}>
            {parsed.summaryMd}
          </div>
        ) : null}
      </div>
    ) : null;

  let detailBody: React.ReactElement;
  let safetyBadge: string | null = null;

  switch (cmd.op) {
    case "propose_knowledge_entity": {
      const norm = cmd.canonical_name.trim().toLowerCase();
      const existing = entities.find(
        (e) =>
          e.name_norm.trim().toLowerCase() === norm ||
          e.canonical_name.trim().toLowerCase() === norm,
      );
      detailBody = (
        <>
          {existing ? (
            <div
              style={{
                padding: "6px 8px",
                borderRadius: "var(--lumi-radius-sm)",
                border: "1px dashed var(--lumi-accent)",
                background: "var(--lumi-accent-soft)",
                fontSize: 11,
                lineHeight: 1.45,
              }}
            >
              <strong>对比已有实体（{existing.canonical_name} · HLC {existing.updated_hlc}）：</strong>
              <span>原描述“{existing.description || "无"}” → 拟议“{cmd.description || "无"}”</span>
            </div>
          ) : null}
          <dl style={previewGridStyle}>
            <PreviewField label="标准名称" value={cmd.canonical_name} />
            <PreviewField
              label="实体类别"
              value={ENTITY_KIND_LABELS[cmd.entity_kind] ?? cmd.entity_kind}
            />
            {cmd.aliases.length > 0 ? (
              <PreviewField label="别名" value={cmd.aliases.join(" / ")} />
            ) : null}
            <PreviewField
              label="基准 HLC"
              value={cmd.base_updated_hlc !== null ? String(cmd.base_updated_hlc) : "新建 / 无"}
            />
            {cmd.description ? (
              <PreviewField label="描述" value={cmd.description} fullWidth />
            ) : null}
          </dl>
        </>
      );
      break;
    }
    case "propose_knowledge_edge": {
      const fromName = entityNameMap.get(cmd.from_entity_id) ?? cmd.from_entity_id;
      const toName = entityNameMap.get(cmd.to_entity_id) ?? cmd.to_entity_id;
      const relLabel = RELATION_LABELS[cmd.relation] ?? cmd.relation;
      const existingEdge = edges.find(
        (e) =>
          e.from_entity_id === cmd.from_entity_id &&
          e.to_entity_id === cmd.to_entity_id &&
          e.relation === cmd.relation,
      );
      detailBody = (
        <>
          {existingEdge ? (
            <div
              style={{
                padding: "6px 8px",
                borderRadius: "var(--lumi-radius-sm)",
                border: "1px dashed var(--lumi-accent)",
                background: "var(--lumi-accent-soft)",
                fontSize: 11,
              }}
            >
              <strong>对比已有关系边（HLC {existingEdge.updated_hlc}）：</strong>
              原强度 {(existingEdge.strength_milli / 1000).toFixed(2)} → 拟议{" "}
              {(cmd.strength_milli / 1000).toFixed(2)}
            </div>
          ) : null}
          <dl style={previewGridStyle}>
            <PreviewField label="起点实体" value={`${fromName} (${cmd.from_entity_id})`} />
            <PreviewField label="关系" value={`${relLabel} (${cmd.relation})`} />
            <PreviewField label="终点实体" value={`${toName} (${cmd.to_entity_id})`} />
            <PreviewField label="强度" value={(cmd.strength_milli / 1000).toFixed(2)} />
            <PreviewField
              label="基准 HLC"
              value={cmd.base_updated_hlc !== null ? String(cmd.base_updated_hlc) : "新建 / 无"}
            />
          </dl>
          {cmd.evidence.length > 0 ? (
            <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
              {cmd.evidence.map((anchor, idx) => (
                <CitationChip
                  key={`${proposal.id}-ev-${idx}`}
                  anchor={anchor}
                  onSelect={() => onJumpToCitation(anchor)}
                />
              ))}
            </div>
          ) : null}
        </>
      );
      break;
    }
    case "propose_synthesis_note": {
      safetyBadge = "服务端新签发 UUID（不覆盖现有笔记）";
      const previewMd =
        cmd.markdown.length > 280 ? `${cmd.markdown.slice(0, 280)}…` : cmd.markdown;
      detailBody = (
        <>
          <dl style={previewGridStyle}>
            <PreviewField label="笔记标题" value={cmd.title} />
            <PreviewField
              label="笔记类型"
              value={NOTE_KIND_LABELS[cmd.note_kind] ?? cmd.note_kind}
            />
            {cmd.entity_ids.length > 0 ? (
              <PreviewField
                label="关联实体"
                value={cmd.entity_ids.map((id) => entityNameMap.get(id) ?? id).join("、")}
                fullWidth
              />
            ) : null}
            <PreviewField label="Markdown 预览" value={previewMd} fullWidth mono />
          </dl>
          {cmd.anchors.length > 0 ? (
            <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
              {cmd.anchors.map((anchor, idx) => (
                <CitationChip
                  key={`${proposal.id}-na-${idx}`}
                  anchor={anchor}
                  onSelect={() => onJumpToCitation(anchor)}
                />
              ))}
            </div>
          ) : null}
        </>
      );
      break;
    }
    case "propose_annotation": {
      safetyBadge = "服务端新签发 UUID（不覆盖现有批注）";
      detailBody = (
        <dl style={previewGridStyle}>
          <PreviewField label="文档 ID" value={cmd.document_id} mono />
          <PreviewField
            label="坐标范围"
            value={`第 ${cmd.chapter_index + 1} 章 · ${cmd.start_block}:${cmd.start_sentence} → ${cmd.end_block}:${cmd.end_sentence}`}
            mono
          />
          <PreviewField label="高亮颜色" value={cmd.color} />
          {cmd.revision_id ? (
            <PreviewField label="修订版本" value={cmd.revision_id} mono />
          ) : null}
          <PreviewField label="摘录原文" value={`“${cmd.quote_text}”`} fullWidth />
          {cmd.note_text ? (
            <PreviewField label="批注内容" value={cmd.note_text} fullWidth />
          ) : null}
        </dl>
      );
      break;
    }
    case "propose_vocab_card": {
      safetyBadge = "服务端新签发 UUID · FSRS 初始态: New";
      detailBody = (
        <dl style={previewGridStyle}>
          <PreviewField
            label="词条 / 词元"
            value={
              cmd.normalized_lemma !== cmd.word
                ? `${cmd.word} (${cmd.normalized_lemma})`
                : cmd.word
            }
          />
          {cmd.phonetic ? <PreviewField label="音标" value={cmd.phonetic} /> : null}
          <PreviewField label="释义" value={cmd.definition} fullWidth />
          {cmd.translation ? <PreviewField label="译文" value={cmd.translation} /> : null}
          {cmd.document_id ? (
            <PreviewField
              label="出处坐标"
              value={`${cmd.document_id}#${cmd.chapter_index}:${cmd.block_index}:${cmd.sentence_index}`}
              mono
            />
          ) : null}
          {cmd.source_title ? <PreviewField label="来源标题" value={cmd.source_title} /> : null}
          {cmd.context_sentence ? (
            <PreviewField label="语境例句" value={cmd.context_sentence} fullWidth />
          ) : null}
        </dl>
      );
      break;
    }
  }

  return (
    <div
      aria-label="待确认命令预览"
      data-proposed-op={cmd.op}
      style={{
        padding: 10,
        borderRadius: "var(--lumi-radius-sm)",
        border: "1px solid var(--lumi-border)",
        background: "var(--lumi-bg-subtle)",
        display: "flex",
        flexDirection: "column",
        gap: 8,
      }}
    >
      <div style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
        <Badge tone="neutral">{PROPOSED_OP_NAMES[cmd.op]}</Badge>
        {safetyBadge ? <Badge tone="success">{safetyBadge}</Badge> : null}
      </div>
      {wrapperHeader}
      {detailBody}
      {parsed.citations.length > 0 ? (
        <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
          {parsed.citations.map((anchor, idx) => (
            <CitationChip
              key={`${proposal.id}-cit-${idx}`}
              anchor={anchor}
              onSelect={() => onJumpToCitation(anchor)}
            />
          ))}
        </div>
      ) : null}
    </div>
  );
}

const previewGridStyle: React.CSSProperties = {
  margin: 0,
  display: "grid",
  gridTemplateColumns: "repeat(auto-fit, minmax(160px, 1fr))",
  gap: "6px 12px",
  fontSize: 12,
  lineHeight: 1.45,
};

function PreviewField({
  label,
  value,
  fullWidth = false,
  mono = false,
}: {
  label: string;
  value: string;
  fullWidth?: boolean;
  mono?: boolean;
}): React.ReactElement {
  return (
    <div style={fullWidth ? { gridColumn: "1 / -1", minWidth: 0 } : { minWidth: 0 }}>
      <dt style={{ fontSize: 11, fontWeight: 600, color: "var(--lumi-fg-muted)" }}>{label}</dt>
      <dd
        style={{
          margin: "1px 0 0",
          color: "var(--lumi-fg-primary)",
          fontFamily: mono ? "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace" : undefined,
          wordBreak: "break-word",
          whiteSpace: mono ? "pre-wrap" : undefined,
        }}
      >
        {value}
      </dd>
    </div>
  );
}

function StatCell({
  label,
  value,
  accent = false,
}: {
  label: string;
  value: number;
  accent?: boolean;
}): React.ReactElement {
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 2 }}>
      <dt style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>{label}</dt>
      <dd
        style={{
          margin: 0,
          fontSize: 16,
          fontWeight: 700,
          color: accent ? "var(--lumi-accent)" : "var(--lumi-fg-primary)",
        }}
      >
        {value}
      </dd>
    </div>
  );
}
