/** auth-reset — clear in-memory caches and UI selection when identity changes. */

import type { QueryClient } from '@tanstack/react-query'
import { bumpAuthEpoch } from '../store/auth'
import { useReaderUi } from '../store/reader-ui'

export function resetAccountState(
  queryClient: QueryClient,
  options?: { broadcast?: boolean },
): void {
  void queryClient.cancelQueries()
  queryClient.clear()
  useReaderUi.getState().resetNavigation()
  if (options?.broadcast !== false) {
    bumpAuthEpoch()
  }
}
