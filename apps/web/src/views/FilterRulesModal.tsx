import React, { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import type {
  ApplyFilterRulesResponse,
  DomainCommand,
  FilterCondition,
  FilterField,
  FilterMatchMode,
  FilterOperator,
  FilterRule,
  FilterRuleActions,
  FilterScope,
  LumiTransport,
  ViewMode,
} from "@lumi/contracts";
import { Badge, Button, ModalDialog, StatusBanner, TextField } from "@lumi/ui";

interface SourceOption {
  id: string;
  title: string;
}

export interface FilterRulesModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  transport: LumiTransport;
  sources: readonly SourceOption[];
  fallbackRules: readonly FilterRule[];
  onChanged: () => void;
}

type ScopeKind = "all" | "folder" | "sources";
type TriState = "keep" | "yes" | "no";

interface DraftCondition {
  field: FilterField;
  operator: FilterOperator;
  value: string;
  caseSensitive: boolean;
}

const FIELD_OPTIONS: readonly { value: FilterField; label: string }[] = [
  { value: "title", label: "标题 title" },
  { value: "plain_text", label: "正文 plain_text" },
  { value: "summary", label: "摘要 summary" },
  { value: "author", label: "作者 author" },
  { value: "url", label: "链接 url" },
  { value: "any_text", label: "任意文本 any_text" },
];

const OPERATOR_OPTIONS: readonly { value: FilterOperator; label: string }[] = [
  { value: "contains", label: "包含 contains" },
  { value: "not_contains", label: "不包含 not_contains" },
  { value: "equals", label: "等于 equals" },
  { value: "domain_is", label: "域名是 domain_is" },
  { value: "matches_regex", label: "正则匹配 matches_regex" },
  { value: "not_matches_regex", label: "正则不匹配 not_matches_regex" },
];

const VIEW_OPTIONS: readonly { value: ViewMode | ""; label: string }[] = [
  { value: "", label: "不覆盖" },
  { value: "article", label: "文章 article" },
  { value: "gallery", label: "画廊 gallery" },
  { value: "social", label: "串贴 social" },
  { value: "media", label: "播客 media" },
  { value: "briefing", label: "简报 briefing" },
];

function errorText(err: unknown): string {
  if (err instanceof Error && err.message.trim()) return err.message;
  return "未知错误";
}

function blankCondition(): DraftCondition {
  return { field: "title", operator: "contains", value: "", caseSensitive: false };
}

function triToBool(value: TriState): boolean | null {
  if (value === "yes") return true;
  if (value === "no") return false;
  return null;
}

function scopeLabel(scope: FilterScope): string {
  if (scope.kind === "folder") return `范围 分组：${scope.folder}`;
  if (scope.kind === "sources") return `范围 指定源：${scope.source_ids.join(", ")}`;
  return "范围 全部";
}

function actionsLabel(actions: FilterRuleActions): string {
  const parts: string[] = [];
  if (actions.mark_read === true) parts.push("标记已读");
  if (actions.mark_read === false) parts.push("标为未读");
  if (actions.star === true) parts.push("星标");
  if (actions.star === false) parts.push("取消星标");
  if (actions.read_later === true) parts.push("稍后读");
  if (actions.read_later === false) parts.push("移出稍后读");
  if (actions.override_view_mode) parts.push(`视图 ${actions.override_view_mode}`);
  return parts.length > 0 ? parts.join("、") : "无动作";
}

function ruleUpsert(rule: FilterRule, enabled: boolean): DomainCommand {
  return {
    op: "upsert_filter_rule",
    id: rule.id,
    name: rule.name,
    enabled,
    priority: rule.priority,
    scope: rule.scope,
    match_mode: rule.match_mode,
    conditions: rule.conditions,
    actions: rule.actions,
  };
}

export function FilterRulesModal({
  open,
  onOpenChange,
  transport,
  sources,
  fallbackRules,
  onChanged,
}: FilterRulesModalProps): React.ReactElement {
  const listFilterRules = transport.listFilterRules;
  const rulesQuery = useQuery({
    queryKey: ["filter-rules"],
    enabled: open && typeof listFilterRules === "function",
    queryFn: () => {
      if (typeof listFilterRules !== "function") return Promise.resolve([...fallbackRules]);
      return listFilterRules();
    },
  });

  const rules = rulesQuery.data !== undefined ? rulesQuery.data : [...fallbackRules];

  const [name, setName] = useState("");
  const [enabled, setEnabled] = useState(true);
  const [priority, setPriority] = useState("100");
  const [scopeKind, setScopeKind] = useState<ScopeKind>("all");
  const [folder, setFolder] = useState("默认分组");
  const [sourceIds, setSourceIds] = useState<string[]>([]);
  const [matchMode, setMatchMode] = useState<FilterMatchMode>("all");
  const [conditions, setConditions] = useState<DraftCondition[]>([blankCondition()]);
  const [markRead, setMarkRead] = useState<TriState>("keep");
  const [star, setStar] = useState<TriState>("keep");
  const [readLater, setReadLater] = useState<TriState>("keep");
  const [viewOverride, setViewOverride] = useState<ViewMode | "">("");
  const [formError, setFormError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [applyResult, setApplyResult] = useState<ApplyFilterRulesResponse | null>(null);
  const [applyError, setApplyError] = useState<string | null>(null);
  const [applying, setApplying] = useState(false);

  const buildScope = (): FilterScope | null => {
    if (scopeKind === "folder") {
      return { kind: "folder", folder: folder.trim() || "默认分组" };
    }
    if (scopeKind === "sources") {
      if (sourceIds.length === 0) return null;
      return { kind: "sources", source_ids: sourceIds };
    }
    return { kind: "all" };
  };

  const createRule = async (): Promise<void> => {
    const trimmedName = name.trim();
    if (!trimmedName) {
      setFormError("请填写规则名称");
      return;
    }
    const parsedPriority = Number.parseInt(priority, 10);
    if (!Number.isFinite(parsedPriority)) {
      setFormError("请填写数字优先级");
      return;
    }
    const scope = buildScope();
    if (!scope) {
      setFormError("请选择至少一个订阅源");
      return;
    }
    const nextConditions: FilterCondition[] = [];
    for (const condition of conditions) {
      const value = condition.value.trim();
      if (!value) {
        setFormError("请填写条件值");
        return;
      }
      nextConditions.push({
        field: condition.field,
        operator: condition.operator,
        value,
        case_sensitive: condition.caseSensitive,
      });
    }
    const actions: FilterRuleActions = {
      mark_read: triToBool(markRead),
      star: triToBool(star),
      read_later: triToBool(readLater),
      override_view_mode: viewOverride === "" ? null : viewOverride,
    };
    setFormError(null);
    setBusy(true);
    try {
      await transport.commitEvents([
        {
          op: "upsert_filter_rule",
          id: `rule_${crypto.randomUUID()}`,
          name: trimmedName,
          enabled,
          priority: parsedPriority,
          scope,
          match_mode: matchMode,
          conditions: nextConditions,
          actions,
        },
      ]);
      setName("");
      setConditions([blankCondition()]);
      onChanged();
    } catch (err) {
      setFormError(errorText(err));
    } finally {
      setBusy(false);
    }
  };

  const commitRule = async (commands: DomainCommand[]): Promise<void> => {
    setBusy(true);
    setFormError(null);
    try {
      await transport.commitEvents(commands);
      onChanged();
    } catch (err) {
      setFormError(errorText(err));
    } finally {
      setBusy(false);
    }
  };

  const applyRules = async (): Promise<void> => {
    if (typeof transport.applyFilterRules !== "function") {
      setApplyError("当前环境未提供规则执行");
      return;
    }
    setApplying(true);
    setApplyError(null);
    try {
      const result = await transport.applyFilterRules({ rule_ids: null });
      setApplyResult(result);
      onChanged();
    } catch (err) {
      setApplyResult(null);
      setApplyError(errorText(err));
    } finally {
      setApplying(false);
    }
  };

  const updateCondition = (index: number, patch: Partial<DraftCondition>): void => {
    setConditions((current) =>
      current.map((condition, conditionIndex) =>
        conditionIndex === index ? { ...condition, ...patch } : condition,
      ),
    );
  };

  return (
    <ModalDialog
      open={open}
      onOpenChange={onOpenChange}
      title="过滤规则"
      description="IF-THEN 规则在入库时展开为显式阅读状态，也可立即套用到现有文章"
    >
      <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
        <form
          onSubmit={(event) => {
            event.preventDefault();
            if (busy) return;
            void createRule();
          }}
          style={{ display: "flex", flexDirection: "column", gap: 10 }}
        >
          <TextField label="规则名称" value={name} onChange={(event) => setName(event.target.value)} />
          <TextField
            label="优先级"
            type="number"
            value={priority}
            onChange={(event) => setPriority(event.target.value)}
          />
          <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 13 }}>
            <input
              type="checkbox"
              checked={enabled}
              onChange={(event) => setEnabled(event.target.checked)}
            />
            创建后立即启用
          </label>
          <LabeledSelect
            label="作用范围"
            value={scopeKind}
            onChange={(value) => setScopeKind(value as ScopeKind)}
            options={[
              { value: "all", label: "全部 (All)" },
              { value: "folder", label: "分组 (Folder)" },
              { value: "sources", label: "指定源 (Sources)" },
            ]}
          />
          {scopeKind === "folder" ? (
            <TextField label="分组名称" value={folder} onChange={(event) => setFolder(event.target.value)} />
          ) : null}
          {scopeKind === "sources" ? (
            <fieldset style={{ border: "1px solid var(--lumi-border)", borderRadius: 8, padding: 10 }}>
              <legend style={{ fontSize: 13, fontWeight: 600 }}>订阅源</legend>
              <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                {sources.map((source) => (
                  <label key={source.id} style={{ display: "flex", gap: 8, alignItems: "center", fontSize: 13 }}>
                    <input
                      type="checkbox"
                      checked={sourceIds.includes(source.id)}
                      onChange={(event) => {
                        setSourceIds((current) =>
                          event.target.checked
                            ? [...current, source.id]
                            : current.filter((id) => id !== source.id),
                        );
                      }}
                    />
                    {`源 ${source.title}`}
                  </label>
                ))}
              </div>
            </fieldset>
          ) : null}
          <LabeledSelect
            label="匹配模式"
            value={matchMode}
            onChange={(value) => setMatchMode(value as FilterMatchMode)}
            options={[
              { value: "all", label: "全部条件 (All)" },
              { value: "any", label: "任一条件 (Any)" },
            ]}
          />
          {conditions.map((condition, index) => (
            <fieldset
              key={`condition-${index}`}
              style={{
                border: "1px solid var(--lumi-border)",
                borderRadius: 8,
                padding: 10,
                display: "flex",
                flexDirection: "column",
                gap: 8,
              }}
            >
              <legend style={{ fontSize: 13, fontWeight: 600 }}>{`条件 ${index + 1}`}</legend>
              <LabeledSelect
                label={index === 0 ? "匹配字段" : `匹配字段 ${index + 1}`}
                value={condition.field}
                onChange={(value) => updateCondition(index, { field: value as FilterField })}
                options={FIELD_OPTIONS}
              />
              <LabeledSelect
                label={index === 0 ? "匹配运算符" : `匹配运算符 ${index + 1}`}
                value={condition.operator}
                onChange={(value) => updateCondition(index, { operator: value as FilterOperator })}
                options={OPERATOR_OPTIONS}
              />
              <TextField
                label={index === 0 ? "条件值" : `条件值 ${index + 1}`}
                value={condition.value}
                onChange={(event) => updateCondition(index, { value: event.target.value })}
              />
              <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 13 }}>
                <input
                  type="checkbox"
                  checked={condition.caseSensitive}
                  onChange={(event) => updateCondition(index, { caseSensitive: event.target.checked })}
                />
                {index === 0 ? "区分大小写" : `区分大小写 ${index + 1}`}
              </label>
              {conditions.length > 1 ? (
                <Button
                  size="sm"
                  onClick={() => setConditions((current) => current.filter((_, itemIndex) => itemIndex !== index))}
                >
                  {`移除条件 ${index + 1}`}
                </Button>
              ) : null}
            </fieldset>
          ))}
          <Button size="sm" onClick={() => setConditions((current) => [...current, blankCondition()])}>
            添加条件
          </Button>
          <LabeledSelect
            label="已读动作"
            value={markRead}
            onChange={(value) => setMarkRead(value as TriState)}
            options={[
              { value: "keep", label: "不改变" },
              { value: "yes", label: "设为已读" },
              { value: "no", label: "设为未读" },
            ]}
          />
          <LabeledSelect
            label="星标动作"
            value={star}
            onChange={(value) => setStar(value as TriState)}
            options={[
              { value: "keep", label: "不改变" },
              { value: "yes", label: "设为星标" },
              { value: "no", label: "取消星标" },
            ]}
          />
          <LabeledSelect
            label="稍后读动作"
            value={readLater}
            onChange={(value) => setReadLater(value as TriState)}
            options={[
              { value: "keep", label: "不改变" },
              { value: "yes", label: "加入稍后读" },
              { value: "no", label: "移出稍后读" },
            ]}
          />
          <LabeledSelect
            label="覆盖视图"
            value={viewOverride}
            onChange={(value) => setViewOverride(value as ViewMode | "")}
            options={VIEW_OPTIONS}
          />
          {formError ? <StatusBanner tone="danger" message={formError} /> : null}
          <Button type="submit" variant="primary" disabled={busy}>
            {busy ? "正在保存规则…" : "创建规则"}
          </Button>
        </form>

        <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
          <Button variant="primary" disabled={applying} onClick={() => void applyRules()}>
            {applying ? "正在执行规则…" : "立即对现有文章执行规则"}
          </Button>
          {applyError ? <StatusBanner tone="danger" message={applyError} /> : null}
          {applyResult ? (
            <StatusBanner
              tone="success"
              message={`已评估 ${applyResult.evaluated_documents} 篇，匹配 ${applyResult.matched_documents} 篇，已应用 ${applyResult.applied_commands} 条`}
            />
          ) : null}
        </div>

        <section style={{ display: "flex", flexDirection: "column", gap: 10 }}>
          <h3 style={{ margin: 0, fontSize: 14 }}>已有规则 ({rules.length})</h3>
          {rulesQuery.isLoading ? <div style={{ fontSize: 12 }}>正在加载规则…</div> : null}
          {rulesQuery.isError ? <StatusBanner tone="danger" message={errorText(rulesQuery.error)} /> : null}
          {rules.length === 0 ? (
            <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>还没有过滤规则</div>
          ) : (
            rules.map((rule) => (
              <article
                key={rule.id}
                style={{
                  border: "1px solid var(--lumi-border)",
                  borderRadius: "var(--lumi-radius-md)",
                  padding: 12,
                  display: "flex",
                  flexDirection: "column",
                  gap: 6,
                }}
              >
                <div style={{ display: "flex", flexWrap: "wrap", gap: 8, alignItems: "center" }}>
                  <strong style={{ fontSize: 14 }}>{rule.name}</strong>
                  <Badge
                    tone={rule.validation_state === "valid" ? "success" : "danger"}
                    title={rule.invalid_reason ?? undefined}
                  >
                    {rule.validation_state}
                  </Badge>
                  <span style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>
                    {rule.enabled ? "已启用" : "已停用"}
                  </span>
                </div>
                {rule.invalid_reason ? (
                  <div style={{ fontSize: 12, color: "var(--lumi-danger)" }}>{rule.invalid_reason}</div>
                ) : null}
                <div style={{ fontSize: 12, color: "var(--lumi-fg-secondary)", lineHeight: 1.45 }}>
                  {`优先级 ${rule.priority} · ${scopeLabel(rule.scope)} · 匹配 ${rule.match_mode === "all" ? "全部条件" : "任一条件"}`}
                </div>
                <div style={{ fontSize: 12, color: "var(--lumi-fg-secondary)" }}>
                  {rule.conditions
                    .map((condition) => `${condition.field} ${condition.operator} “${condition.value}”`)
                    .join("；")}
                </div>
                <div style={{ fontSize: 12 }}>{`动作：${actionsLabel(rule.actions)}`}</div>
                <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                  <Button
                    size="sm"
                    disabled={busy}
                    onClick={() => void commitRule([ruleUpsert(rule, !rule.enabled)])}
                  >
                    {rule.enabled ? `停用规则 ${rule.name}` : `启用规则 ${rule.name}`}
                  </Button>
                  <Button
                    size="sm"
                    variant="danger"
                    disabled={busy}
                    onClick={() => void commitRule([{ op: "delete_filter_rule", id: rule.id }])}
                  >
                    {`删除规则 ${rule.name}`}
                  </Button>
                </div>
              </article>
            ))
          )}
        </section>
      </div>
    </ModalDialog>
  );
}

function LabeledSelect({
  label,
  value,
  onChange,
  options,
}: {
  label: string;
  value: string;
  onChange: (value: string) => void;
  options: readonly { value: string; label: string }[];
}): React.ReactElement {
  const autoId = React.useId();
  return (
    <label htmlFor={autoId} style={{ display: "flex", flexDirection: "column", gap: 6, fontSize: 13, fontWeight: 600 }}>
      {label}
      <select
        id={autoId}
        aria-label={label}
        value={value}
        onChange={(event) => onChange(event.target.value)}
        style={{
          minHeight: 44,
          padding: "8px 12px",
          borderRadius: "var(--lumi-radius-md)",
          border: "1px solid var(--lumi-border)",
          background: "var(--lumi-bg-surface)",
          color: "var(--lumi-fg-primary)",
          fontSize: 14,
        }}
      >
        {options.map((option) => (
          <option key={option.value || "empty"} value={option.value}>
            {option.label}
          </option>
        ))}
      </select>
    </label>
  );
}
