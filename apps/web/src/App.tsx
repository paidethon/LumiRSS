/** Folo-inspired 3-Pane Application Shell (`Sidebar` · `Timeline` · `Reader`).
 *
 * Responsive contract:
 * - Desktop (`>= 64rem`): Resizable 3-pane flex layout with `PaneSeparator`.
 * - Mobile (`< 64rem`): Left `Sheet` navigation drawer + single-stack Timeline / Reader.
 * - Heavy modals & secondary views (`SettingsModal`, `AddSourceDialog`, `SearchDialog`,
 *   `LibraryView`, `AdminScreen`) are strictly lazy-loaded off the initial bundle.
 */

import { lazy, Suspense, useEffect } from 'react'
import { useQueryClient, type InfiniteData } from '@tanstack/react-query'
import type { EntryListResponse, ReadLaterListResponse } from './api/types'
import { ReaderPane } from './components/ReaderPane'
import { SidebarPane } from './components/SidebarPane'
import { TimelinePane } from './components/TimelinePane'
import { PaneSeparator } from './components/ui/PaneSeparator'
import { Sheet } from './components/ui/Sheet'
import { useAppRoute } from './lib/app-route'
import { initNavHistory } from './lib/nav-history'
import { useIsMobile } from './lib/use-is-mobile'
import { DEFAULT_APP_SETTINGS, useAppSettings } from './store/app-settings'
import { useReaderUi } from './store/reader-ui'

const SettingsModal = lazy(() => import('./components/SettingsModal'))
const AddSourceDialog = lazy(() => import('./components/AddSourceDialog'))
const SearchDialog = lazy(() => import('./components/SearchDialog'))
const LibraryView = lazy(() => import('./components/LibraryView'))
const AdminScreen = lazy(() => import('./components/AdminScreen'))

function isEditableElement(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false
  const tag = target.tagName
  return (
    tag === 'INPUT' ||
    tag === 'TEXTAREA' ||
    tag === 'SELECT' ||
    target.isContentEditable
  )
}

export default function App() {
  const queryClient = useQueryClient()
  const route = useAppRoute()
  const isMobile = useIsMobile()

  const section = useReaderUi((s) => s.section)
  const selectedEntryRef = useReaderUi((s) => s.selectedEntryRef)
  const selectEntry = useReaderUi((s) => s.selectEntry)
  const mobileSidebarOpen = useReaderUi((s) => s.mobileSidebarOpen)
  const setMobileSidebarOpen = useReaderUi((s) => s.setMobileSidebarOpen)
  const searchOpen = useReaderUi((s) => s.searchOpen)
  const openSearch = useReaderUi((s) => s.openSearch)
  const closeSearch = useReaderUi((s) => s.closeSearch)
  const addSourceOpen = useReaderUi((s) => s.addSourceOpen)
  const closeAddSource = useReaderUi((s) => s.closeAddSource)
  const settingsOpen = useReaderUi((s) => s.settingsOpen)
  const closeSettings = useReaderUi((s) => s.closeSettings)

  const sidebarWidth = useAppSettings((s) => s.settings.sidebarWidth)
  const sidebarCollapsed = useAppSettings((s) => s.settings.sidebarCollapsed)
  const timelineWidth = useAppSettings((s) => s.settings.timelineWidth)
  const timelineCollapsed = useAppSettings((s) => s.settings.timelineCollapsed)
  const updateSettings = useAppSettings((s) => s.updateSettings)

  // Synchronize browser back button with mobile reader/drawer transitions
  useEffect(() => initNavHistory(), [])

  // Global keyboard shortcuts: ⌘K / Ctrl+K search, J / K entry navigation
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault()
        openSearch()
        return
      }
      if (e.metaKey || e.ctrlKey || e.altKey || isEditableElement(e.target)) {
        return
      }
      if (searchOpen || addSourceOpen || settingsOpen) {
        return
      }
      if (e.key === 'j' || e.key === 'k') {
        const ui = useReaderUi.getState()
        if (ui.section !== 'home' && ui.section !== 'read-later') return

        let refs: string[] = []
        if (ui.section === 'read-later') {
          const queries = queryClient.getQueriesData<InfiniteData<ReadLaterListResponse>>({
            queryKey: ['read-later-list'],
          })
          refs = queries[0]?.[1]?.pages.flatMap((p) => p.items.map((i) => i.entryRef)) ?? []
        } else {
          const feedUrl = ui.scope.kind === 'rss-feed' ? ui.scope.feedUrl : null
          const categoryId = ui.scope.kind === 'rss-category' ? ui.scope.categoryId : null
          const data = queryClient.getQueryData<InfiniteData<EntryListResponse>>([
            'entries',
            { view: ui.view, feedUrl, categoryId },
          ])
          refs = data?.pages.flatMap((p) => p.items.map((i) => i.entryRef)) ?? []
        }
        if (refs.length === 0) return
        e.preventDefault()
        const curIdx = ui.selectedEntryRef ? refs.indexOf(ui.selectedEntryRef) : -1
        const nextIdx =
          e.key === 'j'
            ? Math.min(refs.length - 1, curIdx + 1)
            : curIdx <= 0
              ? 0
              : curIdx - 1
        const target = refs[nextIdx]
        if (target) selectEntry(target)
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [openSearch, searchOpen, addSourceOpen, settingsOpen, queryClient, selectEntry])

  if (route === 'admin') {
    return (
      <Suspense fallback={<div className="min-h-dvh bg-[var(--lumi-canvas)]" />}>
        <AdminScreen />
      </Suspense>
    )
  }

  const isLibraryMode = section === 'bookmarks' || section === 'clips'

  return (
    <div className="flex h-dvh w-screen overflow-hidden bg-[var(--lumi-canvas)] text-[var(--lumi-text-primary)]">
      {isMobile ? (
        <>
          <Sheet
            open={mobileSidebarOpen}
            onClose={() => setMobileSidebarOpen(false)}
            label="主导航"
            side="left"
          >
            <SidebarPane />
          </Sheet>

          {isLibraryMode ? (
            <Suspense fallback={<div className="flex-1 bg-[var(--lumi-surface)]" />}>
              <LibraryView mode={section} isMobile />
            </Suspense>
          ) : selectedEntryRef !== null ? (
            <ReaderPane isMobile />
          ) : (
            <TimelinePane isMobile />
          )}
        </>
      ) : (
        <>
          {/* Pane 1: Left Navigation Sidebar */}
          {!sidebarCollapsed && (
            <>
              <div
                style={{ width: `${sidebarWidth}px` }}
                className="h-full shrink-0"
              >
                <SidebarPane />
              </div>
              <PaneSeparator
                label="侧栏宽度"
                value={sidebarWidth}
                min={200}
                max={340}
                onChange={(w) => updateSettings({ sidebarWidth: w })}
                onReset={() =>
                  updateSettings({ sidebarWidth: DEFAULT_APP_SETTINGS.sidebarWidth })
                }
              />
            </>
          )}

          {/* Pane 2 & Pane 3: Library Split OR Timeline + Immersive Reader */}
          {isLibraryMode ? (
            <Suspense fallback={<div className="flex-1 bg-[var(--lumi-surface)]" />}>
              <LibraryView mode={section} isMobile={false} />
            </Suspense>
          ) : (
            <>
              {!timelineCollapsed && (
                <>
                  <div
                    style={{ width: `${timelineWidth}px` }}
                    className="h-full shrink-0"
                  >
                    <TimelinePane isMobile={false} />
                  </div>
                  <PaneSeparator
                    label="列表宽度"
                    value={timelineWidth}
                    min={320}
                    max={520}
                    onChange={(w) => updateSettings({ timelineWidth: w })}
                    onReset={() =>
                      updateSettings({
                        timelineWidth: DEFAULT_APP_SETTINGS.timelineWidth,
                      })
                    }
                  />
                </>
              )}

              <div className="h-full min-w-0 flex-1">
                <ReaderPane isMobile={false} />
              </div>
            </>
          )}
        </>
      )}

      {/* Lazy-Loaded Modals */}
      <Suspense fallback={null}>
        {searchOpen && <SearchDialog open={searchOpen} onClose={closeSearch} />}
        {addSourceOpen && (
          <AddSourceDialog open={addSourceOpen} onClose={closeAddSource} />
        )}
        {settingsOpen && (
          <SettingsModal open={settingsOpen} onClose={closeSettings} />
        )}
      </Suspense>
    </div>
  )
}
