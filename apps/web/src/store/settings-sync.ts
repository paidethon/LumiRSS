/** Portable settings cloud sync (debounced, authenticated-only). */

import { ApiError, getPortableSettings, patchPortableSettings } from '../api/client'
import {
  onLocalSettingsMutated,
  useAppSettings,
  type AppSettings,
} from './app-settings'
import { useAuthStore } from './auth'

const DEBOUNCE_MS = 450

let baseRevision: number | null = null
let pendingPatch: Partial<AppSettings> = {}
let flushTimer: number | null = null
let initialized = false

async function hydrateFromServer(): Promise<void> {
  if (useAuthStore.getState().status !== 'authenticated') return
  try {
    const view = await getPortableSettings()
    baseRevision = view.revision
    if (!view.stored) {
      // Seed server on first authenticated session if user has local preferences
      return
    }
    const serverOverrides: Partial<AppSettings> = {}
    const keys = new Set(view.storedKeys ?? [])
    for (const key of keys) {
      if (key in view) {
        ;(serverOverrides as Record<string, unknown>)[key] = (
          view as unknown as Record<string, unknown>
        )[key]
      }
    }
    if (Object.keys(serverOverrides).length > 0) {
      useAppSettings.getState().updateSettings(serverOverrides, { fromServer: true })
    }
  } catch {
    /* offline or degraded: local settings stay authoritative */
  }
}

async function flushPendingPatch(): Promise<void> {
  flushTimer = null
  if (useAuthStore.getState().status !== 'authenticated') {
    pendingPatch = {}
    return
  }
  const toSend = { ...pendingPatch }
  pendingPatch = {}
  if (Object.keys(toSend).length === 0) return

  try {
    const saved = await patchPortableSettings({
      ...toSend,
      ...(baseRevision !== null ? { baseRevision } : {}),
    })
    baseRevision = saved.revision
  } catch (err) {
    if (err instanceof ApiError && err.status === 409) {
      await hydrateFromServer()
    }
  }
}

export function initSettingsSync(): () => void {
  if (initialized) return () => {}
  initialized = true

  let lastAuthStatus = useAuthStore.getState().status
  if (lastAuthStatus === 'authenticated') {
    void hydrateFromServer()
  }

  const unsubAuth = useAuthStore.subscribe((state) => {
    if (state.status === lastAuthStatus) return
    lastAuthStatus = state.status
    if (state.status === 'authenticated') {
      void hydrateFromServer()
    } else {
      baseRevision = null
      pendingPatch = {}
      if (flushTimer !== null && typeof window !== 'undefined') {
        window.clearTimeout(flushTimer)
        flushTimer = null
      }
    }
  })

  const unsubLocal = onLocalSettingsMutated((patch) => {
    if (useAuthStore.getState().status !== 'authenticated') return
    pendingPatch = { ...pendingPatch, ...patch }
    if (typeof window === 'undefined') return
    if (flushTimer !== null) {
      window.clearTimeout(flushTimer)
    }
    flushTimer = window.setTimeout(() => {
      void flushPendingPatch()
    }, DEBOUNCE_MS)
  })

  return () => {
    unsubAuth()
    unsubLocal()
    initialized = false
  }
}
