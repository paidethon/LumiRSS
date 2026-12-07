/** useIsMobile — true when viewport is below desktop tier (<64rem / 1024px).
 *
 * Falls back to `true` in jsdom when `window.matchMedia` is absent.
 */

import { useSyncExternalStore } from 'react'

const DESKTOP_QUERY = '(min-width: 64rem)'

function getSnapshot(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
    return true
  }
  return !window.matchMedia(DESKTOP_QUERY).matches
}

function subscribe(onStoreChange: () => void): () => void {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
    return () => {}
  }
  const mql = window.matchMedia(DESKTOP_QUERY)
  mql.addEventListener('change', onStoreChange)
  return () => mql.removeEventListener('change', onStoreChange)
}

export function useIsMobile(): boolean {
  return useSyncExternalStore(subscribe, getSnapshot, () => true)
}
