/** Folo-inspired Global Command Search Modal (`⌘K` / `Ctrl+K`).
 *
 * Queries the rebuilt FTS5 `trigram` unified search endpoint (`/api/v1/search`)
 * across RSS entries and Library items (bookmarks & clips).
 */

import { useEffect, useMemo, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import {
  Bookmark,
  RefreshCw,
  Rss,
  Scissors,
  Search,
  Star,
  X,
} from 'lucide-react'
import {
  extractLibraryUuid,
  getSearchStatus,
  rebuildSearchIndex,
} from '../api/client'
import { useSearchQuery } from '../api/queries'
import { formatListTime } from '../lib/date-format'
import { HighlightText, splitTerms } from '../lib/highlight-text'
import { SourceGlyph, resolveSourceName } from '../lib/source-meta'
import { useAppSettings } from '../store/app-settings'
import { useReaderUi } from '../store/reader-ui'
import { Button } from './ui/Button'
import { cx } from './ui/cx'
import { Dialog } from './ui/Dialog'
import { EmptyState } from './ui/EmptyState'

export default function SearchDialog({
  open,
  onClose,
}: {
  open: boolean
  onClose: () => void
}) {
  const selectSection = useReaderUi((s) => s.selectSection)
  const selectEntry = useReaderUi((s) => s.selectEntry)
  const selectBookmark = useReaderUi((s) => s.selectBookmark)
  const selectClip = useReaderUi((s) => s.selectClip)
  const highlightEnabled = useAppSettings((s) => s.settings.searchHighlightMatches)

  const [rawInput, setRawInput] = useState('')
  const [debouncedQuery, setDebouncedQuery] = useState('')
  const [filterMode, setFilterMode] = useState<'all' | 'unread' | 'starred'>('all')
  const [rebuilding, setRebuilding] = useState(false)

  useEffect(() => {
    const timer = window.setTimeout(() => {
      setDebouncedQuery(rawInput.trim())
    }, 180)
    return () => window.clearTimeout(timer)
  }, [rawInput])

  const statusQuery = useQuery({
    queryKey: ['search-status'],
    queryFn: ({ signal }) => getSearchStatus(signal),
    enabled: open,
    staleTime: 30_000,
  })

  const searchQuery = useSearchQuery(
    {
      q: debouncedQuery,
      state: filterMode === 'unread' ? 'unread' : null,
      favorite: filterMode === 'starred' ? true : undefined,
    },
    open,
  )

  const terms = useMemo(() => splitTerms(debouncedQuery), [debouncedQuery])
  const entryHits = searchQuery.data?.items ?? []
  const libraryHits = searchQuery.data?.library ?? []

  const handleRebuild = async () => {
    setRebuilding(true)
    try {
      await rebuildSearchIndex()
      await statusQuery.refetch()
      if (debouncedQuery) {
        await searchQuery.refetch()
      }
    } finally {
      setRebuilding(false)
    }
  }

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title="全局搜索"
      hideTitle
      panelClassName="max-w-2xl p-0 overflow-hidden"
    >
      <div className="flex max-h-[78dvh] flex-col">
        {/* Command Input Bar */}
        <div className="flex items-center gap-2.5 border-b border-[var(--lumi-border)] px-4 py-3">
          <Search className="size-4 shrink-0 text-[var(--lumi-text-tertiary)]" />
          <input
            type="search"
            value={rawInput}
            onChange={(e) => setRawInput(e.target.value)}
            placeholder="搜索订阅文章、书签、网页剪藏（支持中英文子串）…"
            aria-label="全局搜索关键词"
            className="min-w-0 flex-1 bg-transparent text-sm text-[var(--lumi-text-primary)] placeholder:text-[var(--lumi-text-tertiary)] focus:outline-none"
          />
          {rawInput && (
            <button
              type="button"
              aria-label="清空搜索词"
              onClick={() => setRawInput('')}
              className="rounded p-1 text-[var(--lumi-text-tertiary)] hover:bg-[var(--lumi-surface-hover)]"
            >
              <X className="size-3.5" />
            </button>
          )}
        </div>

        {/* Filter Chips & Index Footer Meta */}
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--lumi-separator)] bg-[var(--lumi-surface)] px-4 py-2 text-xs">
          <div className="flex items-center gap-1">
            {(
              [
                { id: 'all', label: '全部范围' },
                { id: 'unread', label: '仅未读' },
                { id: 'starred', label: '已收藏' },
              ] as const
            ).map((chip) => (
              <button
                key={chip.id}
                type="button"
                onClick={() => setFilterMode(chip.id)}
                data-lumi-focus-ring=""
                className={cx(
                  'rounded-full px-2.5 py-1 font-medium transition-colors',
                  filterMode === chip.id
                    ? 'bg-[var(--lumi-accent-soft)] text-[var(--lumi-accent-text)]'
                    : 'text-[var(--lumi-text-secondary)] hover:bg-[var(--lumi-surface-hover)]',
                )}
              >
                {chip.label}
              </button>
            ))}
          </div>

          <div className="flex items-center gap-2 text-[11px] text-[var(--lumi-text-tertiary)]">
            {statusQuery.data && (
              <span className="font-mono tabular-nums">
                已索引 {statusQuery.data.entryCount} 篇
              </span>
            )}
            <Button
              variant="ghost"
              size="sm"
              loading={rebuilding}
              onClick={() => void handleRebuild()}
              className="h-7 px-2 text-[11px]"
            >
              <RefreshCw className="size-3" />
              同步索引
            </Button>
          </div>
        </div>

        {/* Results Stream */}
        <div className="min-h-0 flex-1 overflow-y-auto p-2">
          {!debouncedQuery ? (
            <div className="py-12 text-center text-xs text-[var(--lumi-text-tertiary)]">
              输入关键词即可实时检索标题、正文与个人资料库
            </div>
          ) : searchQuery.isLoading ? (
            <div className="py-12 text-center text-xs text-[var(--lumi-text-tertiary)]">
              正在检索…
            </div>
          ) : searchQuery.isError ? (
            <EmptyState
              title="搜索请求失败"
              description={
                searchQuery.error instanceof Error
                  ? searchQuery.error.message
                  : '请稍后重试。'
              }
            />
          ) : entryHits.length === 0 && libraryHits.length === 0 ? (
            <EmptyState
              icon={<Search className="size-6" />}
              title="未找到匹配内容"
              description="尝试换用更简短的关键词，或点击右上角「同步索引」拉取最新文章。"
            />
          ) : (
            <div className="space-y-4 p-1">
              {entryHits.length > 0 && (
                <div>
                  <div className="mb-1 flex items-center justify-between px-2.5 text-[11px] font-semibold text-[var(--lumi-text-tertiary)]">
                    <span className="flex items-center gap-1.5">
                      <Rss className="size-3" />
                      订阅文章 ({entryHits.length})
                    </span>
                    {searchQuery.data && (
                      <span className="font-mono">{searchQuery.data.elapsedMs}ms</span>
                    )}
                  </div>
                  <div className="space-y-0.5">
                    {entryHits.map((hit) => (
                      <button
                        key={hit.entryRef}
                        type="button"
                        onClick={() => {
                          selectSection('home')
                          selectEntry(hit.entryRef)
                          onClose()
                        }}
                        data-lumi-focus-ring=""
                        className="flex w-full flex-col gap-1 rounded-[var(--lumi-radius-lg)] px-3 py-2.5 text-left transition-colors hover:bg-[var(--lumi-surface-hover)]"
                      >
                        <div className="flex items-center gap-1.5 text-xs text-[var(--lumi-text-tertiary)]">
                          <SourceGlyph name={resolveSourceName(hit.feedTitle)} />
                          <span className="truncate font-medium text-[var(--lumi-text-secondary)]">
                            {resolveSourceName(hit.feedTitle)}
                          </span>
                          <span>·</span>
                          <span className="font-mono text-[11px] tabular-nums">
                            {formatListTime(hit.publishedAt, 'relative')}
                          </span>
                          {hit.starred && (
                            <Star className="size-3 fill-amber-400 text-amber-500" />
                          )}
                        </div>
                        <div className="line-clamp-1 text-sm font-semibold text-[var(--lumi-text-primary)]">
                          <HighlightText
                            text={hit.title || '（无标题）'}
                            terms={terms}
                            enabled={highlightEnabled}
                            markClassName="rounded bg-[var(--lumi-accent-soft)] px-0.5 text-[var(--lumi-accent-text)]"
                          />
                        </div>
                        {hit.snippet && (
                          <p className="line-clamp-2 text-xs text-[var(--lumi-text-secondary)]">
                            <HighlightText
                              text={hit.snippet}
                              terms={terms}
                              enabled={highlightEnabled}
                              markClassName="rounded bg-[var(--lumi-accent-soft)] px-0.5 text-[var(--lumi-accent-text)]"
                            />
                          </p>
                        )}
                      </button>
                    ))}
                  </div>
                </div>
              )}

              {libraryHits.length > 0 && (
                <div>
                  <div className="mb-1 px-2.5 text-[11px] font-semibold text-[var(--lumi-text-tertiary)]">
                    资料库 ({libraryHits.length})
                  </div>
                  <div className="space-y-0.5">
                    {libraryHits.map((item) => {
                      const isClip = item.kind === 'clip'
                      const uuid = extractLibraryUuid(item.ref)
                      return (
                        <button
                          key={item.ref}
                          type="button"
                          onClick={() => {
                            if (isClip) {
                              selectSection('clips')
                              selectClip(uuid)
                            } else {
                              selectSection('bookmarks')
                              selectBookmark(uuid)
                            }
                            onClose()
                          }}
                          data-lumi-focus-ring=""
                          className="flex w-full flex-col gap-1 rounded-[var(--lumi-radius-lg)] px-3 py-2.5 text-left transition-colors hover:bg-[var(--lumi-surface-hover)]"
                        >
                          <div className="flex items-center gap-1.5 text-xs text-[var(--lumi-text-tertiary)]">
                            {isClip ? (
                              <Scissors className="size-3 text-[var(--lumi-accent)]" />
                            ) : (
                              <Bookmark className="size-3 text-[var(--lumi-accent)]" />
                            )}
                            <span>{isClip ? '网页剪藏' : '书签'}</span>
                          </div>
                          <div className="line-clamp-1 text-sm font-semibold text-[var(--lumi-text-primary)]">
                            <HighlightText
                              text={item.title}
                              terms={terms}
                              enabled={highlightEnabled}
                              markClassName="rounded bg-[var(--lumi-accent-soft)] px-0.5 text-[var(--lumi-accent-text)]"
                            />
                          </div>
                          {item.snippet && (
                            <p className="line-clamp-2 text-xs text-[var(--lumi-text-secondary)]">
                              <HighlightText
                                text={item.snippet}
                                terms={terms}
                                enabled={highlightEnabled}
                                markClassName="rounded bg-[var(--lumi-accent-soft)] px-0.5 text-[var(--lumi-accent-text)]"
                              />
                            </p>
                          )}
                        </button>
                      )
                    })}
                  </div>
                </div>
              )}
            </div>
          )}
        </div>
      </div>
    </Dialog>
  )
}
