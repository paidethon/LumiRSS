/** TanStack Query keys, hooks, and optimistic cache mutations (zero N+1 queries). */

import {
  useInfiniteQuery,
  useMutation,
  useQuery,
  useQueryClient,
  type InfiniteData,
} from '@tanstack/react-query'
import {
  addReadLater,
  batchMarkEntriesRead,
  getAiSettings,
  getCategories,
  getClipDetail,
  getEntries,
  getEntryDetail,
  getEntrySummary,
  getEntryTranslation,
  getFeeds,
  getOperationsStatus,
  getReadLaterRefs,
  getRssHubCatalog,
  getSubscriptions,
  listAiProfiles,
  listBookmarks,
  listClips,
  listReadLater,
  removeReadLater,
  searchGlobal,
  setEntryState,
} from './client'
import type {
  EntryDetail,
  EntryListResponse,
  ReadLaterListResponse,
  ReadLaterPutBody,
  ReadLaterRefsResponse,
} from './types'

export const queryKeys = {
  feeds: ['feeds'] as const,
  subscriptions: ['subscriptions'] as const,
  categories: ['categories'] as const,
  entries: (params: {
    view: 'all' | 'unread' | 'starred'
    feedUrl?: string | null
    categoryId?: string | null
    includeHidden?: boolean
  }) => ['entries', params] as const,
  entryDetail: (entryRef: string, extractOnce = false) =>
    ['entry-detail', entryRef, extractOnce] as const,
  entrySummary: (entryRef: string) => ['entry-summary', entryRef] as const,
  entryTranslation: (entryRef: string) => ['entry-translation', entryRef] as const,
  readLaterRefs: ['read-later-refs'] as const,
  readLaterList: (order: 'newest' | 'oldest') => ['read-later-list', order] as const,
  bookmarks: (q?: string) => ['bookmarks', q ?? ''] as const,
  clips: ['clips'] as const,
  clipDetail: (uuid: string) => ['clip-detail', uuid] as const,
  search: (params: {
    q: string
    state?: 'unread' | null
    favorite?: boolean
    feedUrl?: string | null
    categoryId?: string | null
  }) => ['search', params] as const,
  aiSettings: ['ai-settings'] as const,
  aiProfiles: ['ai-profiles'] as const,
  rsshubCatalog: ['rsshub-catalog'] as const,
  operationsStatus: ['operations-status'] as const,
}

export function useFeedsQuery(enabled = true) {
  return useQuery({
    queryKey: queryKeys.feeds,
    queryFn: ({ signal }) => getFeeds(signal),
    staleTime: 60_000,
    enabled,
  })
}

export function useSubscriptionsQuery(enabled = true) {
  return useQuery({
    queryKey: queryKeys.subscriptions,
    queryFn: ({ signal }) => getSubscriptions(signal),
    staleTime: 60_000,
    enabled,
  })
}

export function useCategoriesQuery(enabled = true) {
  return useQuery({
    queryKey: queryKeys.categories,
    queryFn: ({ signal }) => getCategories(signal),
    staleTime: 60_000,
    enabled,
  })
}

export function useEntriesInfiniteQuery(params: {
  view: 'all' | 'unread' | 'starred'
  feedUrl?: string | null
  categoryId?: string | null
  includeHidden?: boolean
  enabled?: boolean
}) {
  const { enabled = true, ...scope } = params
  return useInfiniteQuery({
    queryKey: queryKeys.entries(scope),
    queryFn: ({ pageParam, signal }) =>
      getEntries({ ...scope, cursor: pageParam ?? undefined }, signal),
    initialPageParam: null as string | null,
    getNextPageParam: (lastPage) => lastPage.nextCursor ?? undefined,
    staleTime: 25_000,
    enabled,
  })
}

export function useEntryDetailQuery(
  entryRef: string | null,
  extractOnce = false,
) {
  return useQuery({
    queryKey: queryKeys.entryDetail(entryRef ?? '', extractOnce),
    queryFn: ({ signal }) =>
      getEntryDetail(entryRef!, { extractOnce, signal }),
    staleTime: 5 * 60_000,
    enabled: Boolean(entryRef),
  })
}

export function useReadLaterRefsQuery(enabled = true) {
  return useQuery({
    queryKey: queryKeys.readLaterRefs,
    queryFn: ({ signal }) => getReadLaterRefs(signal),
    staleTime: 60_000,
    enabled,
  })
}

export function useReadLaterListQuery(
  order: 'newest' | 'oldest',
  enabled = true,
) {
  return useInfiniteQuery({
    queryKey: queryKeys.readLaterList(order),
    queryFn: ({ pageParam, signal }) =>
      listReadLater({ order, cursor: pageParam ?? undefined }, signal),
    initialPageParam: null as string | null,
    getNextPageParam: (lastPage) => lastPage.nextCursor ?? undefined,
    staleTime: 20_000,
    enabled,
  })
}

export function useEntryStateMutation() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({
      entryRef,
      read,
      starred,
    }: {
      entryRef: string
      read?: boolean
      starred?: boolean
    }) => setEntryState(entryRef, { read, starred }),

    onMutate: async ({ entryRef, read, starred }) => {
      await queryClient.cancelQueries({ queryKey: ['entries'] })

      const patchFields = {
        ...(read !== undefined ? { read } : {}),
        ...(starred !== undefined ? { starred } : {}),
      }

      queryClient.setQueriesData<InfiniteData<EntryListResponse>>(
        { queryKey: ['entries'] },
        (old) => {
          if (!old) return old
          return {
            ...old,
            pages: old.pages.map((page) => ({
              ...page,
              items: page.items.map((item) =>
                item.entryRef === entryRef ? { ...item, ...patchFields } : item,
              ),
            })),
          }
        },
      )

      queryClient.setQueriesData<EntryDetail>(
        { queryKey: ['entry-detail', entryRef] },
        (old) => (old ? { ...old, ...patchFields } : old),
      )

      queryClient.setQueriesData<InfiniteData<ReadLaterListResponse>>(
        { queryKey: ['read-later-list'] },
        (old) => {
          if (!old) return old
          return {
            ...old,
            pages: old.pages.map((page) => ({
              ...page,
              items: page.items.map((item) =>
                item.entryRef === entryRef ? { ...item, ...patchFields } : item,
              ),
            })),
          }
        },
      )
    },

    onError: () => {
      void queryClient.invalidateQueries({ queryKey: ['entries'] })
      void queryClient.invalidateQueries({ queryKey: ['entry-detail'] })
      void queryClient.invalidateQueries({ queryKey: ['read-later-list'] })
    },
  })
}

export function useBatchMarkReadMutation() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ entryRefs, read = true }: { entryRefs: string[]; read?: boolean }) =>
      batchMarkEntriesRead(entryRefs, read),
    onSuccess: (_data, { entryRefs, read = true }) => {
      const refSet = new Set(entryRefs)
      queryClient.setQueriesData<InfiniteData<EntryListResponse>>(
        { queryKey: ['entries'] },
        (old) => {
          if (!old) return old
          return {
            ...old,
            pages: old.pages.map((page) => ({
              ...page,
              items: page.items.map((item) =>
                refSet.has(item.entryRef) ? { ...item, read } : item,
              ),
            })),
          }
        },
      )
      void queryClient.invalidateQueries({ queryKey: ['entries'] })
    },
  })
}

export function useToggleReadLaterMutation() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: async ({
      entryRef,
      nextQueued,
      metadata,
    }: {
      entryRef: string
      nextQueued: boolean
      metadata?: ReadLaterPutBody
    }) => {
      if (nextQueued) {
        await addReadLater(entryRef, metadata)
      } else {
        await removeReadLater(entryRef)
      }
    },
    onMutate: async ({ entryRef, nextQueued }) => {
      await queryClient.cancelQueries({ queryKey: queryKeys.readLaterRefs })
      queryClient.setQueryData<ReadLaterRefsResponse>(
        queryKeys.readLaterRefs,
        (old) => {
          const prev = old?.refs ?? []
          const next = nextQueued
            ? prev.includes(entryRef)
              ? prev
              : [entryRef, ...prev]
            : prev.filter((r) => r !== entryRef)
          return { refs: next }
        },
      )
    },
    onSettled: () => {
      void queryClient.invalidateQueries({ queryKey: queryKeys.readLaterRefs })
      void queryClient.invalidateQueries({ queryKey: ['read-later-list'] })
    },
  })
}

export function useEntrySummaryQuery(entryRef: string | null) {
  return useQuery({
    queryKey: queryKeys.entrySummary(entryRef ?? ''),
    queryFn: ({ signal }) => getEntrySummary(entryRef!, signal),
    staleTime: 5 * 60_000,
    enabled: Boolean(entryRef),
  })
}

export function useEntryTranslationQuery(entryRef: string | null, enabled = false) {
  return useQuery({
    queryKey: queryKeys.entryTranslation(entryRef ?? ''),
    queryFn: ({ signal }) => getEntryTranslation(entryRef!, signal),
    staleTime: 5 * 60_000,
    enabled: Boolean(entryRef) && enabled,
  })
}

export function useBookmarksQuery(q?: string, enabled = true) {
  return useInfiniteQuery({
    queryKey: queryKeys.bookmarks(q),
    queryFn: ({ pageParam, signal }) =>
      listBookmarks({ q: q || undefined, cursor: pageParam ?? undefined }, signal),
    initialPageParam: null as string | null,
    getNextPageParam: (lastPage) => lastPage.nextCursor ?? undefined,
    staleTime: 30_000,
    enabled,
  })
}

export function useClipsQuery(enabled = true) {
  return useInfiniteQuery({
    queryKey: queryKeys.clips,
    queryFn: ({ pageParam, signal }) =>
      listClips({ cursor: pageParam ?? undefined }, signal),
    initialPageParam: null as string | null,
    getNextPageParam: (lastPage) => lastPage.nextCursor ?? undefined,
    staleTime: 30_000,
    enabled,
  })
}

export function useClipDetailQuery(uuid: string | null) {
  return useQuery({
    queryKey: queryKeys.clipDetail(uuid ?? ''),
    queryFn: ({ signal }) => getClipDetail(uuid!, signal),
    staleTime: 5 * 60_000,
    enabled: Boolean(uuid),
  })
}

export function useSearchQuery(
  params: {
    q: string
    state?: 'unread' | null
    favorite?: boolean
    feedUrl?: string | null
    categoryId?: string | null
  },
  enabled = true,
) {
  return useQuery({
    queryKey: queryKeys.search(params),
    queryFn: ({ signal }) => searchGlobal(params, signal),
    staleTime: 15_000,
    enabled: enabled && params.q.trim().length > 0,
  })
}

export function useAiSettingsQuery(enabled = true) {
  return useQuery({
    queryKey: queryKeys.aiSettings,
    queryFn: ({ signal }) => getAiSettings(signal),
    staleTime: 60_000,
    enabled,
  })
}

export function useAiProfilesQuery(enabled = true) {
  return useQuery({
    queryKey: queryKeys.aiProfiles,
    queryFn: ({ signal }) => listAiProfiles(signal),
    staleTime: 60_000,
    enabled,
  })
}

export function useRssHubCatalogQuery(enabled = true) {
  return useQuery({
    queryKey: queryKeys.rsshubCatalog,
    queryFn: ({ signal }) => getRssHubCatalog(signal),
    staleTime: 5 * 60_000,
    enabled,
  })
}

export function useOperationsStatusQuery(enabled = true) {
  return useQuery({
    queryKey: queryKeys.operationsStatus,
    queryFn: ({ signal }) => getOperationsStatus(signal),
    staleTime: 30_000,
    enabled,
  })
}
