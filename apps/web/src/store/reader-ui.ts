/** Lightweight Zustand store for Folo 3-pane navigation & modal state. */

import { create } from 'zustand'

export type AppSection = 'home' | 'read-later' | 'bookmarks' | 'clips'

export type EntryViewFilter = 'all' | 'unread' | 'starred'

export type ContentScope =
  | { kind: 'all' }
  | { kind: 'rss-category'; categoryId: string }
  | { kind: 'rss-feed'; feedUrl: string }

export type SettingsCategory =
  | 'appearance'
  | 'reader'
  | 'translation'
  | 'sources'
  | 'ai'
  | 'rsshub'
  | 'account'
  | 'data'
  | 'about'

interface ReaderUiState {
  section: AppSection
  scope: ContentScope
  view: EntryViewFilter
  selectedEntryRef: string | null
  selectedBookmarkUuid: string | null
  selectedClipUuid: string | null
  mobileSidebarOpen: boolean
  searchOpen: boolean
  addSourceOpen: boolean
  settingsOpen: boolean
  settingsCategory: SettingsCategory

  selectSection: (section: AppSection) => void
  selectScope: (scope: ContentScope) => void
  selectView: (view: EntryViewFilter) => void
  selectEntry: (entryRef: string | null) => void
  selectBookmark: (uuid: string | null) => void
  selectClip: (uuid: string | null) => void
  setMobileSidebarOpen: (open: boolean) => void
  openSearch: () => void
  closeSearch: () => void
  openAddSource: () => void
  closeAddSource: () => void
  openSettings: (category?: SettingsCategory) => void
  closeSettings: () => void
  resetNavigation: () => void
}

export const useReaderUi = create<ReaderUiState>((set) => ({
  section: 'home',
  scope: { kind: 'all' },
  view: 'all',
  selectedEntryRef: null,
  selectedBookmarkUuid: null,
  selectedClipUuid: null,
  mobileSidebarOpen: false,
  searchOpen: false,
  addSourceOpen: false,
  settingsOpen: false,
  settingsCategory: 'appearance',

  selectSection: (section) =>
    set((state) => ({
      section,
      mobileSidebarOpen: false,
      selectedEntryRef:
        section === 'home' || section === 'read-later' ? state.selectedEntryRef : null,
    })),

  selectScope: (scope) =>
    set({
      section: 'home',
      scope,
      selectedEntryRef: null,
      mobileSidebarOpen: false,
    }),

  selectView: (view) =>
    set({
      section: 'home',
      view,
      selectedEntryRef: null,
      mobileSidebarOpen: false,
    }),

  selectEntry: (entryRef) => set({ selectedEntryRef: entryRef }),

  selectBookmark: (uuid) => set({ selectedBookmarkUuid: uuid }),

  selectClip: (uuid) => set({ selectedClipUuid: uuid }),

  setMobileSidebarOpen: (open) => set({ mobileSidebarOpen: open }),

  openSearch: () => set({ searchOpen: true, mobileSidebarOpen: false }),
  closeSearch: () => set({ searchOpen: false }),

  openAddSource: () => set({ addSourceOpen: true, mobileSidebarOpen: false }),
  closeAddSource: () => set({ addSourceOpen: false }),

  openSettings: (category) =>
    set((state) => ({
      settingsOpen: true,
      settingsCategory: category ?? state.settingsCategory,
      mobileSidebarOpen: false,
    })),
  closeSettings: () => set({ settingsOpen: false }),

  resetNavigation: () =>
    set({
      section: 'home',
      scope: { kind: 'all' },
      view: 'all',
      selectedEntryRef: null,
      selectedBookmarkUuid: null,
      selectedClipUuid: null,
      mobileSidebarOpen: false,
      searchOpen: false,
      addSourceOpen: false,
      settingsOpen: false,
    }),
}))
