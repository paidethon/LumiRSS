/** Clean 2-Pane Saved Library View (`书签` & `网页剪藏`).
 *
 * Replaces the bloated multi-tab workspace/knowledge-graph/cards library
 * with a crisp Folo-inspired list + sanitized detail split view.
 */

import { useMemo, useRef, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import {
  ArrowLeft,
  Bookmark as BookmarkIcon,
  Download,
  Edit3,
  ExternalLink,
  Menu as MenuIcon,
  PanelLeft,
  Plus,
  Scissors,
  Search,
  Trash2,
  Upload,
} from 'lucide-react'
import {
  createBookmark,
  createClipFromUrl,
  deleteBookmark,
  deleteClip,
  downloadBookmarksHtml,
  extractLibraryUuid,
  importBookmarksHtml,
  previewClipUrl,
  updateBookmark,
} from '../api/client'
import {
  queryKeys,
  useBookmarksQuery,
  useClipDetailQuery,
  useClipsQuery,
} from '../api/queries'
import type { Bookmark, Clip, ClipFetchArticleResult } from '../api/types'
import { renderArticleSync } from '../lib/article-pipeline'
import { formatPublishedAt } from '../lib/date-format'
import { safeExternalHttpUrl } from '../lib/safe-external-http-url'
import { useAppSettings } from '../store/app-settings'
import { useReaderUi } from '../store/reader-ui'
import { Button } from './ui/Button'
import { cx } from './ui/cx'
import { Dialog } from './ui/Dialog'
import { EmptyState } from './ui/EmptyState'
import { IconButton } from './ui/IconButton'
import { Skeleton } from './ui/Skeleton'

export interface LibraryViewProps {
  mode: 'bookmarks' | 'clips'
  isMobile: boolean
}

export default function LibraryView({ mode, isMobile }: LibraryViewProps) {
  const queryClient = useQueryClient()
  const selectedBookmarkUuid = useReaderUi((s) => s.selectedBookmarkUuid)
  const selectBookmark = useReaderUi((s) => s.selectBookmark)
  const selectedClipUuid = useReaderUi((s) => s.selectedClipUuid)
  const selectClip = useReaderUi((s) => s.selectClip)
  const selectSection = useReaderUi((s) => s.selectSection)
  const selectEntry = useReaderUi((s) => s.selectEntry)
  const setMobileSidebarOpen = useReaderUi((s) => s.setMobileSidebarOpen)

  const sidebarCollapsed = useAppSettings((s) => s.settings.sidebarCollapsed)
  const timelineWidth = useAppSettings((s) => s.settings.timelineWidth)
  const updateSettings = useAppSettings((s) => s.updateSettings)

  const [searchText, setSearchText] = useState('')
  const [statusNotice, setStatusNotice] = useState<string | null>(null)

  // Add Bookmark Dialog State
  const [addBookmarkOpen, setAddBookmarkOpen] = useState(false)
  const [bmUrl, setBmUrl] = useState('')
  const [bmTitle, setBmTitle] = useState('')
  const [bmNote, setBmNote] = useState('')
  const [bmSaving, setBmSaving] = useState(false)
  const [bmError, setBmError] = useState<string | null>(null)

  // Edit Bookmark Dialog State
  const [editingBookmark, setEditingBookmark] = useState<Bookmark | null>(null)
  const [editTitle, setEditTitle] = useState('')
  const [editNote, setEditNote] = useState('')
  const [editSaving, setEditSaving] = useState(false)

  // Add Clip Dialog State
  const [addClipOpen, setAddClipOpen] = useState(false)
  const [clipUrl, setClipUrl] = useState('')
  const [clipPreview, setClipPreview] = useState<ClipFetchArticleResult | null>(null)
  const [clipPreviewing, setClipPreviewing] = useState(false)
  const [clipSaving, setClipSaving] = useState(false)
  const [clipError, setClipError] = useState<string | null>(null)

  const importInputRef = useRef<HTMLInputElement>(null)

  const bookmarksQuery = useBookmarksQuery(searchText.trim(), mode === 'bookmarks')
  const clipsQuery = useClipsQuery(mode === 'clips')
  const clipDetailQuery = useClipDetailQuery(
    mode === 'clips' ? selectedClipUuid : null,
  )

  const bookmarks = useMemo(
    () => bookmarksQuery.data?.pages.flatMap((p) => p.items) ?? [],
    [bookmarksQuery.data],
  )
  const clips = useMemo(
    () => clipsQuery.data?.pages.flatMap((p) => p.items) ?? [],
    [clipsQuery.data],
  )

  const selectedBookmark = useMemo(
    () =>
      bookmarks.find((b) => extractLibraryUuid(b.ref) === selectedBookmarkUuid) ??
      null,
    [bookmarks, selectedBookmarkUuid],
  )

  const sanitizedClipHtml = useMemo(() => {
    const raw = clipDetailQuery.data?.contentHtml ?? ''
    if (!raw) return ''
    return renderArticleSync(raw).html
  }, [clipDetailQuery.data?.contentHtml])

  const flashNotice = (msg: string) => {
    setStatusNotice(msg)
    window.setTimeout(() => {
      setStatusNotice((prev) => (prev === msg ? null : prev))
    }, 3000)
  }

  const handleCreateBookmark = async (e: React.FormEvent) => {
    e.preventDefault()
    const cleanUrl = bmUrl.trim()
    if (!cleanUrl) return
    setBmSaving(true)
    setBmError(null)
    try {
      const created = await createBookmark({
        url: cleanUrl,
        title: bmTitle.trim() || cleanUrl,
        note: bmNote.trim(),
      })
      await queryClient.invalidateQueries({ queryKey: ['bookmarks'] })
      selectBookmark(extractLibraryUuid(created.ref))
      setAddBookmarkOpen(false)
      setBmUrl('')
      setBmTitle('')
      setBmNote('')
      flashNotice('书签已添加')
    } catch (err) {
      setBmError(err instanceof Error ? err.message : '添加书签失败')
    } finally {
      setBmSaving(false)
    }
  }

  const handleUpdateBookmark = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!editingBookmark) return
    setEditSaving(true)
    try {
      await updateBookmark(extractLibraryUuid(editingBookmark.ref), {
        title: editTitle.trim() || editingBookmark.title,
        note: editNote.trim(),
      })
      await queryClient.invalidateQueries({ queryKey: ['bookmarks'] })
      setEditingBookmark(null)
      flashNotice('书签已更新')
    } finally {
      setEditSaving(false)
    }
  }

  const handleDeleteBookmark = async (uuid: string) => {
    await deleteBookmark(uuid)
    if (selectedBookmarkUuid === uuid) selectBookmark(null)
    await queryClient.invalidateQueries({ queryKey: ['bookmarks'] })
    flashNotice('已删除书签')
  }

  const handleExportBookmarks = async () => {
    try {
      const html = await downloadBookmarksHtml()
      const blob = new Blob([html], { type: 'text/html;charset=utf-8' })
      const url = URL.createObjectURL(blob)
      const a = document.createElement('a')
      a.href = url
      a.download = `lumirss-bookmarks-${new Date().toISOString().slice(0, 10)}.html`
      a.click()
      URL.revokeObjectURL(url)
    } catch (err) {
      flashNotice(err instanceof Error ? err.message : '导出失败')
    }
  }

  const handleImportBookmarksFile = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0]
    e.target.value = ''
    if (!file) return
    try {
      const text = await file.text()
      const res = await importBookmarksHtml(text)
      await queryClient.invalidateQueries({ queryKey: ['bookmarks'] })
      flashNotice(`导入完成：新增 ${res.imported} 条，跳过 ${res.skipped} 条`)
    } catch (err) {
      flashNotice(err instanceof Error ? err.message : '导入书签失败')
    }
  }

  const handlePreviewClip = async () => {
    if (!clipUrl.trim()) return
    setClipPreviewing(true)
    setClipError(null)
    try {
      const res = await previewClipUrl(clipUrl.trim())
      setClipPreview(res)
    } catch (err) {
      setClipError(err instanceof Error ? err.message : '无法抓取该网页')
    } finally {
      setClipPreviewing(false)
    }
  }

  const handleSaveClip = async () => {
    if (!clipUrl.trim()) return
    setClipSaving(true)
    setClipError(null)
    try {
      const created = await createClipFromUrl(
        clipUrl.trim(),
        clipPreview?.finalUrl ?? undefined,
      )
      await queryClient.invalidateQueries({ queryKey: queryKeys.clips })
      selectClip(extractLibraryUuid(created.ref))
      setAddClipOpen(false)
      setClipUrl('')
      setClipPreview(null)
      flashNotice('网页剪藏已保存')
    } catch (err) {
      setClipError(err instanceof Error ? err.message : '保存剪藏失败')
    } finally {
      setClipSaving(false)
    }
  }

  const handleDeleteClip = async (uuid: string) => {
    await deleteClip(uuid)
    if (selectedClipUuid === uuid) selectClip(null)
    await queryClient.invalidateQueries({ queryKey: queryKeys.clips })
    flashNotice('剪藏已删除')
  }

  const hasDetailSelected =
    mode === 'bookmarks'
      ? Boolean(selectedBookmark)
      : Boolean(selectedClipUuid)

  const showListPane = !isMobile || !hasDetailSelected
  const showDetailPane = !isMobile || hasDetailSelected

  return (
    <div className="flex h-full min-w-0 flex-1 overflow-hidden">
      {/* Left List Pane */}
      {showListPane && (
        <section
          aria-label={mode === 'bookmarks' ? '书签列表' : '剪藏列表'}
          style={isMobile ? undefined : { width: `${timelineWidth}px` }}
          className={cx(
            'flex h-full shrink-0 flex-col bg-[var(--lumi-surface)] text-[var(--lumi-text-primary)]',
            !isMobile && 'border-r border-[var(--lumi-border)]',
            isMobile && 'w-full',
          )}
        >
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
                sidebarCollapsed && (
                  <IconButton
                    icon={<PanelLeft className="size-4" />}
                    label="展开侧栏"
                    onClick={() => updateSettings({ sidebarCollapsed: false })}
                  />
                )
              )}
              <h1 className="truncate text-[15px] font-semibold">
                {mode === 'bookmarks' ? '书签' : '网页剪藏'}
              </h1>
            </div>

            <div className="flex items-center gap-1">
              {mode === 'bookmarks' ? (
                <>
                  <input
                    ref={importInputRef}
                    type="file"
                    accept=".html,.htm,text/html"
                    className="hidden"
                    onChange={(e) => void handleImportBookmarksFile(e)}
                  />
                  <IconButton
                    icon={<Upload className="size-4" />}
                    label="导入书签 HTML"
                    title="导入浏览器书签 HTML"
                    onClick={() => importInputRef.current?.click()}
                  />
                  <IconButton
                    icon={<Download className="size-4" />}
                    label="导出书签 HTML"
                    title="导出书签 HTML"
                    onClick={() => void handleExportBookmarks()}
                  />
                  <Button
                    variant="primary"
                    size="sm"
                    onClick={() => {
                      setBmError(null)
                      setAddBookmarkOpen(true)
                    }}
                  >
                    <Plus className="size-3.5" />
                    添加书签
                  </Button>
                </>
              ) : (
                <Button
                  variant="primary"
                  size="sm"
                  onClick={() => {
                    setClipError(null)
                    setClipPreview(null)
                    setAddClipOpen(true)
                  }}
                >
                  <Plus className="size-3.5" />
                  剪藏网页
                </Button>
              )}
            </div>
          </header>

          {statusNotice && (
            <div
              role="status"
              className="border-b border-[var(--lumi-border)] bg-[var(--lumi-accent-soft)] px-3 py-1.5 text-xs text-[var(--lumi-accent-text)]"
            >
              {statusNotice}
            </div>
          )}

          {mode === 'bookmarks' && (
            <div className="border-b border-[var(--lumi-separator)] px-3 py-2">
              <div className="relative flex items-center">
                <Search className="pointer-events-none absolute left-2.5 size-3.5 text-[var(--lumi-text-tertiary)]" />
                <input
                  type="search"
                  value={searchText}
                  onChange={(e) => setSearchText(e.target.value)}
                  placeholder="筛选书签标题或备注…"
                  aria-label="筛选书签"
                  data-lumi-focus-ring=""
                  className="h-8 w-full rounded-[var(--lumi-radius-md)] border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] pr-3 pl-8 text-xs text-[var(--lumi-text-primary)]"
                />
              </div>
            </div>
          )}

          <div className="min-h-0 flex-1 overflow-y-auto p-2">
            {mode === 'bookmarks' ? (
              bookmarksQuery.isLoading ? (
                <div className="space-y-2 p-2">
                  <Skeleton className="h-14 w-full" />
                  <Skeleton className="h-14 w-full" />
                </div>
              ) : bookmarks.length === 0 ? (
                <EmptyState
                  icon={<BookmarkIcon className="size-6" />}
                  title="暂无书签"
                  description="保存常读网页链接或从阅读器收藏文章书签。"
                />
              ) : (
                <div className="space-y-0.5">
                  {bookmarks.map((bm) => {
                    const uuid = extractLibraryUuid(bm.ref)
                    return (
                      <BookmarkRow
                        key={bm.ref}
                        bookmark={bm}
                        selected={selectedBookmarkUuid === uuid}
                        onSelect={() => selectBookmark(uuid)}
                        onDelete={() => void handleDeleteBookmark(uuid)}
                      />
                    )
                  })}
                </div>
              )
            ) : clipsQuery.isLoading ? (
              <div className="space-y-2 p-2">
                <Skeleton className="h-16 w-full" />
                <Skeleton className="h-16 w-full" />
              </div>
            ) : clips.length === 0 ? (
              <EmptyState
                icon={<Scissors className="size-6" />}
                title="暂无网页剪藏"
                description="输入任意公开文章网址，在服务端安全抓取并永久保存干净正文。"
              />
            ) : (
              <div className="space-y-0.5">
                {clips.map((clip) => {
                  const uuid = extractLibraryUuid(clip.ref)
                  return (
                    <ClipRow
                      key={clip.ref}
                      clip={clip}
                      selected={selectedClipUuid === uuid}
                      onSelect={() => selectClip(uuid)}
                      onDelete={() => void handleDeleteClip(uuid)}
                    />
                  )
                })}
              </div>
            )}
          </div>
        </section>
      )}

      {/* Right Detail Reader Pane */}
      {showDetailPane && (
        <main
          aria-label="资料详情"
          className="flex h-full min-w-0 flex-1 flex-col bg-[var(--lumi-reader-bg,var(--lumi-canvas))] text-[var(--lumi-reader-text,var(--lumi-text-primary))]"
        >
          {mode === 'bookmarks' ? (
            !selectedBookmark ? (
              <div className="flex flex-1 items-center justify-center p-8">
                <EmptyState
                  icon={<BookmarkIcon className="size-7" />}
                  title="选择一条书签查看详情"
                />
              </div>
            ) : (
              <>
                <header className="lumi-glass flex h-13 shrink-0 items-center justify-between border-b border-[var(--lumi-border)] px-4 pt-[var(--safe-top)]">
                  <div>
                    {isMobile && (
                      <IconButton
                        icon={<ArrowLeft className="size-4" />}
                        label="返回列表"
                        touch
                        onClick={() => selectBookmark(null)}
                      />
                    )}
                  </div>
                  <div className="flex items-center gap-1">
                    <IconButton
                      icon={<Edit3 className="size-4" />}
                      label="编辑书签"
                      onClick={() => {
                        setEditingBookmark(selectedBookmark)
                        setEditTitle(selectedBookmark.title)
                        setEditNote(selectedBookmark.note)
                      }}
                    />
                    <IconButton
                      icon={<Trash2 className="size-4 text-[var(--lumi-danger)]" />}
                      label="删除书签"
                      onClick={() =>
                        void handleDeleteBookmark(extractLibraryUuid(selectedBookmark.ref))
                      }
                    />
                  </div>
                </header>
                <div className="min-h-0 flex-1 overflow-y-auto">
                  <div className="mx-auto max-w-2xl px-6 py-10">
                    <div className="mb-2 text-xs text-[var(--lumi-text-tertiary)]">
                      保存于 {formatPublishedAt(selectedBookmark.createdAt)}
                    </div>
                    <h2 className="text-2xl font-bold tracking-tight">
                      {selectedBookmark.title}
                    </h2>
                    {selectedBookmark.note && (
                      <div className="mt-5 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-4 text-sm leading-relaxed whitespace-pre-wrap text-[var(--lumi-text-secondary)]">
                        {selectedBookmark.note}
                      </div>
                    )}
                    <div className="mt-6 flex flex-wrap items-center gap-3">
                      {safeExternalHttpUrl(selectedBookmark.url) && (
                        <a
                          href={safeExternalHttpUrl(selectedBookmark.url)!}
                          target="_blank"
                          rel="noopener noreferrer"
                          data-lumi-focus-ring=""
                          className="inline-flex h-9 items-center gap-2 rounded-[var(--lumi-radius-md)] bg-[var(--lumi-accent)] px-4 text-sm font-medium text-white hover:bg-[var(--lumi-accent-hover)]"
                        >
                          <ExternalLink className="size-4" />
                          访问书签网址
                        </a>
                      )}
                      {selectedBookmark.rssItemRef?.startsWith('rss:') && (
                        <Button
                          variant="secondary"
                          size="sm"
                          onClick={() => {
                            const ref = selectedBookmark.rssItemRef!.slice('rss:'.length)
                            selectSection('home')
                            selectEntry(ref)
                          }}
                        >
                          在阅读器打开关联文章
                        </Button>
                      )}
                    </div>
                  </div>
                </div>
              </>
            )
          ) : !selectedClipUuid ? (
            <div className="flex flex-1 items-center justify-center p-8">
              <EmptyState
                icon={<Scissors className="size-7" />}
                title="选择一篇剪藏开始阅读"
              />
            </div>
          ) : clipDetailQuery.isLoading ? (
            <div className="mx-auto w-full max-w-2xl space-y-4 p-10">
              <Skeleton className="h-8 w-3/4" />
              <Skeleton className="h-4 w-full" />
              <Skeleton className="h-4 w-5/6" />
            </div>
          ) : !clipDetailQuery.data ? (
            <div className="flex flex-1 items-center justify-center p-8">
              <EmptyState title="无法加载剪藏内容" />
            </div>
          ) : (
            <>
              <header className="lumi-glass flex h-13 shrink-0 items-center justify-between border-b border-[var(--lumi-border)] px-4 pt-[var(--safe-top)]">
                <div>
                  {isMobile && (
                    <IconButton
                      icon={<ArrowLeft className="size-4" />}
                      label="返回列表"
                      touch
                      onClick={() => selectClip(null)}
                    />
                  )}
                </div>
                <div className="flex items-center gap-1">
                  {safeExternalHttpUrl(clipDetailQuery.data.url) && (
                    <a
                      href={safeExternalHttpUrl(clipDetailQuery.data.url)!}
                      target="_blank"
                      rel="noopener noreferrer"
                      aria-label="打开原网页"
                      className="inline-flex size-8 items-center justify-center rounded-[var(--lumi-radius-md)] text-[var(--lumi-text-secondary)] hover:bg-[var(--lumi-surface-hover)]"
                    >
                      <ExternalLink className="size-4" />
                    </a>
                  )}
                  <IconButton
                    icon={<Trash2 className="size-4 text-[var(--lumi-danger)]" />}
                    label="删除剪藏"
                    onClick={() =>
                      void handleDeleteClip(extractLibraryUuid(clipDetailQuery.data.ref))
                    }
                  />
                </div>
              </header>
              <div className="min-h-0 flex-1 overflow-y-auto">
                <article className="mx-auto max-w-[var(--lumi-reader-content-width)] px-[var(--lumi-reader-page-margin)] pt-8 pb-24">
                  <header className="mb-7 border-b border-[var(--lumi-separator)] pb-6">
                    <div className="mb-2 text-xs text-[var(--lumi-text-tertiary)]">
                      {clipDetailQuery.data.byline ?? '网页剪藏'} · 剪藏于{' '}
                      {formatPublishedAt(clipDetailQuery.data.fetchedAt)}
                    </div>
                    <h1 className="text-2xl leading-[1.35] font-bold tracking-tight sm:text-[28px]">
                      {clipDetailQuery.data.title}
                    </h1>
                  </header>
                  <div
                    className="article-content"
                    dangerouslySetInnerHTML={{ __html: sanitizedClipHtml }}
                  />
                </article>
              </div>
            </>
          )}
        </main>
      )}

      {/* Add Bookmark Dialog */}
      <Dialog
        open={addBookmarkOpen}
        onClose={() => !bmSaving && setAddBookmarkOpen(false)}
        title="添加书签"
      >
        <form onSubmit={(e) => void handleCreateBookmark(e)} className="space-y-3.5">
          <div className="space-y-1">
            <label htmlFor="bm-url" className="block text-xs font-medium text-[var(--lumi-text-secondary)]">
              网页地址 (URL)
            </label>
            <input
              id="bm-url"
              type="url"
              required
              value={bmUrl}
              onChange={(e) => setBmUrl(e.target.value)}
              placeholder="https://example.com/article"
              data-lumi-focus-ring=""
              className="h-9 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-sm"
            />
          </div>
          <div className="space-y-1">
            <label htmlFor="bm-title" className="block text-xs font-medium text-[var(--lumi-text-secondary)]">
              标题（可选）
            </label>
            <input
              id="bm-title"
              type="text"
              value={bmTitle}
              onChange={(e) => setBmTitle(e.target.value)}
              placeholder="留空则使用网址作为标题"
              data-lumi-focus-ring=""
              className="h-9 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-sm"
            />
          </div>
          <div className="space-y-1">
            <label htmlFor="bm-note" className="block text-xs font-medium text-[var(--lumi-text-secondary)]">
              备注（可选）
            </label>
            <textarea
              id="bm-note"
              rows={3}
              value={bmNote}
              onChange={(e) => setBmNote(e.target.value)}
              placeholder="记录你的阅读想法…"
              data-lumi-focus-ring=""
              className="w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-3 text-sm"
            />
          </div>
          {bmError && <p className="text-xs text-[var(--lumi-danger)]">{bmError}</p>}
          <div className="flex justify-end gap-2 pt-2">
            <Button variant="secondary" size="sm" onClick={() => setAddBookmarkOpen(false)}>
              取消
            </Button>
            <Button type="submit" variant="primary" size="sm" loading={bmSaving}>
              保存书签
            </Button>
          </div>
        </form>
      </Dialog>

      {/* Edit Bookmark Dialog */}
      <Dialog
        open={editingBookmark !== null}
        onClose={() => !editSaving && setEditingBookmark(null)}
        title="编辑书签"
      >
        <form onSubmit={(e) => void handleUpdateBookmark(e)} className="space-y-3.5">
          <div className="space-y-1">
            <label htmlFor="edit-bm-title" className="block text-xs font-medium text-[var(--lumi-text-secondary)]">
              标题
            </label>
            <input
              id="edit-bm-title"
              type="text"
              required
              value={editTitle}
              onChange={(e) => setEditTitle(e.target.value)}
              data-lumi-focus-ring=""
              className="h-9 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-sm"
            />
          </div>
          <div className="space-y-1">
            <label htmlFor="edit-bm-note" className="block text-xs font-medium text-[var(--lumi-text-secondary)]">
              备注
            </label>
            <textarea
              id="edit-bm-note"
              rows={4}
              value={editNote}
              onChange={(e) => setEditNote(e.target.value)}
              data-lumi-focus-ring=""
              className="w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-3 text-sm"
            />
          </div>
          <div className="flex justify-end gap-2 pt-2">
            <Button variant="secondary" size="sm" onClick={() => setEditingBookmark(null)}>
              取消
            </Button>
            <Button type="submit" variant="primary" size="sm" loading={editSaving}>
              保存修改
            </Button>
          </div>
        </form>
      </Dialog>

      {/* Add Web Clip Dialog */}
      <Dialog
        open={addClipOpen}
        onClose={() => !clipSaving && setAddClipOpen(false)}
        title="保存网页剪藏"
      >
        <div className="space-y-3.5">
          <div className="space-y-1">
            <label htmlFor="clip-url" className="block text-xs font-medium text-[var(--lumi-text-secondary)]">
              网页地址 (URL)
            </label>
            <div className="flex gap-2">
              <input
                id="clip-url"
                type="url"
                value={clipUrl}
                onChange={(e) => {
                  setClipUrl(e.target.value)
                  setClipPreview(null)
                }}
                placeholder="https://example.com/post"
                data-lumi-focus-ring=""
                className="h-9 flex-1 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-sm"
              />
              <Button
                variant="secondary"
                size="sm"
                loading={clipPreviewing}
                disabled={!clipUrl.trim()}
                onClick={() => void handlePreviewClip()}
              >
                抓取预览
              </Button>
            </div>
          </div>

          {clipPreview && (
            <div className="rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-3 text-xs">
              <div className="font-semibold text-[var(--lumi-text-primary)]">
                {clipPreview.title}
              </div>
              {clipPreview.contentText && (
                <p className="mt-1 line-clamp-3 text-[var(--lumi-text-secondary)]">
                  {clipPreview.contentText.slice(0, 180)}
                </p>
              )}
            </div>
          )}

          {clipError && <p className="text-xs text-[var(--lumi-danger)]">{clipError}</p>}

          <div className="flex justify-end gap-2 pt-2">
            <Button variant="secondary" size="sm" onClick={() => setAddClipOpen(false)}>
              取消
            </Button>
            <Button
              variant="primary"
              size="sm"
              loading={clipSaving}
              disabled={!clipUrl.trim()}
              onClick={() => void handleSaveClip()}
            >
              保存剪藏
            </Button>
          </div>
        </div>
      </Dialog>
    </div>
  )
}

function BookmarkRow({
  bookmark,
  selected,
  onSelect,
  onDelete,
}: {
  bookmark: Bookmark
  selected: boolean
  onSelect: () => void
  onDelete: () => void
}) {
  return (
    <div
      className={cx(
        'group/row relative rounded-[var(--lumi-radius-lg)] transition-colors',
        selected ? 'bg-[var(--lumi-surface-selected)]' : 'hover:bg-[var(--lumi-surface-hover)]',
      )}
    >
      <button
        type="button"
        onClick={onSelect}
        data-lumi-focus-ring=""
        className="w-full px-3.5 py-2.5 text-left"
      >
        <div className="line-clamp-2 text-sm font-medium text-[var(--lumi-text-primary)]">
          {bookmark.title}
        </div>
        {bookmark.note && (
          <p className="mt-1 line-clamp-1 text-xs text-[var(--lumi-text-secondary)]">
            {bookmark.note}
          </p>
        )}
        <div className="mt-1 flex items-center gap-2 text-[11px] text-[var(--lumi-text-tertiary)]">
          <span className="truncate">{bookmark.url ?? '关联订阅文章'}</span>
        </div>
      </button>
      <div className="folo-row-actions absolute top-2 right-2">
        <button
          type="button"
          aria-label="删除书签"
          onClick={(e) => {
            e.stopPropagation()
            onDelete()
          }}
          className="flex size-7 items-center justify-center rounded-[var(--lumi-radius-sm)] bg-[var(--lumi-surface-elevated)] text-[var(--lumi-danger)] shadow-xs hover:bg-[var(--lumi-surface-hover)]"
        >
          <Trash2 className="size-3.5" />
        </button>
      </div>
    </div>
  )
}

function ClipRow({
  clip,
  selected,
  onSelect,
  onDelete,
}: {
  clip: Clip
  selected: boolean
  onSelect: () => void
  onDelete: () => void
}) {
  return (
    <div
      className={cx(
        'group/row relative rounded-[var(--lumi-radius-lg)] transition-colors',
        selected ? 'bg-[var(--lumi-surface-selected)]' : 'hover:bg-[var(--lumi-surface-hover)]',
      )}
    >
      <button
        type="button"
        onClick={onSelect}
        data-lumi-focus-ring=""
        className="w-full px-3.5 py-2.5 text-left"
      >
        <div className="mb-1 flex items-center gap-1.5 text-[11px] text-[var(--lumi-text-tertiary)]">
          <span className="truncate font-medium text-[var(--lumi-text-secondary)]">
            {clip.byline ?? '网页剪藏'}
          </span>
          <span>·</span>
          <span className="font-mono tabular-nums">
            {formatPublishedAt(clip.fetchedAt)}
          </span>
        </div>
        <div className="line-clamp-2 text-sm font-semibold text-[var(--lumi-text-primary)]">
          {clip.title}
        </div>
        <div className="mt-1 truncate text-[11px] text-[var(--lumi-text-tertiary)]">
          {clip.url}
        </div>
      </button>
      <div className="folo-row-actions absolute top-2 right-2">
        <button
          type="button"
          aria-label="删除剪藏"
          onClick={(e) => {
            e.stopPropagation()
            onDelete()
          }}
          className="flex size-7 items-center justify-center rounded-[var(--lumi-radius-sm)] bg-[var(--lumi-surface-elevated)] text-[var(--lumi-danger)] shadow-xs hover:bg-[var(--lumi-surface-hover)]"
        >
          <Trash2 className="size-3.5" />
        </button>
      </div>
    </div>
  )
}
