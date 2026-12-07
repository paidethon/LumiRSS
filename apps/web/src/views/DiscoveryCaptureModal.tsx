import React, { useState } from "react";
import { useMutation, useQuery } from "@tanstack/react-query";
import type {
  DiscoveryCandidate,
  DiscoveryMethod,
  LumiTransport,
  PreviewCaptureItem,
  SiteCaptureRule,
  SiteCatalogEntry,
  SourceKind,
  SubscribeCaptureRequest,
  SubscribeSourceResponse,
  ViewMode,
} from "@lumi/contracts";
import { Badge, Button, ModalDialog, StatusBanner, TextField } from "@lumi/ui";
import { formatConfidence } from "./stream-model";

export type AddSourceTab = "direct" | "discover" | "capture";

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

const TABS: readonly { id: AddSourceTab; label: string }[] = [
  { id: "direct", label: "直接订阅" },
  { id: "discover", label: "智能探测站点" },
  { id: "capture", label: "声明式 CSS 网页抓取" },
];

export interface DiscoveryCaptureModalProps {
  open: boolean;
  initialTab: AddSourceTab;
  onOpenChange: (open: boolean) => void;
  transport: LumiTransport;
  nextSortOrder: number;
  onSubscribed: (res: SubscribeSourceResponse) => void;
  onManualSaved: () => void;
}

function blankCaptureRule(): SiteCaptureRule {
  return {
    list_url: "",
    item_selector: "article",
    title_selector: null,
    title_attr: null,
    link_selector: null,
    link_attr: null,
    summary_selector: null,
    summary_attr: null,
    content_selector: null,
    author_selector: null,
    author_attr: null,
    published_selector: null,
    published_attr: null,
    image_selector: null,
    image_attr: null,
    media_selector: null,
    media_attr: null,
    thread_parent_selector: null,
    thread_parent_attr: null,
    use_json_ld: false,
    max_items: 30,
  };
}

function emptyToNull(value: string): string | null {
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

function isLiveFeedKind(kind: SourceKind): boolean {
  return kind === "rss" || kind === "atom" || kind === "json_feed";
}

function errorText(err: unknown): string {
  if (err instanceof Error && err.message.trim()) return err.message;
  return "未知错误";
}

function offersFeedSubscribe(candidate: DiscoveryCandidate): boolean {
  if (!candidate.feed_url) return false;
  return (
    candidate.source_kind === "rss" ||
    candidate.source_kind === "atom" ||
    candidate.source_kind === "json_feed" ||
    candidate.method === "rsshub_bridge"
  );
}

function offersCapture(candidate: DiscoveryCandidate): candidate is DiscoveryCandidate & {
  capture_rule: SiteCaptureRule;
} {
  return candidate.source_kind === "web_capture" && candidate.capture_rule !== null;
}

function methodTone(method: DiscoveryMethod): "accent" | "neutral" | "success" | "warning" {
  switch (method) {
    case "direct_feed":
    case "html_alternate_link":
    case "rsshub_bridge":
      return "success";
    case "json_ld":
    case "site_catalog":
      return "accent";
    case "cms_heuristic":
    case "declarative_heuristic":
      return "warning";
    default: {
      const unreachable: never = method;
      return unreachable;
    }
  }
}

export function DiscoveryCaptureModal({
  open,
  initialTab,
  onOpenChange,
  transport,
  nextSortOrder,
  onSubscribed,
  onManualSaved,
}: DiscoveryCaptureModalProps): React.ReactElement {
  const [tab, setTab] = useState<AddSourceTab>(initialTab);
  const [addError, setAddError] = useState<string | null>(null);
  const [newSubTitle, setNewSubTitle] = useState("");
  const [newSubUrl, setNewSubUrl] = useState("");
  const [newSubFolder, setNewSubFolder] = useState("默认分组");
  const [newSubKind, setNewSubKind] = useState<SourceKind>("rss");
  const [newSubView, setNewSubView] = useState<ViewMode>("article");

  const [siteUrl, setSiteUrl] = useState("");
  const [rsshubBase, setRsshubBase] = useState("");
  const [candidates, setCandidates] = useState<DiscoveryCandidate[]>([]);
  const [discoverSummary, setDiscoverSummary] = useState<string | null>(null);

  const [rule, setRule] = useState<SiteCaptureRule>(blankCaptureRule);
  const [catalogId, setCatalogId] = useState<string | null>(null);
  const [captureTitle, setCaptureTitle] = useState("");
  const [captureView, setCaptureView] = useState<ViewMode>("article");
  const [previewItems, setPreviewItems] = useState<PreviewCaptureItem[] | null>(null);
  const [previewMeta, setPreviewMeta] = useState<string | null>(null);

  const listSiteCatalog = transport.listSiteCatalog;
  const catalogQuery = useQuery({
    queryKey: ["site-catalog"],
    enabled: open && tab === "capture" && typeof listSiteCatalog === "function",
    queryFn: () => {
      if (typeof listSiteCatalog !== "function") return Promise.resolve([]);
      return listSiteCatalog();
    },
  });

  const subscribeMutation = useMutation({
    mutationFn: (req: Parameters<LumiTransport["subscribeSource"]>[0]) => transport.subscribeSource(req),
    onSuccess: (res) => {
      setAddError(null);
      onSubscribed(res);
    },
    onError: (err) => {
      setAddError(errorText(err));
    },
  });

  const manualSourceMutation = useMutation({
    mutationFn: (commands: Parameters<LumiTransport["commitEvents"]>[0]) => transport.commitEvents(commands),
    onSuccess: () => {
      setAddError(null);
      onManualSaved();
    },
    onError: (err) => {
      setAddError(errorText(err));
    },
  });

  const discoverMutation = useMutation({
    mutationFn: async () => {
      if (typeof transport.discoverSite !== "function") {
        throw new Error("当前环境未提供站点探测");
      }
      return transport.discoverSite({
        url: siteUrl.trim(),
        rsshub_base_url: emptyToNull(rsshubBase),
      });
    },
    onSuccess: (res) => {
      setAddError(null);
      setCandidates(res.candidates);
      const title = res.page_title ? `《${res.page_title}》` : res.normalized_site_url;
      setDiscoverSummary(`已探测 ${title}，找到 ${res.candidates.length} 个候选`);
    },
    onError: (err) => {
      setCandidates([]);
      setDiscoverSummary(null);
      setAddError(errorText(err));
    },
  });

  const previewMutation = useMutation({
    mutationFn: async (nextRule: SiteCaptureRule) => {
      if (typeof transport.previewCapture !== "function") {
        throw new Error("当前环境未提供抓取预览");
      }
      return transport.previewCapture({ rule: nextRule });
    },
    onSuccess: (res) => {
      setAddError(null);
      setPreviewItems(res.items);
      const page = res.page_title ? `《${res.page_title}》` : res.resolved_url;
      setPreviewMeta(`预览 ${page}，样本 ${res.items.length} 条`);
    },
    onError: (err) => {
      setPreviewItems(null);
      setPreviewMeta(null);
      setAddError(errorText(err));
    },
  });

  const captureMutation = useMutation({
    mutationFn: async (request: SubscribeCaptureRequest) => {
      if (typeof transport.subscribeCapture !== "function") {
        throw new Error("当前环境未提供网页抓取订阅");
      }
      return transport.subscribeCapture(request);
    },
    onSuccess: (res) => {
      setAddError(null);
      onSubscribed(res);
    },
    onError: (err) => {
      setAddError(errorText(err));
    },
  });

  const isLiveFeed = isLiveFeedKind(newSubKind);
  const savingSubscription = subscribeMutation.isPending || manualSourceMutation.isPending;

  const loadCaptureRule = (candidate: DiscoveryCandidate & { capture_rule: SiteCaptureRule }): void => {
    setRule(candidate.capture_rule);
    setCatalogId(candidate.catalog_id);
    setCaptureTitle(candidate.title);
    setCaptureView(candidate.recommended_view_mode);
    setPreviewItems(null);
    setPreviewMeta(null);
    setAddError(null);
    setTab("capture");
  };

  const applyCatalog = (entry: SiteCatalogEntry): void => {
    setRule(entry.default_rule);
    setCatalogId(entry.id);
    setCaptureTitle(entry.name);
    setCaptureView(entry.recommended_view_mode);
    setPreviewItems(null);
    setPreviewMeta(null);
    setAddError(null);
  };

  const validateRule = (): boolean => {
    if (!rule.list_url.trim() || !rule.item_selector.trim()) {
      setAddError("请填写列表页 URL 和条目选择器");
      return false;
    }
    if (!Number.isInteger(rule.max_items) || rule.max_items < 1 || rule.max_items > 100) {
      setAddError("最大条目数需在 1 到 100 之间");
      return false;
    }
    return true;
  };

  const updateSelector = (
    key: "title_selector" | "link_selector" | "summary_selector" | "image_selector",
    value: string,
  ): void => {
    const next = emptyToNull(value);
    setRule((current) => ({ ...current, [key]: next }));
  };

  return (
    <ModalDialog
      open={open}
      onOpenChange={onOpenChange}
      title="新增订阅源与视图绑定"
      description="rss / atom / json_feed 会立即验证并拉取；其余类型只写入本地订阅关系"
    >
      <div style={{ display: "flex", flexDirection: "column", gap: 14 }}>
        <div role="tablist" aria-label="订阅方式" style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
          {TABS.map((item) => (
            <Button
              key={item.id}
              role="tab"
              size="sm"
              aria-selected={tab === item.id}
              variant={tab === item.id ? "primary" : "secondary"}
              onClick={() => {
                setAddError(null);
                setTab(item.id);
              }}
            >
              {item.label}
            </Button>
          ))}
        </div>

        {tab === "direct" ? (
          <form
            onSubmit={(event) => {
              event.preventDefault();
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
                  sort_order: nextSortOrder,
                },
              ]);
            }}
            style={{ display: "flex", flexDirection: "column", gap: 12 }}
          >
            <TextField
              label={isLiveFeed ? "源名称（选填）" : "源名称"}
              value={newSubTitle}
              onChange={(event) => setNewSubTitle(event.target.value)}
              placeholder={isLiveFeed ? "留空则自动探测 Feed 标题" : "例如：Rust Weekly / 少数派"}
              required={!isLiveFeed}
            />
            <TextField
              label="源地址（RSS / Atom / JSON / 网页目录 URL）"
              value={newSubUrl}
              onChange={(event) => setNewSubUrl(event.target.value)}
              placeholder="https://example.com/feed.xml"
              required
            />
            <TextField
              label="所属分组目录"
              value={newSubFolder}
              onChange={(event) => setNewSubFolder(event.target.value)}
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
        ) : null}

        {tab === "discover" ? (
          <div role="tabpanel" style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            <TextField
              label="站点 URL"
              value={siteUrl}
              onChange={(event) => setSiteUrl(event.target.value)}
              placeholder="https://example.com"
            />
            <TextField
              label="RSSHub 基址（可选）"
              value={rsshubBase}
              onChange={(event) => setRsshubBase(event.target.value)}
              placeholder="https://rsshub.example.com"
            />
            <TextField
              label="所属分组目录"
              value={newSubFolder}
              onChange={(event) => setNewSubFolder(event.target.value)}
            />
            <Button
              variant="primary"
              disabled={discoverMutation.isPending || siteUrl.trim().length === 0}
              onClick={() => {
                if (discoverMutation.isPending || siteUrl.trim().length === 0) return;
                setAddError(null);
                discoverMutation.mutate();
              }}
            >
              {discoverMutation.isPending ? "正在探测…" : "智能探测站点"}
            </Button>
            {discoverSummary ? <StatusBanner tone="info" message={discoverSummary} /> : null}
            {addError ? <StatusBanner tone="danger" message={addError} /> : null}
            {candidates.map((candidate) => (
              <article
                key={candidate.id}
                style={{
                  border: "1px solid var(--lumi-border)",
                  borderRadius: "var(--lumi-radius-md)",
                  padding: 12,
                  display: "flex",
                  flexDirection: "column",
                  gap: 8,
                  background: "var(--lumi-bg-surface)",
                }}
              >
                <div style={{ display: "flex", flexWrap: "wrap", gap: 6, alignItems: "center" }}>
                  <strong style={{ fontSize: 14 }}>{candidate.title}</strong>
                  <Badge tone={methodTone(candidate.method)}>{candidate.method}</Badge>
                </div>
                <div style={{ fontSize: 12, color: "var(--lumi-fg-secondary)", lineHeight: 1.45 }}>
                  {candidate.description}
                </div>
                <div style={{ display: "flex", flexWrap: "wrap", gap: 8, fontSize: 12 }}>
                  <span>置信度 {formatConfidence(candidate.confidence)}</span>
                  <span>样本 {candidate.sample_count}</span>
                  <span>推荐视图 {candidate.recommended_view_mode}</span>
                </div>
                <div style={{ display: "flex", flexWrap: "wrap", gap: 8 }}>
                  {offersFeedSubscribe(candidate) && candidate.feed_url ? (
                    <Button
                      size="sm"
                      variant="primary"
                      disabled={subscribeMutation.isPending}
                      onClick={() => {
                        const feedUrl = candidate.feed_url;
                        if (!feedUrl || subscribeMutation.isPending) return;
                        setAddError(null);
                        subscribeMutation.mutate({
                          feed_url: feedUrl,
                          title: emptyToNull(candidate.title),
                          folder: newSubFolder.trim() || "默认分组",
                          view_mode: candidate.recommended_view_mode,
                        });
                      }}
                    >
                      直接订阅此源
                    </Button>
                  ) : null}
                  {offersCapture(candidate) ? (
                    <>
                      <Button size="sm" onClick={() => loadCaptureRule(candidate)}>
                        载入抓取规则
                      </Button>
                      <Button
                        size="sm"
                        variant="primary"
                        disabled={captureMutation.isPending}
                        onClick={() => {
                          if (captureMutation.isPending) return;
                          setAddError(null);
                          captureMutation.mutate({
                            rule: candidate.capture_rule,
                            catalog_id: candidate.catalog_id,
                            title: emptyToNull(candidate.title),
                            folder: newSubFolder.trim() || "默认分组",
                            view_mode: candidate.recommended_view_mode,
                          });
                        }}
                      >
                        直接订阅网页规则
                      </Button>
                    </>
                  ) : null}
                </div>
              </article>
            ))}
          </div>
        ) : null}

        {tab === "capture" ? (
          <div role="tabpanel" style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            {typeof listSiteCatalog === "function" ? (
              <section style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                <div style={{ fontSize: 13, fontWeight: 700 }}>内置站点模板</div>
                {catalogQuery.isLoading ? <div style={{ fontSize: 12 }}>正在加载模板…</div> : null}
                {catalogQuery.isError ? (
                  <StatusBanner tone="danger" message={errorText(catalogQuery.error)} />
                ) : null}
                <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                  {catalogQuery.data?.map((entry) => (
                    <Button
                      key={entry.id}
                      size="sm"
                      variant={catalogId === entry.id ? "primary" : "secondary"}
                      onClick={() => applyCatalog(entry)}
                    >
                      {entry.name}
                    </Button>
                  ))}
                </div>
              </section>
            ) : null}
            <TextField
              label="列表页 URL"
              value={rule.list_url}
              onChange={(event) => setRule((current) => ({ ...current, list_url: event.target.value }))}
              placeholder="https://example.com/news"
            />
            <TextField
              label="条目选择器"
              value={rule.item_selector}
              onChange={(event) =>
                setRule((current) => ({ ...current, item_selector: event.target.value }))
              }
              placeholder="article"
            />
            <TextField
              label="标题选择器"
              value={rule.title_selector ?? ""}
              onChange={(event) => updateSelector("title_selector", event.target.value)}
              placeholder="h2"
            />
            <TextField
              label="链接选择器"
              value={rule.link_selector ?? ""}
              onChange={(event) => updateSelector("link_selector", event.target.value)}
              placeholder="a"
            />
            <TextField
              label="摘要选择器"
              value={rule.summary_selector ?? ""}
              onChange={(event) => updateSelector("summary_selector", event.target.value)}
              placeholder="p"
            />
            <TextField
              label="图片选择器"
              value={rule.image_selector ?? ""}
              onChange={(event) => updateSelector("image_selector", event.target.value)}
              placeholder="img"
            />
            <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 13 }}>
              <input
                type="checkbox"
                checked={rule.use_json_ld}
                onChange={(event) =>
                  setRule((current) => ({ ...current, use_json_ld: event.target.checked }))
                }
              />
              使用 JSON-LD
            </label>
            <TextField
              label="最大条目数"
              type="number"
              min={1}
              max={100}
              value={String(rule.max_items)}
              onChange={(event) => {
                const parsed = Number.parseInt(event.target.value, 10);
                if (!Number.isFinite(parsed)) return;
                setRule((current) => ({ ...current, max_items: parsed }));
              }}
            />
            <TextField
              label="抓取源名称（选填）"
              value={captureTitle}
              onChange={(event) => setCaptureTitle(event.target.value)}
              placeholder="留空则使用页面标题"
            />
            <TextField
              label="所属分组目录"
              value={newSubFolder}
              onChange={(event) => setNewSubFolder(event.target.value)}
            />
            <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
              {VIEW_MODES.map((mode) => (
                <Button
                  key={mode}
                  size="sm"
                  variant={captureView === mode ? "primary" : "secondary"}
                  onClick={() => setCaptureView(mode)}
                >
                  视图: {mode}
                </Button>
              ))}
            </div>
            {addError ? <StatusBanner tone="danger" message={addError} /> : null}
            <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
              <Button
                disabled={previewMutation.isPending}
                onClick={() => {
                  if (previewMutation.isPending || !validateRule()) return;
                  setAddError(null);
                  previewMutation.mutate(rule);
                }}
              >
                {previewMutation.isPending ? "正在预览抓取…" : "在线预览抓取"}
              </Button>
              <Button
                variant="primary"
                disabled={captureMutation.isPending}
                onClick={() => {
                  if (captureMutation.isPending || !validateRule()) return;
                  setAddError(null);
                  captureMutation.mutate({
                    rule,
                    catalog_id: catalogId,
                    title: emptyToNull(captureTitle),
                    folder: newSubFolder.trim() || "默认分组",
                    view_mode: captureView,
                  });
                }}
              >
                {captureMutation.isPending ? "正在订阅网页抓取源…" : "订阅网页抓取源"}
              </Button>
            </div>
            {previewMeta ? <StatusBanner tone="info" message={previewMeta} /> : null}
            {previewItems?.map((item, index) => (
              <article
                key={`${item.canonical_url ?? item.title}-${index}`}
                style={{
                  border: "1px solid var(--lumi-border)",
                  borderRadius: "var(--lumi-radius-md)",
                  padding: 10,
                  display: "flex",
                  flexDirection: "column",
                  gap: 4,
                }}
              >
                <strong style={{ fontSize: 14 }}>{item.title}</strong>
                {item.author ? (
                  <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>{item.author}</div>
                ) : null}
                <div style={{ fontSize: 13, color: "var(--lumi-fg-secondary)" }}>{item.summary}</div>
              </article>
            ))}
          </div>
        ) : null}
      </div>
    </ModalDialog>
  );
}
