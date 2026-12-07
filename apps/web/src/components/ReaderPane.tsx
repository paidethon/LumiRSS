/** Folo-inspired Immersive Article Reader (Pane 3).
 *
 * Architecture & Security Invariants:
 * - Opening an article NEVER auto-marks it read.
 * - Read / Star mutations strictly use set semantics (`true` / `false`).
 * - Single-pass inert DOM transforms -> `DOMPurify` (`sanitizeArticleHtml`) final boundary.
 * - Bilingual / Translated overlay injects strictly via `textContent` (`applyOverlay`).
 * - 100% serene whitespace below article body (zero clutter cards or floating widgets).
 */

import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import {
  ArrowLeft,
  BookmarkPlus,
  BookOpen,
  Circle,
  CircleCheck,
  Clock,
  Columns2,
  Copy,
  ExternalLink,
  FileText,
  Languages,
  ListTree,
  MoreHorizontal,
  Scissors,
  Sparkles,
  Star,
  Type,
  X,
} from 'lucide-react'
import { NUMERIC_RANGES } from '../api/generated/settings-meta'
import {
  createBookmark,
  createClipFromUrl,
  generateEntrySummary,
  generateEntryTranslation,
  generateTranslationSegments,
  lookupTranslationSegments,
} from '../api/client'
import {
  queryKeys,
  useAiSettingsQuery,
  useEntryDetailQuery,
  useEntryStateMutation,
  useEntrySummaryQuery,
  useReadLaterRefsQuery,
  useToggleReadLaterMutation,
} from '../api/queries'
import type { EntrySummary } from '../api/types'
import {
  plainTextToHtml,
  renderArticleAsync,
  renderArticleSync,
  type PipelineOutput,
} from '../lib/article-pipeline'
import { decorateCodeCopyButtons } from '../lib/code-copy'
import { formatPublishedAt } from '../lib/date-format'
import {
  isPlayableEnclosure,
  readEnclosurePositions,
  recordEnclosurePosition,
} from '../lib/enclosure'
import {
  createLocalTranslator,
  detectArticleLanguage,
  isSameLanguage,
} from '../lib/local-translator'
import { formatReadingTime, textFromHtml } from '../lib/reading-time'
import { safeExternalHttpUrl } from '../lib/safe-external-http-url'
import { SourceGlyph, resolveSourceName } from '../lib/source-meta'
import {
  annotateBlocks,
  applyOverlay,
  resetOverlay,
  type ReaderViewMode,
} from '../lib/translation-blocks'
import {
  useAppSettings,
  type ReaderBackground,
  type ReaderFontFamily,
} from '../store/app-settings'
import { useReaderUi } from '../store/reader-ui'
import { Button } from './ui/Button'
import { cx } from './ui/cx'
import { Dialog } from './ui/Dialog'
import { EmptyState } from './ui/EmptyState'
import { IconButton } from './ui/IconButton'
import { Menu } from './ui/Menu'
import { Popover } from './ui/Popover'
import { Select } from './ui/Select'
import { Skeleton } from './ui/Skeleton'
import { Slider } from './ui/Slider'

export interface ReaderPaneProps {
  isMobile: boolean
}

const FONT_OPTIONS: Array<{ value: ReaderFontFamily; label: string }> = [
  { value: 'system', label: '系统默认' },
  { value: 'sans', label: '现代无衬线' },
  { value: 'serif', label: '经典衬线体' },
  { value: 'lxgw-wenkai', label: '霞鹜文楷' },
  { value: 'source-han-serif', label: '思源宋体' },
  { value: 'source-han-sans', label: '思源黑体' },
  { value: 'zhuque-fangsong', label: '朱雀仿宋' },
  { value: 'source-serif-4', label: 'Source Serif 4' },
  { value: 'source-sans-3', label: 'Source Sans 3' },
  { value: 'mono', label: '等宽代码体' },
]

const PAPER_SWATCHES: Array<{ value: ReaderBackground; label: string; preview: string }> = [
  { value: 'follow', label: '跟随主题', preview: 'var(--lumi-canvas)' },
  { value: 'paper', label: '纯白纸张', preview: '#fffefb' },
  { value: 'warm', label: '暖白信笺', preview: '#faf5ec' },
  { value: 'sepia', label: '复古羊皮', preview: '#f6efe2' },
  { value: 'mint', label: '清新护眼', preview: '#edf6ee' },
]

export function ReaderPane({ isMobile }: ReaderPaneProps) {
  const selectedEntryRef = useReaderUi((s) => s.selectedEntryRef)

  if (!selectedEntryRef) {
    return (
      <main
        aria-label="阅读器"
        className="flex h-full w-full flex-col items-center justify-center bg-[var(--lumi-reader-bg,var(--lumi-canvas))] p-8 text-[var(--lumi-text-primary)]"
      >
        <div className="flex max-w-xs flex-col items-center text-center">
          <div className="mb-4 flex size-12 items-center justify-center rounded-2xl bg-[var(--lumi-surface)] text-[var(--lumi-text-tertiary)] shadow-xs">
            <BookOpen className="size-6" />
          </div>
          <p className="text-sm font-medium text-[var(--lumi-text-secondary)]">
            选择一篇文章开始阅读
          </p>
          <p className="mt-1.5 text-xs text-[var(--lumi-text-tertiary)]">
            按 <kbd className="rounded border border-[var(--lumi-border)] px-1 py-0.5 font-mono text-[10px]">J</kbd> /{' '}
            <kbd className="rounded border border-[var(--lumi-border)] px-1 py-0.5 font-mono text-[10px]">K</kbd> 切换文章 ·{' '}
            <kbd className="rounded border border-[var(--lumi-border)] px-1 py-0.5 font-mono text-[10px]">⌘K</kbd> 全局搜索
          </p>
        </div>
      </main>
    )
  }

  return <ActiveReaderContent key={selectedEntryRef} entryRef={selectedEntryRef} isMobile={isMobile} />
}

function ActiveReaderContent({
  entryRef: selectedEntryRef,
  isMobile,
}: {
  entryRef: string
  isMobile: boolean
}) {
  const queryClient = useQueryClient()
  const selectEntry = useReaderUi((s) => s.selectEntry)
  const openSettings = useReaderUi((s) => s.openSettings)

  const settings = useAppSettings((s) => s.settings)
  const resolvedTheme = useAppSettings((s) => s.resolvedTheme)
  const updateSettings = useAppSettings((s) => s.updateSettings)

  const [extractOnce, setExtractOnce] = useState(false)
  const [summaryOpen, setSummaryOpen] = useState(false)
  const [summaryGenerating, setSummaryGenerating] = useState(false)
  const [summaryError, setSummaryError] = useState<string | null>(null)

  const [viewMode, setViewMode] = useState<ReaderViewMode>('original')
  const [translating, setTranslating] = useState(false)
  const [translationError, setTranslationError] = useState<string | null>(null)
  const [translatedTitle, setTranslatedTitle] = useState<string | null>(null)
  const [translationRetryNonce, setTranslationRetryNonce] = useState(0)

  const [lightboxSrc, setLightboxSrc] = useState<string | null>(null)
  const [actionToast, setActionToast] = useState<string | null>(null)
  const [scrollProgress, setScrollProgress] = useState(0)
  const [asyncPipeline, setAsyncPipeline] = useState<{
    key: string
    output: PipelineOutput
  } | null>(null)

  const scrollContainerRef = useRef<HTMLDivElement>(null)
  const contentRef = useRef<HTMLDivElement>(null)
  const autoMarkedRef = useRef<string | null>(null)

  const showToast = useCallback((msg: string) => {
    setActionToast(msg)
    window.setTimeout(() => {
      setActionToast((prev) => (prev === msg ? null : prev))
    }, 2200)
  }, [])

  const detailQuery = useEntryDetailQuery(selectedEntryRef, extractOnce)
  const summaryQuery = useEntrySummaryQuery(selectedEntryRef)
  const aiSettingsQuery = useAiSettingsQuery(Boolean(selectedEntryRef))
  const readLaterRefsQuery = useReadLaterRefsQuery()

  const stateMutation = useEntryStateMutation()
  const toggleReadLater = useToggleReadLaterMutation()

  const detail = detailQuery.data
  const isQueued = Boolean(
    selectedEntryRef && readLaterRefsQuery.data?.refs.includes(selectedEntryRef),
  )

  const rawSourceHtml = useMemo(() => {
    if (!detail) return ''
    if (detail.contentHtml && detail.contentHtml.trim() !== '') {
      return detail.contentHtml
    }
    if (detail.contentText && detail.contentText.trim() !== '') {
      return plainTextToHtml(detail.contentText)
    }
    return ''
  }, [detail])

  const syncPipeline = useMemo(
    () => renderArticleSync(rawSourceHtml),
    [rawSourceHtml],
  )

  const pipelineKey = `${selectedEntryRef ?? ''}:${extractOnce ? '1' : '0'}:${settings.readerChineseConversion}:${settings.readerCodeHighlight}:${settings.readerCodeTheme}:${resolvedTheme}`

  useEffect(() => {
    if (!rawSourceHtml) return
    let cancelled = false
    void renderArticleAsync(rawSourceHtml, {
      chineseConversion: settings.readerChineseConversion,
      codeHighlight: settings.readerCodeHighlight,
      codeTheme: settings.readerCodeTheme,
      resolvedTheme,
    }).then((result) => {
      if (!cancelled && result) {
        setAsyncPipeline({ key: pipelineKey, output: result })
      }
    })
    return () => {
      cancelled = true
    }
  }, [
    rawSourceHtml,
    pipelineKey,
    settings.readerChineseConversion,
    settings.readerCodeHighlight,
    settings.readerCodeTheme,
    resolvedTheme,
  ])

  const effectiveOutput =
    asyncPipeline?.key === pipelineKey ? asyncPipeline.output : syncPipeline

  const plainBodyText = useMemo(
    () => (effectiveOutput.html ? textFromHtml(effectiveOutput.html) : ''),
    [effectiveOutput.html],
  )

  // Decorate code copy buttons after sanitized HTML renders
  useEffect(() => {
    const el = contentRef.current
    if (!el) return
    decorateCodeCopyButtons(el)
  }, [effectiveOutput.html])

  // Paragraph-aligned Bilingual / Translated Overlay effect
  useEffect(() => {
    const container = contentRef.current
    if (!container || !selectedEntryRef || !detail) return

    if (viewMode === 'original') {
      resetOverlay(container)
      return
    }

    const blocks = annotateBlocks(container)
    if (blocks.length === 0) return

    const abortController = new AbortController()
    const engine = aiSettingsQuery.data?.translationEngine ?? 'ai'
    const targetLang = aiSettingsQuery.data?.translationLanguage ?? 'zh-CN'

    const runTranslation = async () => {
      await Promise.resolve()
      if (abortController.signal.aborted) return
      setTranslating(true)
      setTranslationError(null)
      try {
        if (engine === 'browser') {
          const detected = await detectArticleLanguage(plainBodyText)
          if (isSameLanguage(detected.lang, targetLang)) {
            setTranslating(false)
            return
          }
          const translator = await createLocalTranslator(detected.lang, targetLang)
          try {
            if (detail.title) {
              const tTitle = await translator.translate(detail.title, abortController.signal)
              if (!abortController.signal.aborted) setTranslatedTitle(tTitle)
            }
            const texts = new Map<number, string>()
            for (const block of blocks) {
              if (abortController.signal.aborted) return
              const translated = await translator.translate(block.text, abortController.signal)
              texts.set(block.index, translated)
            }
            if (!abortController.signal.aborted && contentRef.current) {
              applyOverlay(contentRef.current, { texts, mode: viewMode })
            }
          } finally {
            translator.destroy()
          }
        } else {
          // AI provider translation: fast cache lookup first, then generate missing segments
          const lookup = await lookupTranslationSegments(
            selectedEntryRef,
            blocks,
            abortController.signal,
          )
          const texts = new Map<number, string>()
          let hasMissing = false
          for (const seg of lookup.segments ?? []) {
            if (seg.status === 'success' && seg.translatedText) {
              texts.set(seg.index, seg.translatedText)
            } else {
              hasMissing = true
            }
          }
          if (texts.size > 0 && !abortController.signal.aborted && contentRef.current) {
            applyOverlay(contentRef.current, { texts, mode: viewMode })
          }

          if (hasMissing) {
            const generated = await generateTranslationSegments(
              selectedEntryRef,
              blocks,
              abortController.signal,
            )
            for (const seg of generated.segments ?? []) {
              if (seg.status === 'success' && seg.translatedText) {
                texts.set(seg.index, seg.translatedText)
              }
            }
            if (!abortController.signal.aborted && contentRef.current) {
              applyOverlay(contentRef.current, { texts, mode: viewMode })
            }
          }

          // Best-effort title translation
          if (detail.title && !abortController.signal.aborted) {
            generateEntryTranslation(selectedEntryRef)
              .then((res) => {
                if (!abortController.signal.aborted && res.translatedTitle) {
                  setTranslatedTitle(res.translatedTitle)
                }
              })
              .catch(() => {
                /* body segments already rendered */
              })
          }
        }
      } catch (err) {
        if (abortController.signal.aborted) return
        setTranslationError(
          err instanceof Error ? err.message : '翻译生成失败，请检查 AI 配置后重试。',
        )
      } finally {
        if (!abortController.signal.aborted) {
          setTranslating(false)
        }
      }
    }

    void runTranslation()
    return () => {
      abortController.abort()
    }
  }, [
    viewMode,
    selectedEntryRef,
    detail,
    effectiveOutput.html,
    plainBodyText,
    aiSettingsQuery.data?.translationEngine,
    aiSettingsQuery.data?.translationLanguage,
    translationRetryNonce,
  ])

  const runGenerateSummary = useCallback(async () => {
    if (!selectedEntryRef || summaryGenerating) return
    setSummaryOpen(true)
    setSummaryGenerating(true)
    setSummaryError(null)
    try {
      const result = await generateEntrySummary(selectedEntryRef)
      queryClient.setQueryData<EntrySummary>(
        queryKeys.entrySummary(selectedEntryRef),
        result,
      )
      if (result.status === 'failed') {
        setSummaryError('AI 摘要生成失败，请检查 AI 服务配置。')
      }
    } catch (err) {
      setSummaryError(
        err instanceof Error ? err.message : 'AI 摘要生成失败，请检查 AI 服务配置。',
      )
    } finally {
      setSummaryGenerating(false)
    }
  }, [selectedEntryRef, summaryGenerating, queryClient])

  const handleSummaryButtonClick = () => {
    const cached = summaryQuery.data?.status === 'success' && Boolean(summaryQuery.data.summary)
    if (cached) {
      setSummaryOpen((prev) => !prev)
      return
    }
    if (!summaryOpen) {
      void runGenerateSummary()
    } else {
      setSummaryOpen(false)
    }
  }

  const handleScroll = (e: React.UIEvent<HTMLDivElement>) => {
    const target = e.currentTarget
    const maxScroll = target.scrollHeight - target.clientHeight
    if (maxScroll <= 0) {
      setScrollProgress(0)
      return
    }
    const ratio = Math.min(1, Math.max(0, target.scrollTop / maxScroll))
    setScrollProgress(ratio)

    if (
      settings.readerAutoMarkRead &&
      detail &&
      !detail.read &&
      selectedEntryRef &&
      autoMarkedRef.current !== selectedEntryRef &&
      ratio >= 0.92
    ) {
      autoMarkedRef.current = selectedEntryRef
      stateMutation.mutate({ entryRef: selectedEntryRef, read: true })
    }
  }

  const handleContentClick = (e: React.MouseEvent<HTMLDivElement>) => {
    const target = e.target as HTMLElement | null
    if (!target) return
    if (target.tagName === 'IMG' && target.getAttribute('data-lumi-lightbox-ready') === '1') {
      const src = safeExternalHttpUrl(target.getAttribute('src'))
      if (src) {
        e.preventDefault()
        setLightboxSrc(src)
      }
    }
  }

  const safeArticleUrl = safeExternalHttpUrl(detail?.url)

  const playableEnclosure = useMemo(() => {
    const list = detail?.enclosure ?? []
    for (const item of list) {
      const safeHref = safeExternalHttpUrl(item.href)
      if (safeHref && isPlayableEnclosure({ href: safeHref, type: item.type })) {
        return { href: safeHref, type: item.type ?? '' }
      }
    }
    return null
  }, [detail?.enclosure])

  const cachedSummaryText =
    summaryQuery.data?.status === 'success' && summaryQuery.data.summary
      ? summaryQuery.data.summary
      : null

  const showSummaryCard = summaryOpen || Boolean(cachedSummaryText)

  return (
    <main
      aria-label="阅读器"
      className="relative flex h-full w-full flex-col bg-[var(--lumi-reader-bg,var(--lumi-canvas))] text-[var(--lumi-reader-text,var(--lumi-text-primary))]"
    >
      {/* Reading Progress Hairline */}
      {settings.readerShowReadingProgress && scrollProgress > 0 && (
        <div
          aria-hidden="true"
          className="pointer-events-none absolute top-0 right-0 left-0 z-20 h-0.5 bg-transparent"
        >
          <div
            className="h-full bg-[var(--lumi-accent)] transition-[width] duration-75"
            style={{ width: `${Math.round(scrollProgress * 100)}%` }}
          />
        </div>
      )}

      {/* Minimal Sticky Translucent Folo Reader Toolbar */}
      <header className="lumi-glass sticky top-0 z-10 flex h-13 shrink-0 items-center justify-between gap-2 border-b border-[var(--lumi-border)] px-3 pt-[var(--safe-top)] text-[var(--lumi-text-primary)]">
        <div className="flex items-center gap-1">
          {isMobile ? (
            <IconButton
              icon={<ArrowLeft className="size-4" />}
              label="返回列表"
              touch
              onClick={() => selectEntry(null)}
            />
          ) : (
            <IconButton
              icon={<Columns2 className="size-4" />}
              label={settings.timelineCollapsed ? '展开列表' : '收起列表'}
              title={settings.timelineCollapsed ? '展开文章列表' : '专注阅读（收起列表）'}
              onClick={() =>
                updateSettings({ timelineCollapsed: !settings.timelineCollapsed })
              }
            />
          )}

          {effectiveOutput.toc.length >= 3 && (
            <Popover
              width={250}
              trigger={({ triggerProps }) => (
                <IconButton
                  {...triggerProps}
                  icon={<ListTree className="size-4" />}
                  label="文章目录"
                  title="文章大纲目录"
                />
              )}
            >
              {(close) => (
                <div className="max-h-72 overflow-y-auto">
                  <div className="mb-1.5 px-2 text-xs font-semibold text-[var(--lumi-text-tertiary)]">
                    目录大纲
                  </div>
                  <div className="space-y-0.5">
                    {effectiveOutput.toc.map((item) => (
                      <button
                        key={item.id}
                        type="button"
                        onClick={() => {
                          const target = contentRef.current?.querySelector(
                            `#${CSS.escape(item.id)}`,
                          )
                          target?.scrollIntoView({ behavior: 'smooth', block: 'start' })
                          close()
                        }}
                        className={cx(
                          'block w-full truncate rounded-[var(--lumi-radius-sm)] px-2 py-1.5 text-left text-xs text-[var(--lumi-text-secondary)] hover:bg-[var(--lumi-surface-hover)] hover:text-[var(--lumi-text-primary)]',
                          item.level === 3 && 'pl-5',
                          item.level === 4 && 'pl-8',
                        )}
                      >
                        {item.text}
                      </button>
                    ))}
                  </div>
                </div>
              )}
            </Popover>
          )}
        </div>

        {/* Right Reader Actions */}
        {detail && (
          <div className="flex items-center gap-1">
            <IconButton
              icon={
                detail.read ? (
                  <Circle className="size-4" />
                ) : (
                  <CircleCheck className="size-4 text-[var(--lumi-accent)]" />
                )
              }
              label={detail.read ? '标记为未读' : '标记为已读'}
              title={detail.read ? '标记为未读' : '标记为已读'}
              onClick={() =>
                stateMutation.mutate({
                  entryRef: detail.entryRef,
                  read: !detail.read,
                })
              }
            />

            <IconButton
              icon={
                <Star
                  className={cx(
                    'size-4',
                    detail.starred && 'fill-amber-400 text-amber-500',
                  )}
                />
              }
              label={detail.starred ? '取消收藏' : '收藏'}
              title={detail.starred ? '取消收藏' : '收藏'}
              onClick={() =>
                stateMutation.mutate({
                  entryRef: detail.entryRef,
                  starred: !detail.starred,
                })
              }
            />

            <IconButton
              icon={
                <Clock
                  className={cx('size-4', isQueued && 'text-[var(--lumi-accent)]')}
                />
              }
              label={isQueued ? '移出稍后读' : '加入稍后读'}
              title={isQueued ? '移出稍后读' : '加入稍后读'}
              onClick={() =>
                toggleReadLater.mutate({
                  entryRef: detail.entryRef,
                  nextQueued: !isQueued,
                  metadata: {
                    title: detail.title,
                    feedTitle: detail.feedTitle,
                    feedUrl: detail.feedUrl,
                    url: detail.url,
                    author: detail.author,
                    publishedAt: detail.publishedAt,
                  },
                })
              }
            />

            <Button
              variant="ghost"
              size="sm"
              loading={summaryGenerating}
              onClick={handleSummaryButtonClick}
              className={cx(
                'h-8 px-2 text-xs',
                showSummaryCard &&
                  'bg-[var(--lumi-accent-soft)] text-[var(--lumi-accent-text)]',
              )}
            >
              <Sparkles className="size-3.5" />
              <span className="max-sm:sr-only">AI 摘要</span>
            </Button>

            {/* Translation Mode Menu */}
            <Menu
              trigger={({ triggerProps }) => (
                <button
                  type="button"
                  {...triggerProps}
                  aria-label="翻译模式"
                  title="切换原文 / 双语对照 / 仅译文"
                  data-lumi-focus-ring=""
                  className={cx(
                    'inline-flex h-8 items-center gap-1 rounded-[var(--lumi-radius-md)] px-2 text-xs font-medium transition-colors',
                    viewMode !== 'original'
                      ? 'bg-[var(--lumi-accent-soft)] text-[var(--lumi-accent-text)]'
                      : 'text-[var(--lumi-text-secondary)] hover:bg-[var(--lumi-surface-hover)] hover:text-[var(--lumi-text-primary)]',
                  )}
                >
                  <Languages className="size-3.5" />
                  <span className="max-sm:sr-only">
                    {viewMode === 'bilingual'
                      ? '双语'
                      : viewMode === 'translated'
                        ? '译文'
                        : '翻译'}
                  </span>
                </button>
              )}
              items={[
                { key: 'original', content: '显示原文' },
                { key: 'bilingual', content: '双语对照翻译' },
                { key: 'translated', content: '仅显示译文' },
              ]}
              onSelect={(key) => {
                const next = key as ReaderViewMode
                setViewMode(next)
                if (next === 'original') {
                  setTranslating(false)
                  setTranslationError(null)
                }
              }}
            />

            {/* Typography Aa Popover */}
            <Popover
              width={300}
              trigger={({ triggerProps }) => (
                <IconButton
                  {...triggerProps}
                  icon={<Type className="size-4" />}
                  label="排版设置"
                  title="阅读字体与排版"
                />
              )}
            >
              {() => (
                <div className="space-y-3.5 p-1">
                  <div className="space-y-1">
                    <label className="block text-xs font-medium text-[var(--lumi-text-secondary)]">
                      正文字体
                    </label>
                    <Select
                      aria-label="正文字体"
                      className="w-full"
                      value={settings.readerFontFamily}
                      onChange={(e) =>
                        updateSettings({
                          readerFontFamily: e.target.value as ReaderFontFamily,
                        })
                      }
                      options={FONT_OPTIONS}
                    />
                  </div>

                  <Slider
                    label="字号"
                    steppers
                    value={settings.readerFontSize}
                    min={NUMERIC_RANGES.readerFontSize.min}
                    max={NUMERIC_RANGES.readerFontSize.max}
                    step={NUMERIC_RANGES.readerFontSize.step}
                    formatValue={(v) => `${v}px`}
                    onChange={(v) => updateSettings({ readerFontSize: v })}
                  />

                  <Slider
                    label="行高"
                    value={settings.readerLineHeight}
                    min={NUMERIC_RANGES.readerLineHeight.min}
                    max={NUMERIC_RANGES.readerLineHeight.max}
                    step={NUMERIC_RANGES.readerLineHeight.step}
                    onChange={(v) => updateSettings({ readerLineHeight: v })}
                  />

                  <Slider
                    label="版心宽度"
                    value={settings.readerContentWidth}
                    min={NUMERIC_RANGES.readerContentWidth.min}
                    max={NUMERIC_RANGES.readerContentWidth.max}
                    step={NUMERIC_RANGES.readerContentWidth.step}
                    formatValue={(v) => `${v}px`}
                    onChange={(v) => updateSettings({ readerContentWidth: v })}
                  />

                  <div className="space-y-1.5">
                    <span className="block text-xs font-medium text-[var(--lumi-text-secondary)]">
                      纸张背景
                    </span>
                    <div className="flex items-center gap-2">
                      {PAPER_SWATCHES.map((swatch) => {
                        const active = settings.readerBackground === swatch.value
                        return (
                          <button
                            key={swatch.value}
                            type="button"
                            aria-label={swatch.label}
                            title={swatch.label}
                            onClick={() =>
                              updateSettings({ readerBackground: swatch.value })
                            }
                            data-lumi-focus-ring=""
                            className={cx(
                              'size-7 rounded-full border transition-transform',
                              active
                                ? 'scale-105 border-[var(--lumi-accent)] ring-2 ring-[var(--lumi-accent)]/30'
                                : 'border-[var(--lumi-border)] hover:scale-105',
                            )}
                            style={{ background: swatch.preview }}
                          />
                        )
                      })}
                    </div>
                  </div>
                </div>
              )}
            </Popover>

            {/* Open Original Link */}
            {safeArticleUrl && (
              <a
                href={safeArticleUrl}
                target="_blank"
                rel="noopener noreferrer"
                aria-label="打开原文"
                title="在新标签页打开原文"
                data-lumi-focus-ring=""
                className="inline-flex size-8 items-center justify-center rounded-[var(--lumi-radius-md)] text-[var(--lumi-text-secondary)] transition-colors hover:bg-[var(--lumi-surface-hover)] hover:text-[var(--lumi-text-primary)]"
              >
                <ExternalLink className="size-4" />
              </a>
            )}

            {/* Overflow Actions Menu */}
            <Menu
              trigger={({ triggerProps }) => (
                <IconButton
                  {...triggerProps}
                  icon={<MoreHorizontal className="size-4" />}
                  label="更多阅读操作"
                  title="更多操作"
                />
              )}
              items={[
                {
                  key: 'extract',
                  disabled: !safeArticleUrl,
                  content: (
                    <>
                      <FileText className="size-4 text-[var(--lumi-text-secondary)]" />
                      <span>{extractOnce ? '还原订阅源正文' : '抓取网页全文'}</span>
                    </>
                  ),
                },
                {
                  key: 'bookmark',
                  content: (
                    <>
                      <BookmarkPlus className="size-4 text-[var(--lumi-text-secondary)]" />
                      <span>存为书签</span>
                    </>
                  ),
                },
                {
                  key: 'clip',
                  disabled: !safeArticleUrl,
                  content: (
                    <>
                      <Scissors className="size-4 text-[var(--lumi-text-secondary)]" />
                      <span>保存网页剪藏</span>
                    </>
                  ),
                },
                {
                  key: 'copy-url',
                  disabled: !safeArticleUrl,
                  content: (
                    <>
                      <Copy className="size-4 text-[var(--lumi-text-secondary)]" />
                      <span>复制原文链接</span>
                    </>
                  ),
                },
              ]}
              onSelect={(key) => {
                if (key === 'extract') {
                  setExtractOnce((v) => !v)
                } else if (key === 'bookmark') {
                  void createBookmark({
                    rssItemRef: `rss:${detail.entryRef}`,
                    url: safeArticleUrl ?? undefined,
                    title: detail.title,
                    note: '',
                  })
                    .then(() => {
                      void queryClient.invalidateQueries({ queryKey: ['bookmarks'] })
                      showToast('已存入书签')
                    })
                    .catch((err: unknown) => {
                      showToast(err instanceof Error ? err.message : '保存书签失败')
                    })
                } else if (key === 'clip' && safeArticleUrl) {
                  showToast('正在抓取并保存网页剪藏…')
                  void createClipFromUrl(safeArticleUrl)
                    .then(() => {
                      void queryClient.invalidateQueries({ queryKey: queryKeys.clips })
                      showToast('已保存网页剪藏')
                    })
                    .catch((err: unknown) => {
                      showToast(err instanceof Error ? err.message : '剪藏失败')
                    })
                } else if (key === 'copy-url' && safeArticleUrl) {
                  void navigator.clipboard
                    ?.writeText(safeArticleUrl)
                    .then(() => showToast('链接已复制'))
                    .catch(() => showToast('复制失败'))
                }
              }}
            />
          </div>
        )}
      </header>

      {/* Subtle Toast Pill */}
      {actionToast && (
        <div
          role="status"
          aria-live="polite"
          className="pointer-events-none absolute top-15 right-4 z-30 rounded-full border border-[var(--lumi-border)] bg-[var(--lumi-surface-elevated)] px-3 py-1.5 text-xs font-medium text-[var(--lumi-text-primary)] shadow-[var(--lumi-shadow-popover)]"
        >
          {actionToast}
        </div>
      )}

      {/* Scrollable Article Canvas */}
      <div
        ref={scrollContainerRef}
        onScroll={handleScroll}
        className="min-h-0 flex-1 overflow-y-auto"
      >
        {detailQuery.isLoading ? (
          <div className="mx-auto max-w-[var(--lumi-reader-content-width)] space-y-4 px-[var(--lumi-reader-page-margin)] py-10">
            <Skeleton className="h-4 w-40" />
            <Skeleton className="h-8 w-5/6" />
            <Skeleton className="h-8 w-2/3" />
            <div className="space-y-3 pt-6">
              <Skeleton className="h-4 w-full" />
              <Skeleton className="h-4 w-full" />
              <Skeleton className="h-4 w-4/5" />
            </div>
          </div>
        ) : detailQuery.isError || !detail ? (
          <div className="py-16">
            <EmptyState
              icon={<BookOpen className="size-8" />}
              title="文章内容加载失败"
              description={
                detailQuery.error instanceof Error
                  ? detailQuery.error.message
                  : '无法读取该文章，请稍后重试。'
              }
              action={
                <Button
                  variant="secondary"
                  size="sm"
                  onClick={() => void detailQuery.refetch()}
                >
                  重试
                </Button>
              }
            />
          </div>
        ) : (
          <article className="mx-auto w-full max-w-[var(--lumi-reader-content-width)] px-[var(--lumi-reader-page-margin)] pt-8 pb-24">
            {/* Editorial Metadata Header */}
            <header className="mb-7 border-b border-[var(--lumi-separator)] pb-6">
              <div className="mb-3 flex flex-wrap items-center gap-2 text-xs text-[var(--lumi-text-secondary)]">
                <SourceGlyph name={resolveSourceName(detail.feedTitle)} size="md" />
                <span className="font-semibold text-[var(--lumi-text-primary)]">
                  {resolveSourceName(detail.feedTitle)}
                </span>
                {detail.author && (
                  <>
                    <span aria-hidden="true" className="text-[var(--lumi-text-tertiary)]">
                      ·
                    </span>
                    <span className="truncate max-w-52">{detail.author}</span>
                  </>
                )}
                <span aria-hidden="true" className="text-[var(--lumi-text-tertiary)]">
                  ·
                </span>
                <time className="font-mono tabular-nums text-[var(--lumi-text-tertiary)]">
                  {formatPublishedAt(detail.publishedAt)}
                </time>
                {settings.readerShowReadingTime && plainBodyText && (
                  <>
                    <span aria-hidden="true" className="text-[var(--lumi-text-tertiary)]">
                      ·
                    </span>
                    <span className="text-[var(--lumi-text-tertiary)]">
                      {formatReadingTime(plainBodyText)}
                    </span>
                  </>
                )}
                {extractOnce && !detail.extractionFailed && (
                  <span className="rounded-full bg-[var(--lumi-accent-soft)] px-2 py-0.5 text-[11px] font-medium text-[var(--lumi-accent-text)]">
                    已提取全文
                  </span>
                )}
              </div>

              <h1 className="text-2xl leading-[1.35] font-bold tracking-tight text-[var(--lumi-reader-text,var(--lumi-text-primary))] sm:text-[28px]">
                {detail.title || '（无标题）'}
              </h1>

              {viewMode !== 'original' && translatedTitle && (
                <p className="mt-2 text-lg leading-snug font-medium text-[var(--lumi-text-secondary)]">
                  {translatedTitle}
                </p>
              )}
            </header>

            {/* Quiet On-Demand AI Summary Card */}
            {showSummaryCard && (
              <section
                aria-label="AI 摘要"
                className="mb-7 rounded-[var(--lumi-radius-xl)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-4 text-[var(--lumi-text-primary)]"
              >
                <div className="mb-2 flex items-center justify-between gap-2">
                  <div className="flex items-center gap-1.5 text-xs font-semibold text-[var(--lumi-accent-text)]">
                    <Sparkles className="size-3.5" />
                    <span>AI 导读摘要</span>
                  </div>
                  <div className="flex items-center gap-1">
                    {cachedSummaryText && !summaryGenerating && (
                      <button
                        type="button"
                        onClick={() => void runGenerateSummary()}
                        className="rounded px-1.5 py-0.5 text-[11px] text-[var(--lumi-text-tertiary)] hover:bg-[var(--lumi-surface-hover)] hover:text-[var(--lumi-text-primary)]"
                      >
                        重新生成
                      </button>
                    )}
                    <button
                      type="button"
                      aria-label="收起摘要"
                      onClick={() => setSummaryOpen(false)}
                      className="rounded p-1 text-[var(--lumi-text-tertiary)] hover:bg-[var(--lumi-surface-hover)]"
                    >
                      <X className="size-3.5" />
                    </button>
                  </div>
                </div>

                {summaryGenerating ? (
                  <div className="space-y-2 py-1">
                    <Skeleton className="h-3.5 w-full" />
                    <Skeleton className="h-3.5 w-5/6" />
                  </div>
                ) : summaryError ? (
                  <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-[var(--lumi-danger)]">
                    <span>{summaryError}</span>
                    <div className="flex items-center gap-1.5">
                      <Button
                        variant="secondary"
                        size="sm"
                        onClick={() => void runGenerateSummary()}
                      >
                        重试
                      </Button>
                      <Button
                        variant="ghost"
                        size="sm"
                        onClick={() => openSettings('ai')}
                      >
                        配置 AI
                      </Button>
                    </div>
                  </div>
                ) : cachedSummaryText ? (
                  <p className="text-sm leading-relaxed whitespace-pre-line text-[var(--lumi-text-secondary)]">
                    {cachedSummaryText}
                  </p>
                ) : null}
              </section>
            )}

            {/* Translation Progress / Error Notice */}
            {viewMode !== 'original' && (translating || translationError) && (
              <div className="mb-5 flex flex-wrap items-center justify-between gap-2 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3.5 py-2 text-xs text-[var(--lumi-text-secondary)]">
                {translating ? (
                  <span>正在逐段生成译文…</span>
                ) : (
                  <>
                    <span className="text-[var(--lumi-danger)]">{translationError}</span>
                    <div className="flex items-center gap-1.5">
                      <Button
                        variant="secondary"
                        size="sm"
                        onClick={() => setTranslationRetryNonce((n) => n + 1)}
                      >
                        重试
                      </Button>
                      <Button
                        variant="ghost"
                        size="sm"
                        onClick={() => openSettings('translation')}
                      >
                        翻译设置
                      </Button>
                    </div>
                  </>
                )}
              </div>
            )}

            {/* Playable Podcast / Video Enclosure */}
            {playableEnclosure && (
              <EnclosureMediaCard
                entryRef={detail.entryRef}
                href={playableEnclosure.href}
                mimeType={playableEnclosure.type}
              />
            )}

            {/* Sanitized Article HTML Body */}
            {effectiveOutput.html ? (
              <div
                ref={contentRef}
                onClick={handleContentClick}
                className="article-content"
                dangerouslySetInnerHTML={{ __html: effectiveOutput.html }}
              />
            ) : (
              <p className="py-8 text-sm text-[var(--lumi-text-tertiary)]">
                该条目未包含正文内容，您可以点击右上角「打开原文」或尝试「抓取网页全文」。
              </p>
            )}
          </article>
        )}
      </div>

      {/* Image Lightbox Modal */}
      <Dialog
        open={lightboxSrc !== null}
        onClose={() => setLightboxSrc(null)}
        title="查看原图"
        hideTitle
        panelClassName="max-w-5xl bg-black/90 border-white/15 p-2"
      >
        {lightboxSrc && (
          <div className="relative flex max-h-[80dvh] items-center justify-center">
            <img
              src={lightboxSrc}
              alt=""
              referrerPolicy="no-referrer"
              className="max-h-[78dvh] max-w-full rounded-[var(--lumi-radius-md)] object-contain"
            />
            <button
              type="button"
              aria-label="关闭大图预览"
              onClick={() => setLightboxSrc(null)}
              className="absolute top-2 right-2 flex size-8 items-center justify-center rounded-full bg-black/60 text-white hover:bg-black/80"
            >
              <X className="size-4" />
            </button>
          </div>
        )}
      </Dialog>
    </main>
  )
}

function EnclosureMediaCard({
  entryRef,
  href,
  mimeType,
}: {
  entryRef: string
  href: string
  mimeType: string
}) {
  const isVideo =
    mimeType.toLowerCase().startsWith('video/') ||
    /\.(mp4|m4v|webm)(\?|$)/i.test(href)

  return (
    <div className="mb-7 overflow-hidden rounded-[var(--lumi-radius-xl)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-3">
      {isVideo ? (
        <video
          src={href}
          controls
          preload="metadata"
          onLoadedMetadata={(e) => {
            const saved = readEnclosurePositions()[entryRef]
            if (saved && saved > 2 && saved < e.currentTarget.duration - 2) {
              e.currentTarget.currentTime = saved
            }
          }}
          onTimeUpdate={(e) => {
            recordEnclosurePosition(entryRef, e.currentTarget.currentTime)
          }}
          className="max-h-96 w-full rounded-[var(--lumi-radius-md)] bg-black"
        />
      ) : (
        <audio
          src={href}
          controls
          preload="metadata"
          onLoadedMetadata={(e) => {
            const saved = readEnclosurePositions()[entryRef]
            if (saved && saved > 2 && saved < e.currentTarget.duration - 2) {
              e.currentTarget.currentTime = saved
            }
          }}
          onTimeUpdate={(e) => {
            recordEnclosurePosition(entryRef, e.currentTarget.currentTime)
          }}
          className="w-full"
        />
      )}
    </div>
  )
}
