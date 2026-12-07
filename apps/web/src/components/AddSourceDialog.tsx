/** Folo-inspired Add Source Modal (`RSS / 网站发现` · `RSSHub 路由` · `OPML 导入`).
 *
 * Lazy-loaded from `App.tsx`. Preserves E2E semantic contracts:
 * - Input labeled `RSS / Atom 地址`
 * - Preview button `获取预览`
 * - Subscribe button `订阅`
 */

import { useMemo, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { Check, Compass, FileUp, Rss, Search } from 'lucide-react'
import {
  createSubscription,
  discoverWebsiteFeeds,
  importOpml,
  previewFeedUrl,
  previewOpmlImport,
  previewRssHubRoute,
} from '../api/client'
import {
  queryKeys,
  useCategoriesQuery,
  useRssHubCatalogQuery,
} from '../api/queries'
import type {
  DiscoveryCandidate,
  FeedPreviewResult,
  OpmlImportPreview,
  OpmlImportResult,
  RssHubPreviewResult,
  RssHubRoute,
} from '../api/types'
import { useReaderUi } from '../store/reader-ui'
import { Button } from './ui/Button'
import { Dialog } from './ui/Dialog'
import { Select } from './ui/Select'
import { Tabs } from './ui/Tabs'

type SourceTab = 'rss' | 'rsshub' | 'opml'

export default function AddSourceDialog({
  open,
  onClose,
}: {
  open: boolean
  onClose: () => void
}) {
  const queryClient = useQueryClient()
  const selectScope = useReaderUi((s) => s.selectScope)
  const categoriesQuery = useCategoriesQuery(open)
  const rsshubCatalogQuery = useRssHubCatalogQuery(open)

  const [tab, setTab] = useState<SourceTab>('rss')
  const [categoryId, setCategoryId] = useState('')

  // Tab 1: RSS / Website Discovery
  const [urlInput, setUrlInput] = useState('')
  const [feedPreview, setFeedPreview] = useState<FeedPreviewResult | null>(null)
  const [candidates, setCandidates] = useState<DiscoveryCandidate[]>([])
  const [previewLoading, setPreviewLoading] = useState(false)
  const [subscribing, setSubscribing] = useState(false)
  const [rssError, setRssError] = useState<string | null>(null)

  // Tab 2: RSSHub Route Catalog
  const [routeSearch, setRouteSearch] = useState('')
  const [selectedRouteId, setSelectedRouteId] = useState<string>('')
  const [routeParams, setRouteParams] = useState<Record<string, string>>({})
  const [rsshubPreview, setRsshubPreview] = useState<RssHubPreviewResult | null>(null)
  const [rsshubLoading, setRsshubLoading] = useState(false)
  const [rsshubError, setRsshubError] = useState<string | null>(null)

  // Tab 3: OPML Import
  const [opmlContent, setOpmlContent] = useState<string | null>(null)
  const [opmlPreview, setOpmlPreview] = useState<OpmlImportPreview | null>(null)
  const [opmlResult, setOpmlResult] = useState<OpmlImportResult | null>(null)
  const [opmlLoading, setOpmlLoading] = useState(false)
  const [opmlError, setOpmlError] = useState<string | null>(null)

  const refreshFeedQueries = async () => {
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: queryKeys.feeds }),
      queryClient.invalidateQueries({ queryKey: queryKeys.subscriptions }),
      queryClient.invalidateQueries({ queryKey: queryKeys.categories }),
      queryClient.invalidateQueries({ queryKey: ['entries'] }),
    ])
  }

  const handleFetchRssPreview = async (targetUrl?: string) => {
    const raw = (targetUrl ?? urlInput).trim()
    if (!raw) return
    setPreviewLoading(true)
    setRssError(null)
    setFeedPreview(null)
    setCandidates([])
    try {
      const preview = await previewFeedUrl(raw)
      setFeedPreview(preview)
    } catch (directErr) {
      // Fall back to HTML website feed discovery when user pasted a homepage URL
      try {
        const discovered = await discoverWebsiteFeeds(raw)
        if (discovered.candidates.length > 0) {
          setCandidates(discovered.candidates)
        } else {
          setRssError(
            directErr instanceof Error
              ? directErr.message
              : '未在该地址发现可用的 RSS / Atom 订阅源。',
          )
        }
      } catch {
        setRssError(
          directErr instanceof Error
            ? directErr.message
            : '预览失败，请检查地址是否正确。',
        )
      }
    } finally {
      setPreviewLoading(false)
    }
  }

  const handleSubscribeUrl = async (feedUrl: string, title?: string | null) => {
    setSubscribing(true)
    setRssError(null)
    setRsshubError(null)
    try {
      await createSubscription({
        feedUrl,
        categoryId: categoryId || null,
        title: title || null,
      })
      await refreshFeedQueries()
      selectScope({ kind: 'rss-feed', feedUrl })
      onClose()
    } catch (err) {
      const msg = err instanceof Error ? err.message : '订阅失败'
      if (tab === 'rsshub') setRsshubError(msg)
      else setRssError(msg)
    } finally {
      setSubscribing(false)
    }
  }

  const filteredRoutes = useMemo<RssHubRoute[]>(() => {
    const all = rsshubCatalogQuery.data?.routes ?? []
    const q = routeSearch.trim().toLowerCase()
    if (!q) return all
    return all.filter(
      (r) =>
        r.title.toLowerCase().includes(q) ||
        r.description.toLowerCase().includes(q) ||
        r.pathTemplate.toLowerCase().includes(q),
    )
  }, [rsshubCatalogQuery.data?.routes, routeSearch])

  const selectedRoute = useMemo(
    () => filteredRoutes.find((r) => r.id === selectedRouteId) ?? filteredRoutes[0] ?? null,
    [filteredRoutes, selectedRouteId],
  )

  const handlePreviewRsshub = async () => {
    if (!selectedRoute) return
    setRsshubLoading(true)
    setRsshubError(null)
    setRsshubPreview(null)
    try {
      const res = await previewRssHubRoute(selectedRoute.id, routeParams)
      setRsshubPreview(res)
    } catch (err) {
      setRsshubError(err instanceof Error ? err.message : 'RSSHub 路由预览失败')
    } finally {
      setRsshubLoading(false)
    }
  }

  const handleOpmlFileChange = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0]
    if (!file) return
    setOpmlLoading(true)
    setOpmlError(null)
    setOpmlPreview(null)
    setOpmlResult(null)
    try {
      const text = await file.text()
      setOpmlContent(text)
      const preview = await previewOpmlImport(text)
      setOpmlPreview(preview)
    } catch (err) {
      setOpmlError(err instanceof Error ? err.message : 'OPML 文件解析失败')
    } finally {
      setOpmlLoading(false)
    }
  }

  const handleConfirmOpmlImport = async () => {
    if (!opmlContent) return
    setOpmlLoading(true)
    setOpmlError(null)
    try {
      const result = await importOpml(opmlContent)
      setOpmlResult(result)
      await refreshFeedQueries()
    } catch (err) {
      setOpmlError(err instanceof Error ? err.message : 'OPML 导入失败')
    } finally {
      setOpmlLoading(false)
    }
  }

  const categoryOptions = [
    { value: '', label: '默认（未分类）' },
    ...(categoriesQuery.data ?? []).map((c) => ({
      value: c.id,
      label: c.label,
    })),
  ]

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title="添加订阅来源"
      panelClassName="max-w-xl"
    >
      <Tabs
        aria-label="来源类型"
        value={tab}
        onValueChange={setTab}
        options={[
          {
            value: 'rss',
            label: (
              <span className="inline-flex items-center gap-1.5">
                <Rss className="size-3.5" />
                RSS / 网站发现
              </span>
            ),
          },
          {
            value: 'rsshub',
            label: (
              <span className="inline-flex items-center gap-1.5">
                <Compass className="size-3.5" />
                RSSHub 路由
              </span>
            ),
          },
          {
            value: 'opml',
            label: (
              <span className="inline-flex items-center gap-1.5">
                <FileUp className="size-3.5" />
                OPML 导入
              </span>
            ),
          },
        ]}
        panels={{
          rss: (
            <div className="space-y-4">
              <div className="space-y-1.5">
                <label
                  htmlFor="add-source-rss-url"
                  className="block text-xs font-medium text-[var(--lumi-text-secondary)]"
                >
                  RSS / Atom 地址
                </label>
                <div className="flex gap-2">
                  <input
                    id="add-source-rss-url"
                    type="url"
                    value={urlInput}
                    onChange={(e) => {
                      setUrlInput(e.target.value)
                      setFeedPreview(null)
                      setRssError(null)
                    }}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        e.preventDefault()
                        void handleFetchRssPreview()
                      }
                    }}
                    placeholder="https://example.com/feed.xml 或网站首页地址"
                    data-lumi-focus-ring=""
                    className="h-9 flex-1 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-sm text-[var(--lumi-text-primary)]"
                  />
                  <Button
                    variant="secondary"
                    size="sm"
                    loading={previewLoading}
                    disabled={!urlInput.trim()}
                    onClick={() => void handleFetchRssPreview()}
                  >
                    获取预览
                  </Button>
                </div>
                <p className="text-[11px] text-[var(--lumi-text-tertiary)]">
                  支持直接粘贴 RSS / Atom 链接，或输入博客/站点网址自动探测订阅源。
                </p>
              </div>

              <div className="space-y-1.5">
                <label
                  htmlFor="add-source-cat"
                  className="block text-xs font-medium text-[var(--lumi-text-secondary)]"
                >
                  归属分类
                </label>
                <Select
                  id="add-source-cat"
                  className="w-full"
                  value={categoryId}
                  onChange={(e) => setCategoryId(e.target.value)}
                  options={categoryOptions}
                />
              </div>

              {rssError && (
                <p role="alert" className="text-xs text-[var(--lumi-danger)]">
                  {rssError}
                </p>
              )}

              {feedPreview && (
                <div className="rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-3.5">
                  <div className="flex items-start justify-between gap-3">
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-2">
                        <span className="truncate text-sm font-semibold text-[var(--lumi-text-primary)]">
                          {feedPreview.title}
                        </span>
                        <span className="rounded bg-[var(--lumi-surface-hover)] px-1.5 py-0.5 font-mono text-[10px] uppercase text-[var(--lumi-text-tertiary)]">
                          {feedPreview.format}
                        </span>
                      </div>
                      {feedPreview.description && (
                        <p className="mt-1 line-clamp-2 text-xs text-[var(--lumi-text-secondary)]">
                          {feedPreview.description}
                        </p>
                      )}
                      <p className="mt-1 truncate font-mono text-[11px] text-[var(--lumi-text-tertiary)]">
                        {feedPreview.feedUrl}
                      </p>
                    </div>
                    {feedPreview.alreadySubscribed ? (
                      <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-[var(--lumi-surface-hover)] px-2.5 py-1 text-xs text-[var(--lumi-text-secondary)]">
                        <Check className="size-3.5" />
                        已订阅
                      </span>
                    ) : (
                      <Button
                        variant="primary"
                        size="sm"
                        loading={subscribing}
                        onClick={() =>
                          void handleSubscribeUrl(feedPreview.feedUrl, feedPreview.title)
                        }
                      >
                        订阅
                      </Button>
                    )}
                  </div>
                </div>
              )}

              {candidates.length > 0 && (
                <div className="space-y-2">
                  <div className="text-xs font-medium text-[var(--lumi-text-secondary)]">
                    在该站点发现 {candidates.length} 个候选订阅源：
                  </div>
                  <div className="max-h-52 space-y-1.5 overflow-y-auto">
                    {candidates.map((cand) => (
                      <div
                        key={cand.feedUrl}
                        className="flex items-center justify-between gap-2 rounded-[var(--lumi-radius-md)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-2.5"
                      >
                        <div className="min-w-0 flex-1">
                          <div className="truncate text-xs font-semibold">
                            {cand.title || cand.feedUrl}
                          </div>
                          <div className="truncate font-mono text-[11px] text-[var(--lumi-text-tertiary)]">
                            {cand.feedUrl}
                          </div>
                        </div>
                        <Button
                          variant="secondary"
                          size="sm"
                          onClick={() => {
                            setUrlInput(cand.feedUrl)
                            void handleFetchRssPreview(cand.feedUrl)
                          }}
                        >
                          预览
                        </Button>
                      </div>
                    ))}
                  </div>
                </div>
              )}
            </div>
          ),

          rsshub: (
            <div className="space-y-3.5">
              {rsshubCatalogQuery.data && !rsshubCatalogQuery.data.configured && (
                <div className="rounded-[var(--lumi-radius-md)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 py-2 text-xs text-[var(--lumi-text-secondary)]">
                  当前实例尚未配置 RSSHub 地址，可在「设置 → RSSHub」中查看探测状态。
                </div>
              )}

              <div className="relative flex items-center">
                <Search className="pointer-events-none absolute left-2.5 size-3.5 text-[var(--lumi-text-tertiary)]" />
                <input
                  type="search"
                  value={routeSearch}
                  onChange={(e) => setRouteSearch(e.target.value)}
                  placeholder="搜索 RSSHub 路由（如 GitHub、Bilibili、知乎…）"
                  aria-label="搜索 RSSHub 路由"
                  data-lumi-focus-ring=""
                  className="h-9 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] pr-3 pl-8 text-sm"
                />
              </div>

              {filteredRoutes.length > 0 && (
                <div className="space-y-1">
                  <label className="block text-xs font-medium text-[var(--lumi-text-secondary)]">
                    选择路由模板
                  </label>
                  <Select
                    aria-label="选择路由模板"
                    className="w-full"
                    value={selectedRoute?.id ?? ''}
                    onChange={(e) => {
                      setSelectedRouteId(e.target.value)
                      setRouteParams({})
                      setRsshubPreview(null)
                    }}
                    options={filteredRoutes.map((r) => ({
                      value: r.id,
                      label: `${r.title} (${r.pathTemplate})`,
                    }))}
                  />
                </div>
              )}

              {selectedRoute && (
                <div className="space-y-3 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-3">
                  <p className="text-xs text-[var(--lumi-text-secondary)]">
                    {selectedRoute.description}
                  </p>
                  {selectedRoute.parameters.map((param) => (
                    <div key={param.key} className="space-y-1">
                      <label className="block text-xs font-medium text-[var(--lumi-text-primary)]">
                        {param.label}
                        {param.required && (
                          <span className="ml-1 text-[var(--lumi-danger)]">*</span>
                        )}
                      </label>
                      <input
                        type="text"
                        value={routeParams[param.key] ?? ''}
                        onChange={(e) =>
                          setRouteParams((prev) => ({
                            ...prev,
                            [param.key]: e.target.value,
                          }))
                        }
                        placeholder={param.example ? `例如：${param.example}` : ''}
                        data-lumi-focus-ring=""
                        className="h-8.5 w-full rounded-[var(--lumi-radius-md)] border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-2.5 text-xs"
                      />
                      {param.help && (
                        <p className="text-[11px] text-[var(--lumi-text-tertiary)]">
                          {param.help}
                        </p>
                      )}
                    </div>
                  ))}

                  <div className="flex items-center justify-between gap-2 pt-1">
                    <Select
                      aria-label="RSSHub 归属分类"
                      value={categoryId}
                      onChange={(e) => setCategoryId(e.target.value)}
                      options={categoryOptions}
                    />
                    <Button
                      variant="secondary"
                      size="sm"
                      loading={rsshubLoading}
                      onClick={() => void handlePreviewRsshub()}
                    >
                      获取预览
                    </Button>
                  </div>
                </div>
              )}

              {rsshubError && (
                <p role="alert" className="text-xs text-[var(--lumi-danger)]">
                  {rsshubError}
                </p>
              )}

              {rsshubPreview && (
                <div className="flex items-center justify-between gap-3 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-3">
                  <div className="min-w-0 flex-1">
                    <div className="truncate text-sm font-semibold">
                      {rsshubPreview.title}
                    </div>
                    <div className="truncate font-mono text-[11px] text-[var(--lumi-text-tertiary)]">
                      {rsshubPreview.feedUrl}
                    </div>
                  </div>
                  <Button
                    variant="primary"
                    size="sm"
                    loading={subscribing}
                    disabled={rsshubPreview.alreadySubscribed}
                    onClick={() =>
                      void handleSubscribeUrl(rsshubPreview.feedUrl, rsshubPreview.title)
                    }
                  >
                    {rsshubPreview.alreadySubscribed ? '已订阅' : '订阅'}
                  </Button>
                </div>
              )}
            </div>
          ),

          opml: (
            <div className="space-y-4">
              <div className="space-y-1.5">
                <label
                  htmlFor="add-source-opml-file"
                  className="block text-xs font-medium text-[var(--lumi-text-secondary)]"
                >
                  选择 OPML / XML 订阅列表文件
                </label>
                <input
                  id="add-source-opml-file"
                  type="file"
                  accept=".opml,.xml,text/xml,application/xml"
                  onChange={(e) => void handleOpmlFileChange(e)}
                  className="block w-full text-xs text-[var(--lumi-text-secondary)] file:mr-3 file:rounded-[var(--lumi-radius-md)] file:border-0 file:bg-[var(--lumi-surface-hover)] file:px-3 file:py-1.5 file:text-xs file:font-medium file:text-[var(--lumi-text-primary)]"
                />
              </div>

              {opmlError && (
                <p role="alert" className="text-xs text-[var(--lumi-danger)]">
                  {opmlError}
                </p>
              )}

              {opmlPreview && !opmlResult && (
                <div className="space-y-3 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-3.5 text-xs">
                  <div className="flex flex-wrap gap-3 font-medium">
                    <span>共 {opmlPreview.totalFeeds} 个订阅源</span>
                    <span className="text-[var(--lumi-accent-text)]">
                      新增 {opmlPreview.newFeeds} 个
                    </span>
                    <span className="text-[var(--lumi-text-tertiary)]">
                      已存在 {opmlPreview.duplicates} 个
                    </span>
                  </div>
                  <div className="flex justify-end">
                    <Button
                      variant="primary"
                      size="sm"
                      loading={opmlLoading}
                      disabled={opmlPreview.newFeeds === 0}
                      onClick={() => void handleConfirmOpmlImport()}
                    >
                      确认导入
                    </Button>
                  </div>
                </div>
              )}

              {opmlResult && (
                <div className="rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-accent-soft)] p-3.5 text-xs text-[var(--lumi-accent-text)]">
                  成功导入 {opmlResult.added.length} 个订阅源（跳过已存在{' '}
                  {opmlResult.duplicates.length} 个，失败 {opmlResult.failed.length} 个）。
                </div>
              )}
            </div>
          ),
        }}
      />
    </Dialog>
  )
}
