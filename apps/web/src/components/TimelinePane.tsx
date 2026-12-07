/** Folo-inspired Article Timeline & Read-Later List (Pane 2).
 *
 * Single DOM mount per entry (`data-entry-ref`), full-row click target,
 * hover quick actions, batch mark-read, and zero N+1 queries.
 */

import { useEffect, useMemo, useRef } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import {
  ArrowUpDown,
  CheckCheck,
  Circle,
  CircleCheck,
  Clock,
  Inbox,
  Menu as MenuIcon,
  PanelLeft,
  Plus,
  RefreshCw,
  Search,
  Settings,
  Star,
} from 'lucide-react'
import {
  useBatchMarkReadMutation,
  useCategoriesQuery,
  useEntriesInfiniteQuery,
  useEntryStateMutation,
  useFeedsQuery,
  useReadLaterListQuery,
  useReadLaterRefsQuery,
  useToggleReadLaterMutation,
} from '../api/queries'
import type { EntryListItem, ReadLaterItemView } from '../api/types'
import { formatListTime } from '../lib/date-format'
import { groupEntriesByDate } from '../lib/entry-groups'
import { pushNavHistory } from '../lib/nav-history'
import { SourceGlyph, resolveSourceName } from '../lib/source-meta'
import { useAppSettings } from '../store/app-settings'
import { useReaderUi } from '../store/reader-ui'
import { Button } from './ui/Button'
import { cx } from './ui/cx'
import { EmptyState } from './ui/EmptyState'
import { IconButton } from './ui/IconButton'
import { Skeleton } from './ui/Skeleton'

export interface TimelinePaneProps {
  isMobile: boolean
}

export function TimelinePane({ isMobile }: TimelinePaneProps) {
  const queryClient = useQueryClient()
  const section = useReaderUi((s) => s.section)
  const scope = useReaderUi((s) => s.scope)
  const view = useReaderUi((s) => s.view)
  const selectedEntryRef = useReaderUi((s) => s.selectedEntryRef)
  const selectEntry = useReaderUi((s) => s.selectEntry)
  const selectView = useReaderUi((s) => s.selectView)
  const setMobileSidebarOpen = useReaderUi((s) => s.setMobileSidebarOpen)
  const openSearch = useReaderUi((s) => s.openSearch)
  const openAddSource = useReaderUi((s) => s.openAddSource)
  const openSettings = useReaderUi((s) => s.openSettings)

  const settings = useAppSettings((s) => s.settings)
  const updateSettings = useAppSettings((s) => s.updateSettings)

  const feedsQuery = useFeedsQuery()
  const categoriesQuery = useCategoriesQuery()
  const readLaterRefsQuery = useReadLaterRefsQuery()
  const readLaterSet = useMemo(
    () => new Set(readLaterRefsQuery.data?.refs ?? []),
    [readLaterRefsQuery.data?.refs],
  )

  const isReadLaterMode = section === 'read-later'
  const feedUrl = scope.kind === 'rss-feed' ? scope.feedUrl : null
  const categoryId = scope.kind === 'rss-category' ? scope.categoryId : null

  const entriesQuery = useEntriesInfiniteQuery({
    view,
    feedUrl,
    categoryId,
    enabled: !isReadLaterMode,
  })

  const readLaterQuery = useReadLaterListQuery(
    settings.readLaterSort,
    isReadLaterMode,
  )

  const stateMutation = useEntryStateMutation()
  const batchReadMutation = useBatchMarkReadMutation()
  const toggleReadLater = useToggleReadLaterMutation()

  const loadMoreRef = useRef<HTMLDivElement>(null)

  const rawEntries = useMemo<EntryListItem[]>(() => {
    if (isReadLaterMode) {
      const items =
        readLaterQuery.data?.pages.flatMap((p) => p.items) ?? []
      return items.map((r: ReadLaterItemView) => ({
        entryRef: r.entryRef,
        title: r.title,
        feedTitle: r.feedTitle,
        feedUrl: r.feedUrl ?? null,
        url: r.url ?? null,
        author: r.author ?? null,
        publishedAt: r.publishedAt ?? r.addedAt,
        snippet: r.snippet ?? null,
        read: r.read,
        starred: r.starred,
      }))
    }
    const items = entriesQuery.data?.pages.flatMap((p) => p.items) ?? []
    if (settings.timelineOrder === 'oldest') {
      return [...items].reverse()
    }
    return items
  }, [
    isReadLaterMode,
    readLaterQuery.data,
    entriesQuery.data,
    settings.timelineOrder,
  ])

  const unreadRefs = useMemo(
    () => rawEntries.filter((e) => !e.read).map((e) => e.entryRef),
    [rawEntries],
  )

  const activeQuery = isReadLaterMode ? readLaterQuery : entriesQuery

  // Infinite scroll IntersectionObserver
  useEffect(() => {
    const sentinel = loadMoreRef.current
    if (!sentinel || typeof IntersectionObserver === 'undefined') return
    if (!activeQuery.hasNextPage || activeQuery.isFetchingNextPage) return

    const observer = new IntersectionObserver(
      (entries) => {
        if (entries[0]?.isIntersecting && activeQuery.hasNextPage && !activeQuery.isFetchingNextPage) {
          void activeQuery.fetchNextPage()
        }
      },
      { rootMargin: '240px' },
    )
    observer.observe(sentinel)
    return () => observer.disconnect()
  }, [
    activeQuery.hasNextPage,
    activeQuery.isFetchingNextPage,
    activeQuery.fetchNextPage,
    activeQuery,
  ])

  const scopeTitle = useMemo(() => {
    if (isReadLaterMode) return '稍后读'
    if (scope.kind === 'rss-feed') {
      const match = feedsQuery.data?.find((f) => f.feedUrl === scope.feedUrl)
      return resolveSourceName(match?.title ?? scope.feedUrl)
    }
    if (scope.kind === 'rss-category') {
      const match = categoriesQuery.data?.find((c) => c.id === scope.categoryId)
      return match?.label ?? '分类'
    }
    if (view === 'unread') return '未读'
    if (view === 'starred') return '收藏'
    return '全部'
  }, [isReadLaterMode, scope, view, feedsQuery.data, categoriesQuery.data])

  const handleRefresh = () => {
    if (isReadLaterMode) {
      void queryClient.invalidateQueries({ queryKey: ['read-later-list'] })
      void queryClient.invalidateQueries({ queryKey: ['read-later-refs'] })
    } else {
      void queryClient.invalidateQueries({ queryKey: ['entries'] })
      void queryClient.invalidateQueries({ queryKey: ['feeds'] })
    }
  }

  const handleMarkAllRead = () => {
    if (unreadRefs.length === 0 || batchReadMutation.isPending) return
    batchReadMutation.mutate({ entryRefs: unreadRefs, read: true })
  }

  const groupedSections = useMemo(() => {
    if (!settings.groupByDate || isReadLaterMode) return null
    return groupEntriesByDate(rawEntries)
  }, [rawEntries, settings.groupByDate, isReadLaterMode])

  const densityPadding =
    settings.listDensity === 'compact'
      ? 'px-3 py-2'
      : settings.listDensity === 'comfortable'
        ? 'px-3.5 py-3.5'
        : 'px-3.5 py-2.5'

  return (
    <section
      aria-label="文章列表"
      className="flex h-full w-full flex-col bg-[var(--lumi-surface)] text-[var(--lumi-text-primary)]"
    >
      {/* Sticky Translucent Folo Header */}
      <header className="lumi-glass sticky top-0 z-10 flex h-13 shrink-0 items-center justify-between gap-2 border-b border-[var(--lumi-border)] px-3 pt-[var(--safe-top)]">
        <div className="flex min-w-0 items-center gap-1.5">
          {isMobile ? (
            <IconButton
              icon={<MenuIcon className="size-4" />}
              label="打开导航"
              touch
              onClick={() => setMobileSidebarOpen(true)}
            />
          ) : (
            settings.sidebarCollapsed && (
              <IconButton
                icon={<PanelLeft className="size-4" />}
                label="展开侧栏"
                title="展开侧栏"
                onClick={() => updateSettings({ sidebarCollapsed: false })}
              />
            )
          )}
          <h1 className="truncate text-[15px] font-semibold tracking-tight">
            {scopeTitle}
          </h1>
          {unreadRefs.length > 0 && !isReadLaterMode && (
            <span className="rounded-full bg-[var(--lumi-accent-soft)] px-1.5 py-0.5 font-mono text-[11px] font-medium tabular-nums text-[var(--lumi-accent-text)]">
              {unreadRefs.length}
            </span>
          )}
        </div>

        <div className="flex shrink-0 items-center gap-0.5">
          {!isReadLaterMode && (scope.kind !== 'all' || view !== 'starred') && (
            <button
              type="button"
              onClick={() => selectView(view === 'unread' ? 'all' : 'unread')}
              data-lumi-focus-ring=""
              aria-pressed={view === 'unread'}
              title={view === 'unread' ? '切换为显示全部' : '仅看未读'}
              className={cx(
                'mr-0.5 rounded-[var(--lumi-radius-full)] px-2 py-1 text-xs font-medium transition-colors',
                view === 'unread'
                  ? 'bg-[var(--lumi-accent-soft)] text-[var(--lumi-accent-text)]'
                  : 'text-[var(--lumi-text-secondary)] hover:bg-[var(--lumi-surface-hover)] hover:text-[var(--lumi-text-primary)]',
              )}
            >
              未读
            </button>
          )}

          {isReadLaterMode && (
            <IconButton
              icon={<ArrowUpDown className="size-4" />}
              label={settings.readLaterSort === 'newest' ? '按最早加入排序' : '按最新加入排序'}
              title={settings.readLaterSort === 'newest' ? '当前：最新在前' : '当前：最早在前'}
              onClick={() =>
                updateSettings({
                  readLaterSort: settings.readLaterSort === 'newest' ? 'oldest' : 'newest',
                })
              }
            />
          )}

          {!isReadLaterMode && (
            <IconButton
              icon={<CheckCheck className="size-4" />}
              label="全部标为已读"
              title="将当前列表未读文章标为已读"
              disabled={unreadRefs.length === 0 || batchReadMutation.isPending}
              onClick={handleMarkAllRead}
            />
          )}

          <IconButton
            icon={
              <RefreshCw
                className={cx('size-4', activeQuery.isFetching && 'animate-spin')}
              />
            }
            label="刷新列表"
            title="刷新"
            onClick={handleRefresh}
          />

          {isMobile && (
            <>
              <IconButton
                icon={<Search className="size-4" />}
                label="搜索"
                touch
                onClick={openSearch}
              />
              <IconButton
                icon={<Settings className="size-4" />}
                label="打开设置"
                touch
                onClick={() => openSettings()}
              />
            </>
          )}
        </div>
      </header>

      {/* Scrollable Timeline List */}
      <div className="min-h-0 flex-1 overflow-y-auto px-2 py-2">
        {activeQuery.isLoading ? (
          <div className="space-y-2 p-2" aria-label="正在加载文章列表">
            {Array.from({ length: 6 }).map((_, idx) => (
              <div key={idx} className="space-y-2 rounded-[var(--lumi-radius-lg)] p-3">
                <Skeleton className="h-3 w-1/3" />
                <Skeleton className="h-4 w-5/6" />
                <Skeleton className="h-3 w-2/3" />
              </div>
            ))}
          </div>
        ) : activeQuery.isError ? (
          <div className="p-4">
            <EmptyState
              icon={<Inbox className="size-6" />}
              title="无法加载文章列表"
              description={
                activeQuery.error instanceof Error
                  ? activeQuery.error.message
                  : '请检查 FreshRSS 连接配置或稍后重试。'
              }
              action={
                <div className="flex items-center gap-2">
                  <Button variant="secondary" size="sm" onClick={handleRefresh}>
                    重试
                  </Button>
                  <Button variant="ghost" size="sm" onClick={openAddSource}>
                    <Plus className="size-4" />
                    添加来源
                  </Button>
                </div>
              }
            />
          </div>
        ) : rawEntries.length === 0 ? (
          <div className="p-4">
            <EmptyState
              icon={isReadLaterMode ? <Clock className="size-6" /> : <Inbox className="size-6" />}
              title={
                isReadLaterMode
                  ? '稍后读队列为空'
                  : view === 'unread'
                    ? '太棒了，已读完所有未读内容'
                    : view === 'starred'
                      ? '还没有收藏的文章'
                      : '暂无文章'
              }
              description={
                isReadLaterMode
                  ? '在文章列表或阅读器中点击时钟图标，即可将好文收入稍后读。'
                  : view === 'unread'
                    ? '可以切换到「全部」回顾往期内容，或订阅新的信息源。'
                    : '添加 RSS / Atom 地址或 RSSHub 路由开始阅读。'
              }
              action={
                !isReadLaterMode && view === 'all' ? (
                  <Button variant="primary" size="sm" onClick={openAddSource}>
                    <Plus className="size-4" />
                    添加来源
                  </Button>
                ) : undefined
              }
            />
          </div>
        ) : groupedSections ? (
          <div className="space-y-4">
            {groupedSections.map((group, groupIdx) => (
              <div key={`${group.label}-${groupIdx}`}>
                <div className="sticky top-0 z-[1] bg-[var(--lumi-surface)]/92 px-3 py-1 text-[11px] font-semibold text-[var(--lumi-text-tertiary)] backdrop-blur-xs">
                  {group.label}
                </div>
                <div className="space-y-0.5">
                  {group.items.map((item) => (
                    <TimelineEntryRow
                      key={item.entryRef}
                      item={item}
                      selected={selectedEntryRef === item.entryRef}
                      queued={readLaterSet.has(item.entryRef)}
                      dimRead={settings.dimRead}
                      showSnippet={settings.listShowSnippet}
                      showCover={settings.listShowCover}
                      timeFormat={settings.listTimeFormat}
                      densityPadding={densityPadding}
                      onSelect={() => {
                        selectEntry(item.entryRef)
                        pushNavHistory()
                      }}
                      onToggleRead={() =>
                        stateMutation.mutate({
                          entryRef: item.entryRef,
                          read: !item.read,
                        })
                      }
                      onToggleStar={() =>
                        stateMutation.mutate({
                          entryRef: item.entryRef,
                          starred: !item.starred,
                        })
                      }
                      onToggleReadLater={() =>
                        toggleReadLater.mutate({
                          entryRef: item.entryRef,
                          nextQueued: !readLaterSet.has(item.entryRef),
                          metadata: {
                            title: item.title,
                            feedTitle: item.feedTitle,
                            feedUrl: item.feedUrl,
                            url: item.url,
                            author: item.author,
                            publishedAt: item.publishedAt,
                            snippet: item.snippet,
                          },
                        })
                      }
                    />
                  ))}
                </div>
              </div>
            ))}
          </div>
        ) : (
          <div className="space-y-0.5">
            {rawEntries.map((item) => (
              <TimelineEntryRow
                key={item.entryRef}
                item={item}
                selected={selectedEntryRef === item.entryRef}
                queued={readLaterSet.has(item.entryRef)}
                dimRead={settings.dimRead}
                showSnippet={settings.listShowSnippet}
                showCover={settings.listShowCover}
                timeFormat={settings.listTimeFormat}
                densityPadding={densityPadding}
                onSelect={() => {
                  selectEntry(item.entryRef)
                  pushNavHistory()
                }}
                onToggleRead={() =>
                  stateMutation.mutate({
                    entryRef: item.entryRef,
                    read: !item.read,
                  })
                }
                onToggleStar={() =>
                  stateMutation.mutate({
                    entryRef: item.entryRef,
                    starred: !item.starred,
                  })
                }
                onToggleReadLater={() =>
                  toggleReadLater.mutate({
                    entryRef: item.entryRef,
                    nextQueued: !readLaterSet.has(item.entryRef),
                    metadata: {
                      title: item.title,
                      feedTitle: item.feedTitle,
                      feedUrl: item.feedUrl,
                      url: item.url,
                      author: item.author,
                      publishedAt: item.publishedAt,
                      snippet: item.snippet,
                    },
                  })
                }
              />
            ))}
          </div>
        )}

        {/* Pagination Sentinel */}
        <div ref={loadMoreRef} className="py-3 text-center">
          {activeQuery.isFetchingNextPage ? (
            <span className="text-xs text-[var(--lumi-text-tertiary)]">正在加载更多…</span>
          ) : activeQuery.hasNextPage ? (
            <button
              type="button"
              onClick={() => void activeQuery.fetchNextPage()}
              data-lumi-focus-ring=""
              className="rounded-[var(--lumi-radius-md)] px-3 py-1.5 text-xs text-[var(--lumi-text-secondary)] hover:bg-[var(--lumi-surface-hover)]"
            >
              加载更多
            </button>
          ) : null}
        </div>
      </div>
    </section>
  )
}

interface TimelineEntryRowProps {
  item: EntryListItem
  selected: boolean
  queued: boolean
  dimRead: boolean
  showSnippet: boolean
  showCover: boolean
  timeFormat: 'relative' | 'absolute'
  densityPadding: string
  onSelect: () => void
  onToggleRead: () => void
  onToggleStar: () => void
  onToggleReadLater: () => void
}

function TimelineEntryRow({
  item,
  selected,
  queued,
  dimRead,
  showSnippet,
  showCover,
  timeFormat,
  densityPadding,
  onSelect,
  onToggleRead,
  onToggleStar,
  onToggleReadLater,
}: TimelineEntryRowProps) {
  const sourceName = resolveSourceName(item.feedTitle)
  const timeText = formatListTime(item.publishedAt, timeFormat)
  const isDimmed = item.read && dimRead && !selected

  return (
    <div
      data-entry-ref={item.entryRef}
      className={cx(
        'lumi-row-cv group/row relative rounded-[var(--lumi-radius-lg)] transition-colors duration-[var(--lumi-motion-fast)]',
        selected
          ? 'bg-[var(--lumi-surface-selected)]'
          : 'hover:bg-[var(--lumi-surface-hover)]',
      )}
    >
      <button
        type="button"
        onClick={onSelect}
        data-lumi-focus-ring=""
        aria-current={selected ? 'true' : undefined}
        className={cx(
          'flex w-full items-start gap-3 rounded-[var(--lumi-radius-lg)] text-left',
          densityPadding,
        )}
      >
        <div className="min-w-0 flex-1">
          {/* Source & Time Meta Row */}
          <div className="mb-1 flex items-center gap-1.5 text-xs text-[var(--lumi-text-tertiary)]">
            {!item.read && (
              <span
                aria-label="未读"
                className="size-1.75 shrink-0 rounded-full bg-[var(--lumi-accent)]"
              />
            )}
            <SourceGlyph name={sourceName} />
            <span className="truncate font-medium text-[var(--lumi-text-secondary)]">
              {sourceName}
            </span>
            <span aria-hidden="true">·</span>
            <span className="shrink-0 font-mono text-[11px] tabular-nums">
              {timeText}
            </span>
            {item.starred && (
              <Star
                aria-label="已收藏"
                className="ml-0.5 size-3 shrink-0 fill-amber-400 text-amber-500"
              />
            )}
            {queued && (
              <Clock
                aria-label="在稍后读中"
                className="ml-0.5 size-3 shrink-0 text-[var(--lumi-accent)]"
              />
            )}
          </div>

          {/* 2-line Natural Wrap Title */}
          <div
            className={cx(
              'line-clamp-2 text-[14px] leading-snug',
              item.read ? 'font-normal' : 'font-semibold',
              isDimmed
                ? 'text-[var(--lumi-text-secondary)]'
                : 'text-[var(--lumi-text-primary)]',
            )}
          >
            {item.title || '（无标题）'}
          </div>

          {/* Optional Clean Snippet */}
          {showSnippet && item.snippet && (
            <p
              className={cx(
                'mt-1 line-clamp-2 text-xs leading-relaxed',
                isDimmed
                  ? 'text-[var(--lumi-text-tertiary)]/80'
                  : 'text-[var(--lumi-text-tertiary)]',
              )}
            >
              {item.snippet}
            </p>
          )}
        </div>

        {/* Optional 64×64 Cover Thumbnail */}
        {showCover && item.coverUrl && (
          <img
            src={item.coverUrl}
            alt=""
            loading="lazy"
            decoding="async"
            referrerPolicy="no-referrer"
            onError={(e) => {
              e.currentTarget.style.display = 'none'
            }}
            className="mt-0.5 size-15 shrink-0 rounded-[var(--lumi-radius-md)] border border-[var(--lumi-separator)] bg-[var(--lumi-canvas)] object-cover"
          />
        )}
      </button>

      {/* Quiet Folo Floating Hover Quick-Action Pill */}
      <div className="folo-row-actions absolute top-1.5 right-2 flex items-center gap-0.5 rounded-[var(--lumi-radius-md)] border border-[var(--lumi-border)] bg-[var(--lumi-surface-elevated)]/95 p-0.5 shadow-[var(--lumi-shadow-sm)] backdrop-blur-xs">
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation()
            onToggleRead()
          }}
          data-lumi-focus-ring=""
          aria-label={item.read ? '标为未读' : '标为已读'}
          title={item.read ? '标为未读' : '标为已读'}
          className="flex size-6.5 items-center justify-center rounded-[var(--lumi-radius-xs)] text-[var(--lumi-text-secondary)] hover:bg-[var(--lumi-surface-hover)] hover:text-[var(--lumi-text-primary)]"
        >
          {item.read ? <Circle className="size-3.5" /> : <CircleCheck className="size-3.5" />}
        </button>
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation()
            onToggleReadLater()
          }}
          data-lumi-focus-ring=""
          aria-label={queued ? '移出稍后读' : '加入稍后读'}
          title={queued ? '移出稍后读' : '加入稍后读'}
          className={cx(
            'flex size-6.5 items-center justify-center rounded-[var(--lumi-radius-xs)] hover:bg-[var(--lumi-surface-hover)]',
            queued
              ? 'text-[var(--lumi-accent)]'
              : 'text-[var(--lumi-text-secondary)] hover:text-[var(--lumi-text-primary)]',
          )}
        >
          <Clock className="size-3.5" />
        </button>
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation()
            onToggleStar()
          }}
          data-lumi-focus-ring=""
          aria-label={item.starred ? '取消收藏' : '收藏'}
          title={item.starred ? '取消收藏' : '收藏'}
          className={cx(
            'flex size-6.5 items-center justify-center rounded-[var(--lumi-radius-xs)] hover:bg-[var(--lumi-surface-hover)]',
            item.starred
              ? 'text-amber-500'
              : 'text-[var(--lumi-text-secondary)] hover:text-[var(--lumi-text-primary)]',
          )}
        >
          <Star className={cx('size-3.5', item.starred && 'fill-amber-400')} />
        </button>
      </div>
    </div>
  )
}
