/** Folo-inspired Left Navigation Sidebar (Pane 1). */

import { useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import {
  Bookmark,
  ChevronDown,
  ChevronRight,
  Clock,
  Folder,
  Inbox,
  LogOut,
  MoreHorizontal,
  Plus,
  Rss,
  Scissors,
  Search,
  Settings,
  Shield,
  Sparkles,
  Star,
  Trash2,
  User,
} from 'lucide-react'
import {
  deleteSubscription,
  logout,
  updateSubscriptionCategory,
} from '../api/client'
import {
  queryKeys,
  useCategoriesQuery,
  useFeedsQuery,
  useReadLaterRefsQuery,
  useSubscriptionsQuery,
} from '../api/queries'
import type { Category, Subscription } from '../api/types'
import { navigateAppRoute } from '../lib/app-route'
import { resetAccountState } from '../lib/auth-reset'
import { pushNavHistory } from '../lib/nav-history'
import { SourceGlyph, resolveSourceName } from '../lib/source-meta'
import { useAuthStore } from '../store/auth'
import { useReaderUi } from '../store/reader-ui'
import { Button } from './ui/Button'
import { cx } from './ui/cx'
import { Dialog } from './ui/Dialog'
import { IconButton } from './ui/IconButton'
import { Menu } from './ui/Menu'
import { Select } from './ui/Select'

interface GroupedSubscriptions {
  categories: Array<{
    category: Category
    items: Subscription[]
  }>
  uncategorized: Subscription[]
}

function groupSubscriptions(
  subscriptions: Subscription[],
  categories: Category[],
): GroupedSubscriptions {
  const map = new Map<string, { category: Category; items: Subscription[] }>()
  for (const cat of categories) {
    map.set(cat.id, { category: cat, items: [] })
  }
  const uncategorized: Subscription[] = []
  for (const sub of subscriptions) {
    if (sub.category) {
      let bucket = map.get(sub.category.id)
      if (!bucket) {
        bucket = { category: sub.category, items: [] }
        map.set(sub.category.id, bucket)
      }
      bucket.items.push(sub)
    } else {
      uncategorized.push(sub)
    }
  }
  return {
    categories: [...map.values()].filter(
      (b) => b.items.length > 0 || categories.some((c) => c.id === b.category.id),
    ),
    uncategorized,
  }
}

export function SidebarPane() {
  const queryClient = useQueryClient()
  const identity = useAuthStore((s) => s.identity)
  const authMode = useAuthStore((s) => s.mode)
  const section = useReaderUi((s) => s.section)
  const scope = useReaderUi((s) => s.scope)
  const view = useReaderUi((s) => s.view)
  const selectSection = useReaderUi((s) => s.selectSection)
  const selectScope = useReaderUi((s) => s.selectScope)
  const selectView = useReaderUi((s) => s.selectView)
  const openSearch = useReaderUi((s) => s.openSearch)
  const openAddSource = useReaderUi((s) => s.openAddSource)
  const openSettings = useReaderUi((s) => s.openSettings)

  const feedsQuery = useFeedsQuery()
  const subscriptionsQuery = useSubscriptionsQuery()
  const categoriesQuery = useCategoriesQuery()
  const readLaterRefsQuery = useReadLaterRefsQuery()

  const [collapsedCats, setCollapsedCats] = useState<Record<string, boolean>>({})
  const [subscriptionsExpanded, setSubscriptionsExpanded] = useState(true)
  const [unsubscribeTarget, setUnsubscribeTarget] = useState<Subscription | null>(null)
  const [unsubscribing, setUnsubscribing] = useState(false)
  const [moveTarget, setMoveTarget] = useState<Subscription | null>(null)
  const [moveCatId, setMoveCatId] = useState('')
  const [newCatLabel, setNewCatLabel] = useState('')
  const [moving, setMoving] = useState(false)

  const readLaterCount = readLaterRefsQuery.data?.refs.length ?? 0

  // Fallback to feeds read path if subscriptions management list isn't loaded yet
  const effectiveSubscriptions: Subscription[] =
    subscriptionsQuery.data ??
    (feedsQuery.data ?? []).map((f) => ({
      subscriptionRef: '',
      title: f.title,
      feedUrl: f.feedUrl,
      category: f.category ?? null,
    }))

  const grouped = groupSubscriptions(
    effectiveSubscriptions,
    categoriesQuery.data ?? [],
  )

  const toggleCat = (catId: string) => {
    setCollapsedCats((prev) => ({ ...prev, [catId]: !prev[catId] }))
  }

  const handlePrimaryNav = (targetView: 'all' | 'unread' | 'starred') => {
    selectScope({ kind: 'all' })
    selectView(targetView)
    pushNavHistory()
  }

  const handleLogout = async () => {
    try {
      await logout()
    } catch {
      /* clear local state regardless */
    }
    resetAccountState(queryClient)
    useAuthStore.getState().setIdentity(null)
    useAuthStore.getState().setStatus('unauthenticated')
  }

  const confirmUnsubscribe = async () => {
    if (!unsubscribeTarget?.subscriptionRef) return
    setUnsubscribing(true)
    try {
      await deleteSubscription(unsubscribeTarget.subscriptionRef)
      if (
        scope.kind === 'rss-feed' &&
        scope.feedUrl === unsubscribeTarget.feedUrl
      ) {
        selectScope({ kind: 'all' })
      }
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: queryKeys.subscriptions }),
        queryClient.invalidateQueries({ queryKey: queryKeys.feeds }),
        queryClient.invalidateQueries({ queryKey: ['entries'] }),
      ])
      setUnsubscribeTarget(null)
    } finally {
      setUnsubscribing(false)
    }
  }

  const confirmMoveCategory = async () => {
    if (!moveTarget?.subscriptionRef) return
    setMoving(true)
    try {
      const trimmedNew = newCatLabel.trim()
      if (trimmedNew) {
        await updateSubscriptionCategory(moveTarget.subscriptionRef, {
          newCategoryLabel: trimmedNew,
        })
      } else if (moveCatId) {
        await updateSubscriptionCategory(moveTarget.subscriptionRef, {
          categoryId: moveCatId,
        })
      } else {
        return
      }
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: queryKeys.subscriptions }),
        queryClient.invalidateQueries({ queryKey: queryKeys.feeds }),
        queryClient.invalidateQueries({ queryKey: queryKeys.categories }),
      ])
      setMoveTarget(null)
      setNewCatLabel('')
    } finally {
      setMoving(false)
    }
  }

  const isHomeAllScope = section === 'home' && scope.kind === 'all'
  const isAdmin = identity?.role === 'owner' || identity?.role === 'admin'

  const accountMenuItems = [
    ...(isAdmin
      ? [
          {
            key: 'admin',
            content: (
              <>
                <Shield className="size-4 text-[var(--lumi-text-secondary)]" />
                <span>管理台</span>
              </>
            ),
          },
        ]
      : []),
    {
      key: 'account-settings',
      content: (
        <>
          <User className="size-4 text-[var(--lumi-text-secondary)]" />
          <span>账户与安全</span>
        </>
      ),
    },
    ...(authMode === 'session'
      ? [
          {
            key: 'logout',
            content: (
              <>
                <LogOut className="size-4 text-[var(--lumi-danger)]" />
                <span className="text-[var(--lumi-danger)]">退出登录</span>
              </>
            ),
          },
        ]
      : []),
  ]

  return (
    <aside
      aria-label="主导航"
      className="flex h-full w-full flex-col bg-[var(--lumi-sidebar)] text-[var(--lumi-text-primary)] select-none"
    >
      {/* Top Folo Brand & Quick Actions Header */}
      <div className="flex h-13 shrink-0 items-center justify-between gap-1.5 px-3 pt-[var(--safe-top)]">
        <Menu
          trigger={({ triggerProps }) => (
            <button
              type="button"
              {...triggerProps}
              data-lumi-focus-ring=""
              className="flex min-w-0 items-center gap-2 rounded-[var(--lumi-radius-md)] px-1.5 py-1 text-left transition-colors hover:bg-[var(--lumi-surface-hover)]"
            >
              <span className="flex size-6 shrink-0 items-center justify-center rounded-[7px] bg-[var(--lumi-accent)] text-white shadow-xs">
                <Sparkles className="size-3.5" />
              </span>
              <span className="truncate text-sm font-semibold tracking-tight">
                {identity?.username ?? 'LumiRSS'}
              </span>
              <ChevronDown className="size-3.5 shrink-0 text-[var(--lumi-text-tertiary)]" />
            </button>
          )}
          items={accountMenuItems}
          onSelect={(key) => {
            if (key === 'admin') navigateAppRoute('admin')
            else if (key === 'account-settings') openSettings('account')
            else if (key === 'logout') void handleLogout()
          }}
        />

        <div className="flex shrink-0 items-center gap-0.5">
          <IconButton
            icon={<Plus className="size-4" />}
            label="添加来源"
            title="添加订阅来源"
            onClick={openAddSource}
          />
          <IconButton
            icon={<Settings className="size-4" />}
            label="打开设置"
            title="打开设置"
            onClick={() => openSettings()}
          />
        </div>
      </div>

      {/* Search Trigger Pill (⌘K) */}
      <div className="px-3 pb-2">
        <button
          type="button"
          onClick={openSearch}
          data-lumi-focus-ring=""
          aria-label="搜索"
          className="flex h-8.5 w-full items-center justify-between rounded-[var(--lumi-radius-md)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)]/75 px-2.5 text-xs text-[var(--lumi-text-secondary)] transition-colors hover:border-[var(--lumi-text-disabled)] hover:text-[var(--lumi-text-primary)]"
        >
          <span className="flex items-center gap-2">
            <Search className="size-3.5 text-[var(--lumi-text-tertiary)]" />
            <span>搜索文章与资料…</span>
          </span>
          <kbd className="rounded bg-[var(--lumi-surface-hover)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--lumi-text-tertiary)]">
            ⌘K
          </kbd>
        </button>
      </div>

      {/* Scrollable Navigation Body */}
      <div className="min-h-0 flex-1 overflow-y-auto px-2.5 pb-4">
        {/* Primary Reading Views */}
        <div className="space-y-0.5">
          <SidebarNavButton
            active={isHomeAllScope && view === 'all'}
            icon={<Inbox className="size-4" />}
            label="全部"
            onClick={() => handlePrimaryNav('all')}
          />
          <SidebarNavButton
            active={isHomeAllScope && view === 'unread'}
            icon={<Rss className="size-4" />}
            label="未读"
            onClick={() => handlePrimaryNav('unread')}
          />
          <SidebarNavButton
            active={section === 'read-later'}
            icon={<Clock className="size-4" />}
            label="稍后读"
            badge={readLaterCount > 0 ? readLaterCount : undefined}
            onClick={() => {
              selectSection('read-later')
              pushNavHistory()
            }}
          />
          <SidebarNavButton
            active={isHomeAllScope && view === 'starred'}
            icon={<Star className="size-4" />}
            label="收藏"
            onClick={() => handlePrimaryNav('starred')}
          />
        </div>

        {/* Subscriptions Tree */}
        <div className="mt-5">
          <div className="mb-1 flex items-center justify-between px-2">
            <button
              type="button"
              onClick={() => setSubscriptionsExpanded((v) => !v)}
              data-lumi-focus-ring=""
              className="flex items-center gap-1 rounded px-0.5 py-0.5 text-[11px] font-semibold tracking-wider text-[var(--lumi-text-tertiary)] uppercase hover:text-[var(--lumi-text-primary)]"
            >
              {subscriptionsExpanded ? (
                <ChevronDown className="size-3" />
              ) : (
                <ChevronRight className="size-3" />
              )}
              <span>订阅</span>
              {effectiveSubscriptions.length > 0 && (
                <span className="ml-1 font-mono text-[10px] tabular-nums opacity-75">
                  {effectiveSubscriptions.length}
                </span>
              )}
            </button>
            <button
              type="button"
              onClick={openAddSource}
              data-lumi-focus-ring=""
              aria-label="新增订阅"
              title="添加来源"
              className="rounded p-1 text-[var(--lumi-text-tertiary)] hover:bg-[var(--lumi-surface-hover)] hover:text-[var(--lumi-text-primary)]"
            >
              <Plus className="size-3.5" />
            </button>
          </div>

          {subscriptionsExpanded && (
            <div className="space-y-0.5">
              {grouped.categories.map(({ category, items }) => {
                const isCollapsed = Boolean(collapsedCats[category.id])
                const isCatActive =
                  section === 'home' &&
                  scope.kind === 'rss-category' &&
                  scope.categoryId === category.id

                return (
                  <div key={category.id}>
                    <div
                      className={cx(
                        'group flex min-h-8 items-center rounded-[var(--lumi-radius-md)] pr-1.5 text-sm transition-colors',
                        isCatActive
                          ? 'bg-[var(--lumi-accent-soft)] font-medium text-[var(--lumi-accent-text)]'
                          : 'text-[var(--lumi-text-secondary)] hover:bg-[var(--lumi-surface-hover)] hover:text-[var(--lumi-text-primary)]',
                      )}
                    >
                      <button
                        type="button"
                        aria-label={isCollapsed ? `展开 ${category.label}` : `折叠 ${category.label}`}
                        onClick={() => toggleCat(category.id)}
                        data-lumi-focus-ring=""
                        className="flex size-7 shrink-0 items-center justify-center rounded-[var(--lumi-radius-sm)] text-[var(--lumi-text-tertiary)] hover:text-[var(--lumi-text-primary)]"
                      >
                        {isCollapsed ? (
                          <ChevronRight className="size-3.5" />
                        ) : (
                          <ChevronDown className="size-3.5" />
                        )}
                      </button>
                      <button
                        type="button"
                        onClick={() => {
                          selectScope({ kind: 'rss-category', categoryId: category.id })
                          pushNavHistory()
                        }}
                        data-lumi-focus-ring=""
                        className="flex min-w-0 flex-1 items-center gap-2 py-1 text-left"
                      >
                        <Folder className="size-3.5 shrink-0 opacity-75" />
                        <span className="truncate text-[13px]">{category.label}</span>
                      </button>
                      <span className="ml-1 font-mono text-[11px] tabular-nums text-[var(--lumi-text-tertiary)]">
                        {items.length}
                      </span>
                    </div>

                    {!isCollapsed && items.length > 0 && (
                      <div className="mt-0.5 ml-3 space-y-0.5 border-l border-[var(--lumi-separator)] pl-2">
                        {items.map((sub) => (
                          <FeedItemRow
                            key={sub.subscriptionRef || sub.feedUrl}
                            subscription={sub}
                            active={
                              section === 'home' &&
                              scope.kind === 'rss-feed' &&
                              scope.feedUrl === sub.feedUrl
                            }
                            onSelect={() => {
                              selectScope({ kind: 'rss-feed', feedUrl: sub.feedUrl })
                              pushNavHistory()
                            }}
                            onMove={() => {
                              setMoveTarget(sub)
                              setMoveCatId(sub.category?.id ?? '')
                              setNewCatLabel('')
                            }}
                            onUnsubscribe={() => setUnsubscribeTarget(sub)}
                          />
                        ))}
                      </div>
                    )}
                  </div>
                )
              })}

              {grouped.uncategorized.map((sub) => (
                <FeedItemRow
                  key={sub.subscriptionRef || sub.feedUrl}
                  subscription={sub}
                  active={
                    section === 'home' &&
                    scope.kind === 'rss-feed' &&
                    scope.feedUrl === sub.feedUrl
                  }
                  onSelect={() => {
                    selectScope({ kind: 'rss-feed', feedUrl: sub.feedUrl })
                    pushNavHistory()
                  }}
                  onMove={() => {
                    setMoveTarget(sub)
                    setMoveCatId('')
                    setNewCatLabel('')
                  }}
                  onUnsubscribe={() => setUnsubscribeTarget(sub)}
                />
              ))}

              {effectiveSubscriptions.length === 0 && !feedsQuery.isLoading && (
                <div className="px-2.5 py-3 text-xs text-[var(--lumi-text-tertiary)]">
                  暂无订阅源，点击右上角「+」添加
                </div>
              )}
            </div>
          )}
        </div>

        {/* Saved Library Section */}
        <div className="mt-5">
          <div className="mb-1 px-2 text-[11px] font-semibold tracking-wider text-[var(--lumi-text-tertiary)] uppercase">
            资料库
          </div>
          <div className="space-y-0.5">
            <SidebarNavButton
              active={section === 'bookmarks'}
              icon={<Bookmark className="size-4" />}
              label="书签"
              onClick={() => {
                selectSection('bookmarks')
                pushNavHistory()
              }}
            />
            <SidebarNavButton
              active={section === 'clips'}
              icon={<Scissors className="size-4" />}
              label="网页剪藏"
              onClick={() => {
                selectSection('clips')
                pushNavHistory()
              }}
            />
          </div>
        </div>
      </div>

      {/* Unsubscribe Confirmation Dialog */}
      <Dialog
        open={unsubscribeTarget !== null}
        onClose={() => !unsubscribing && setUnsubscribeTarget(null)}
        title="确认取消订阅"
        footer={
          <>
            <Button
              variant="secondary"
              size="sm"
              disabled={unsubscribing}
              onClick={() => setUnsubscribeTarget(null)}
            >
              取消
            </Button>
            <Button
              variant="danger"
              size="sm"
              loading={unsubscribing}
              onClick={() => void confirmUnsubscribe()}
            >
              确认退订
            </Button>
          </>
        }
      >
        <p className="text-sm leading-relaxed text-[var(--lumi-text-secondary)]">
          确定要取消订阅「
          <span className="font-medium text-[var(--lumi-text-primary)]">
            {resolveSourceName(unsubscribeTarget?.title)}
          </span>
          」吗？此操作将从 FreshRSS 中移除该订阅源。
        </p>
      </Dialog>

      {/* Move Category Dialog */}
      <Dialog
        open={moveTarget !== null}
        onClose={() => !moving && setMoveTarget(null)}
        title="移动订阅分类"
        footer={
          <>
            <Button
              variant="secondary"
              size="sm"
              disabled={moving}
              onClick={() => setMoveTarget(null)}
            >
              取消
            </Button>
            <Button
              variant="primary"
              size="sm"
              loading={moving}
              disabled={!moveCatId && !newCatLabel.trim()}
              onClick={() => void confirmMoveCategory()}
            >
              保存分类
            </Button>
          </>
        }
      >
        <div className="space-y-3">
          <div className="space-y-1.5">
            <label className="block text-xs font-medium text-[var(--lumi-text-secondary)]">
              选择已有分类
            </label>
            <Select
              aria-label="选择已有分类"
              className="w-full"
              value={moveCatId}
              onChange={(e) => {
                setMoveCatId(e.target.value)
                if (e.target.value) setNewCatLabel('')
              }}
              options={[
                { value: '', label: '— 请选择分类 —' },
                ...(categoriesQuery.data ?? []).map((c) => ({
                  value: c.id,
                  label: c.label,
                })),
              ]}
            />
          </div>
          <div className="space-y-1.5">
            <label className="block text-xs font-medium text-[var(--lumi-text-secondary)]">
              或新建分类名称
            </label>
            <input
              type="text"
              value={newCatLabel}
              onChange={(e) => setNewCatLabel(e.target.value)}
              placeholder="输入新分类名称（优先于上方选择）"
              data-lumi-focus-ring=""
              className="h-9 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-sm text-[var(--lumi-text-primary)]"
            />
          </div>
        </div>
      </Dialog>
    </aside>
  )
}

function SidebarNavButton({
  active,
  icon,
  label,
  badge,
  onClick,
}: {
  active: boolean
  icon: React.ReactNode
  label: string
  badge?: number
  onClick: () => void
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      data-lumi-focus-ring=""
      aria-current={active ? 'page' : undefined}
      className={cx(
        'flex min-h-9 w-full items-center justify-between gap-2.5 rounded-[var(--lumi-radius-md)] px-2.5 py-1.5 text-[13.5px] transition-colors duration-[var(--lumi-motion-fast)]',
        active
          ? 'bg-[var(--lumi-accent-soft)] font-semibold text-[var(--lumi-accent-text)]'
          : 'font-medium text-[var(--lumi-text-secondary)] hover:bg-[var(--lumi-surface-hover)] hover:text-[var(--lumi-text-primary)]',
      )}
    >
      <span className="flex min-w-0 items-center gap-2.5">
        <span className={cx('shrink-0', active ? 'text-[var(--lumi-accent)]' : 'opacity-80')}>
          {icon}
        </span>
        <span className="truncate">{label}</span>
      </span>
      {badge !== undefined && (
        <span
          className={cx(
            'rounded-full px-1.5 py-0.5 font-mono text-[11px] leading-tight tabular-nums',
            active
              ? 'bg-[var(--lumi-accent)]/15 text-[var(--lumi-accent-text)]'
              : 'bg-[var(--lumi-surface-hover)] text-[var(--lumi-text-tertiary)]',
          )}
        >
          {badge}
        </span>
      )}
    </button>
  )
}

function FeedItemRow({
  subscription,
  active,
  onSelect,
  onMove,
  onUnsubscribe,
}: {
  subscription: Subscription
  active: boolean
  onSelect: () => void
  onMove: () => void
  onUnsubscribe: () => void
}) {
  const displayName = resolveSourceName(subscription.title)
  const canManage = Boolean(subscription.subscriptionRef)

  return (
    <div
      className={cx(
        'group/feed flex min-h-8 items-center rounded-[var(--lumi-radius-md)] pr-1 transition-colors duration-[var(--lumi-motion-fast)]',
        active
          ? 'bg-[var(--lumi-accent-soft)] font-medium text-[var(--lumi-accent-text)]'
          : 'text-[var(--lumi-text-secondary)] hover:bg-[var(--lumi-surface-hover)] hover:text-[var(--lumi-text-primary)]',
      )}
    >
      <button
        type="button"
        onClick={onSelect}
        data-lumi-focus-ring=""
        className="flex min-w-0 flex-1 items-center gap-2 px-2 py-1 text-left text-[13px]"
      >
        <SourceGlyph name={displayName} />
        <span className="truncate">{displayName}</span>
      </button>

      {canManage && (
        <Menu
          trigger={({ open, triggerProps }) => (
            <button
              type="button"
              {...triggerProps}
              aria-label={`管理订阅 ${displayName}`}
              data-lumi-focus-ring=""
              className={cx(
                'flex size-6 shrink-0 items-center justify-center rounded-[var(--lumi-radius-sm)] text-[var(--lumi-text-tertiary)] hover:bg-[var(--lumi-surface-selected)] hover:text-[var(--lumi-text-primary)]',
                open ? 'opacity-100' : 'opacity-0 group-hover/feed:opacity-100 focus-visible:opacity-100',
              )}
            >
              <MoreHorizontal className="size-3.5" />
            </button>
          )}
          items={[
            {
              key: 'move',
              content: (
                <>
                  <Folder className="size-3.5 text-[var(--lumi-text-secondary)]" />
                  <span>移动到分类…</span>
                </>
              ),
            },
            {
              key: 'unsubscribe',
              content: (
                <>
                  <Trash2 className="size-3.5 text-[var(--lumi-danger)]" />
                  <span className="text-[var(--lumi-danger)]">取消订阅</span>
                </>
              ),
            },
          ]}
          onSelect={(key) => {
            if (key === 'move') onMove()
            else if (key === 'unsubscribe') onUnsubscribe()
          }}
        />
      )}
    </div>
  )
}
