/** Unified LumiRSS BFF HTTP client (`/api/v1/*` ONLY — never upstream directly). */

import { takeStepUpHeaders } from '../lib/step-up'
import { sessionExpired } from '../store/auth'
import type {
  AdminAuditEntry,
  AdminInvite,
  AdminInviteCreated,
  AdminPoolStatus,
  AdminSystemStatus,
  AdminUser,
  AiProfile,
  AiSettingsUpdate,
  AiSettingsView,
  ApiVersionInfo,
  AppSettingsView,
  AuthSessionItem,
  AuthStatus,
  BackupCapabilities,
  BackupJob,
  BackupScopeInclude,
  BackupScopePreview,
  BackupVerifyReport,
  BatchMarkReadResponse,
  Bookmark,
  BookmarkCreate,
  BookmarkImportResult,
  BookmarkListResponse,
  BookmarkUpdate,
  Category,
  Clip,
  ClipDetail,
  ClipFetchArticleResult,
  ClipListResponse,
  EntryDetail,
  EntryListResponse,
  EntrySummary,
  EntryTranslation,
  Feed,
  FeedFilterRule,
  FeedFilterRuleCreate,
  FeedFilterRuleList,
  FeedFilterRuleTrial,
  FeedFilterRuleTrialResult,
  FeedPreviewResult,
  FreshRssNativeUrl,
  FreshRssUiInfo,
  InviteScheme,
  LoginChallenge,
  LoginEventItem,
  OperationsStatus,
  OpmlImportPreview,
  OpmlImportResult,
  PasskeyItem,
  ReadLaterItemView,
  ReadLaterListResponse,
  ReadLaterPutBody,
  ReadLaterRefsResponse,
  RegistrationPolicyView,
  RemoteBackupsResponse,
  RestorePreview,
  RestoreResult,
  RssHubCatalog,
  RssHubConfigView,
  RssHubDetectResult,
  RssHubPreviewResult,
  SearchIndexInfo,
  SearchRebuildResult,
  SearchResponse,
  SourceDiscoveryResponse,
  Subscription,
  TotpStatus,
  TranslationSegmentsView,
  WebDavSettingsView,
  WebDavTestResult,
} from './types'

export class ApiError extends Error {
  readonly status: number
  readonly type: string
  readonly extra?: Record<string, string | null>

  constructor(
    status: number,
    type: string,
    message: string,
    extra?: Record<string, string | null>,
  ) {
    super(message)
    this.name = 'ApiError'
    this.status = status
    this.type = type
    this.extra = extra
  }
}

interface RequestOptions {
  method?: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE'
  body?: unknown
  rawBody?: BodyInit
  contentType?: string
  signal?: AbortSignal
  skipAuthExpire?: boolean
}

async function rawRequest<T>(path: string, options: RequestOptions = {}): Promise<T> {
  const {
    method = 'GET',
    body,
    rawBody,
    contentType,
    signal,
    skipAuthExpire = false,
  } = options

  const headers: Record<string, string> = {
    Accept: 'application/json',
    ...takeStepUpHeaders(),
  }

  let payload: BodyInit | undefined = rawBody
  if (body !== undefined) {
    headers['Content-Type'] = contentType ?? 'application/json'
    payload = JSON.stringify(body)
  } else if (contentType !== undefined) {
    headers['Content-Type'] = contentType
  }

  let response: Response
  try {
    response = await fetch(path, {
      method,
      headers,
      body: payload,
      credentials: 'same-origin',
      signal,
    })
  } catch (err) {
    if (err instanceof DOMException && err.name === 'AbortError') {
      throw err
    }
    throw new ApiError(0, 'network_error', '网络连接失败，请检查网络或服务状态。')
  }

  if (!response.ok) {
    let errType = 'http_error'
    let errMsg = `请求失败 (${response.status})`
    let extra: Record<string, string | null> | undefined
    try {
      const data = (await response.json()) as {
        error?: { type?: string; message?: string; [k: string]: unknown }
      }
      if (data?.error) {
        if (typeof data.error.type === 'string') errType = data.error.type
        if (typeof data.error.message === 'string') errMsg = data.error.message
        const rest: Record<string, string | null> = {}
        for (const [k, v] of Object.entries(data.error)) {
          if (k !== 'type' && k !== 'message' && (typeof v === 'string' || v === null)) {
            rest[k] = v
          }
        }
        if (Object.keys(rest).length > 0) extra = rest
      }
    } catch {
      /* non-JSON error body */
    }
    if (response.status === 401 && errType === 'session_required' && !skipAuthExpire) {
      sessionExpired()
    }
    throw new ApiError(response.status, errType, errMsg, extra)
  }

  if (response.status === 204) {
    return undefined as T
  }
  return (await response.json()) as T
}

function buildQuery(params: Record<string, string | number | boolean | null | undefined>): string {
  const qs = new URLSearchParams()
  for (const [key, value] of Object.entries(params)) {
    if (value !== undefined && value !== null && value !== '') {
      qs.set(key, String(value))
    }
  }
  const str = qs.toString()
  return str ? `?${str}` : ''
}

// ---- Auth & Security -------------------------------------------------------

export function getAuthSession(signal?: AbortSignal): Promise<AuthStatus> {
  return rawRequest<AuthStatus>('/api/v1/auth/session', { signal, skipAuthExpire: true })
}

export function loginWithPassword(
  username: string,
  password: string,
): Promise<AuthStatus | LoginChallenge> {
  return rawRequest<AuthStatus | LoginChallenge>('/api/v1/auth/login', {
    method: 'POST',
    body: { username, password },
    skipAuthExpire: true,
  })
}

export function verifyTotpLogin(pendingToken: string, code: string): Promise<AuthStatus> {
  return rawRequest<AuthStatus>('/api/v1/auth/totp/verify', {
    method: 'POST',
    body: { pendingToken, code },
    skipAuthExpire: true,
  })
}

export function logout(): Promise<AuthStatus> {
  return rawRequest<AuthStatus>('/api/v1/auth/logout', { method: 'POST', skipAuthExpire: true })
}

export function logoutAll(): Promise<AuthStatus> {
  return rawRequest<AuthStatus>('/api/v1/auth/logout-all', { method: 'POST', skipAuthExpire: true })
}

export function changePassword(
  currentPassword: string,
  newPassword: string,
  totpCode?: string,
): Promise<AuthStatus> {
  return rawRequest<AuthStatus>('/api/v1/auth/password', {
    method: 'POST',
    body: { currentPassword, newPassword, ...(totpCode ? { totpCode } : {}) },
  })
}

export function getActivationPreview(token: string): Promise<{
  valid: boolean
  kind?: string
  freshrssReady?: boolean
  notBefore?: string
  serverTime: string
}> {
  return rawRequest(`/api/v1/auth/activation-preview${buildQuery({ token })}`, {
    skipAuthExpire: true,
  })
}

export function activateAccount(payload: {
  token: string
  username: string
  password: string
  displayName?: string
}): Promise<AuthStatus> {
  return rawRequest<AuthStatus>('/api/v1/auth/activate', {
    method: 'POST',
    body: payload,
    skipAuthExpire: true,
  })
}

export function recoverAccountPassword(payload: {
  token: string
  newPassword: string
}): Promise<AuthStatus> {
  return rawRequest<AuthStatus>('/api/v1/auth/recover', {
    method: 'POST',
    body: payload,
    skipAuthExpire: true,
  })
}

export function getPublicRegistrationPolicy(): Promise<{ allowPublicRegistration: boolean }> {
  return rawRequest('/api/v1/auth/registration-policy', { skipAuthExpire: true })
}

export function registerPublicAccount(payload: {
  username: string
  password: string
  displayName?: string
}): Promise<AuthStatus> {
  return rawRequest<AuthStatus>('/api/v1/auth/register', {
    method: 'POST',
    body: payload,
    skipAuthExpire: true,
  })
}

export function listAuthSessions(): Promise<AuthSessionItem[]> {
  return rawRequest<AuthSessionItem[]>('/api/v1/auth/sessions')
}

export function revokeAuthSession(sessionId: string): Promise<void> {
  return rawRequest<void>(`/api/v1/auth/sessions/${encodeURIComponent(sessionId)}`, {
    method: 'DELETE',
  })
}

export function listLoginEvents(): Promise<{ items: LoginEventItem[] }> {
  return rawRequest<{ items: LoginEventItem[] }>('/api/v1/auth/login-events')
}

export function markLoginEventsSeen(ids?: number[]): Promise<{ marked: number }> {
  return rawRequest<{ marked: number }>('/api/v1/auth/login-events/seen', {
    method: 'POST',
    body: ids ? { ids } : {},
  })
}

export function getTotpStatus(): Promise<TotpStatus> {
  return rawRequest<TotpStatus>('/api/v1/auth/totp')
}

export function setupTotp(): Promise<{ secret: string; otpauthUri: string }> {
  return rawRequest('/api/v1/auth/totp/setup', { method: 'POST' })
}

export function enableTotp(code: string): Promise<{ recoveryCodes: string[] }> {
  return rawRequest('/api/v1/auth/totp/enable', { method: 'POST', body: { code } })
}

export function disableTotp(currentPassword: string, code: string): Promise<{ disabled: boolean }> {
  return rawRequest('/api/v1/auth/totp/disable', {
    method: 'POST',
    body: { currentPassword, code },
  })
}

export function listPasskeys(): Promise<PasskeyItem[]> {
  return rawRequest<PasskeyItem[]>('/api/v1/auth/passkeys')
}

export function beginPasskeyRegistration(): Promise<Record<string, unknown>> {
  return rawRequest('/api/v1/auth/passkeys/options', { method: 'POST', body: {} })
}

export function finishPasskeyRegistration(
  payload: Record<string, unknown>,
): Promise<PasskeyItem> {
  return rawRequest<PasskeyItem>('/api/v1/auth/passkeys', { method: 'POST', body: payload })
}

export function deletePasskey(
  id: string,
  currentPassword: string,
  totpCode?: string,
): Promise<void> {
  return rawRequest<void>(`/api/v1/auth/passkeys/${encodeURIComponent(id)}`, {
    method: 'DELETE',
    body: { currentPassword, ...(totpCode ? { totpCode } : {}) },
  })
}

export function beginPasskeyLogin(username?: string): Promise<Record<string, unknown>> {
  return rawRequest('/api/v1/auth/passkeys/login/options', {
    method: 'POST',
    body: { username: username || null },
    skipAuthExpire: true,
  })
}

export function finishPasskeyLogin(payload: Record<string, unknown>): Promise<AuthStatus> {
  return rawRequest<AuthStatus>('/api/v1/auth/passkeys/login', {
    method: 'POST',
    body: payload,
    skipAuthExpire: true,
  })
}

// ---- Feeds, Subscriptions, Categories & Entries ---------------------------

export function getFeeds(signal?: AbortSignal): Promise<Feed[]> {
  return rawRequest<Feed[]>('/api/v1/feeds', { signal })
}

export function getSubscriptions(signal?: AbortSignal): Promise<Subscription[]> {
  return rawRequest<Subscription[]>('/api/v1/subscriptions', { signal })
}

export function getCategories(signal?: AbortSignal): Promise<Category[]> {
  return rawRequest<Category[]>('/api/v1/categories', { signal })
}

export function createSubscription(payload: {
  feedUrl: string
  categoryId?: string | null
  title?: string | null
}): Promise<Subscription> {
  return rawRequest<Subscription>('/api/v1/subscriptions', { method: 'POST', body: payload })
}

export function updateSubscriptionCategory(
  subscriptionRef: string,
  payload: { categoryId?: string; newCategoryLabel?: string },
): Promise<void> {
  return rawRequest<void>(
    `/api/v1/subscriptions/${encodeURIComponent(subscriptionRef)}`,
    { method: 'PATCH', body: payload },
  )
}

export function deleteSubscription(subscriptionRef: string): Promise<void> {
  return rawRequest<void>(
    `/api/v1/subscriptions/${encodeURIComponent(subscriptionRef)}`,
    { method: 'DELETE' },
  )
}

export function renameCategory(categoryId: string, label: string): Promise<void> {
  const encoded = categoryId.split('/').map(encodeURIComponent).join('/')
  return rawRequest<void>(`/api/v1/categories/${encoded}`, {
    method: 'PATCH',
    body: { label },
  })
}

export function getFreshRssUi(): Promise<FreshRssUiInfo> {
  return rawRequest<FreshRssUiInfo>('/api/v1/freshrss-ui')
}

export function getFreshRssNativeUrl(): Promise<FreshRssNativeUrl> {
  return rawRequest<FreshRssNativeUrl>('/api/v1/freshrss/native-url')
}

export function getEntries(
  params: {
    view?: 'all' | 'unread' | 'starred'
    feedUrl?: string | null
    categoryId?: string | null
    cursor?: string | null
    includeHidden?: boolean
  },
  signal?: AbortSignal,
): Promise<EntryListResponse> {
  return rawRequest<EntryListResponse>(`/api/v1/entries${buildQuery(params)}`, { signal })
}

export function getEntryDetail(
  entryRef: string,
  options?: { extractOnce?: boolean; signal?: AbortSignal },
): Promise<EntryDetail> {
  const qs = options?.extractOnce ? '?extractOnce=true' : ''
  return rawRequest<EntryDetail>(
    `/api/v1/entries/${encodeURIComponent(entryRef)}${qs}`,
    { signal: options?.signal },
  )
}

export function setEntryState(
  entryRef: string,
  update: { read?: boolean; starred?: boolean },
): Promise<void> {
  return rawRequest<void>(`/api/v1/entries/${encodeURIComponent(entryRef)}/state`, {
    method: 'PATCH',
    body: update,
  })
}

export function batchMarkEntriesRead(
  entryRefs: string[],
  read = true,
): Promise<BatchMarkReadResponse> {
  return rawRequest<BatchMarkReadResponse>('/api/v1/entries/mark-read', {
    method: 'POST',
    body: { entryRefs, read },
  })
}

// ---- Read-Later Queue ------------------------------------------------------

export function getReadLaterRefs(signal?: AbortSignal): Promise<ReadLaterRefsResponse> {
  return rawRequest<ReadLaterRefsResponse>('/api/v1/read-later/refs', { signal })
}

export function listReadLater(
  params: { order?: 'newest' | 'oldest'; limit?: number; cursor?: string | null },
  signal?: AbortSignal,
): Promise<ReadLaterListResponse> {
  return rawRequest<ReadLaterListResponse>(`/api/v1/read-later${buildQuery(params)}`, { signal })
}

export function addReadLater(
  entryRef: string,
  metadata?: ReadLaterPutBody,
): Promise<ReadLaterItemView> {
  return rawRequest<ReadLaterItemView>(
    `/api/v1/read-later/${encodeURIComponent(entryRef)}`,
    { method: 'PUT', body: metadata ?? {} },
  )
}

export function removeReadLater(entryRef: string): Promise<void> {
  return rawRequest<void>(`/api/v1/read-later/${encodeURIComponent(entryRef)}`, {
    method: 'DELETE',
  })
}

// ---- Feed Filter Rules -----------------------------------------------------

export function listFeedFilterRules(feedUrl?: string): Promise<FeedFilterRuleList> {
  return rawRequest<FeedFilterRuleList>(
    `/api/v1/feed-filter-rules${buildQuery({ feedUrl })}`,
  )
}

export function createFeedFilterRule(payload: FeedFilterRuleCreate): Promise<FeedFilterRule> {
  return rawRequest<FeedFilterRule>('/api/v1/feed-filter-rules', {
    method: 'POST',
    body: payload,
  })
}

export function toggleFeedFilterRule(ruleId: string, enabled: boolean): Promise<FeedFilterRule> {
  return rawRequest<FeedFilterRule>(
    `/api/v1/feed-filter-rules/${encodeURIComponent(ruleId)}${buildQuery({ enabled })}`,
    { method: 'PATCH' },
  )
}

export function deleteFeedFilterRule(ruleId: string): Promise<void> {
  return rawRequest<void>(`/api/v1/feed-filter-rules/${encodeURIComponent(ruleId)}`, {
    method: 'DELETE',
  })
}

export function trialFeedFilterRule(
  payload: FeedFilterRuleTrial,
): Promise<FeedFilterRuleTrialResult> {
  return rawRequest<FeedFilterRuleTrialResult>('/api/v1/feed-filter-rules/trial', {
    method: 'POST',
    body: payload,
  })
}

// ---- Discovery, RSSHub & OPML ----------------------------------------------

export function previewFeedUrl(feedUrl: string): Promise<FeedPreviewResult> {
  return rawRequest<FeedPreviewResult>('/api/v1/feed-preview', {
    method: 'POST',
    body: { feedUrl },
  })
}

export function discoverWebsiteFeeds(url: string): Promise<SourceDiscoveryResponse> {
  return rawRequest<SourceDiscoveryResponse>('/api/v1/source-discovery', {
    method: 'POST',
    body: { url },
  })
}

export function getRssHubCatalog(signal?: AbortSignal): Promise<RssHubCatalog> {
  return rawRequest<RssHubCatalog>('/api/v1/rsshub/routes', { signal })
}

export function previewRssHubRoute(
  routeId: string,
  params: Record<string, string>,
): Promise<RssHubPreviewResult> {
  return rawRequest<RssHubPreviewResult>('/api/v1/rsshub/preview', {
    method: 'POST',
    body: { routeId, params },
  })
}

export function getRssHubConfig(signal?: AbortSignal): Promise<RssHubConfigView> {
  return rawRequest<RssHubConfigView>('/api/v1/rsshub/config', { signal })
}

export function patchRssHubConfig(values: Record<string, unknown>): Promise<RssHubConfigView> {
  return rawRequest<RssHubConfigView>('/api/v1/rsshub/config', {
    method: 'PATCH',
    body: { values },
  })
}

export function putRssHubSecret(key: string, value: string): Promise<void> {
  return rawRequest<void>(`/api/v1/rsshub/config/secrets/${encodeURIComponent(key)}`, {
    method: 'PUT',
    body: { value },
  })
}

export function deleteRssHubSecret(key: string): Promise<void> {
  return rawRequest<void>(`/api/v1/rsshub/config/secrets/${encodeURIComponent(key)}`, {
    method: 'DELETE',
  })
}

export function applyRssHubConfig(): Promise<void> {
  return rawRequest<void>('/api/v1/rsshub/config/apply', { method: 'POST' })
}

export function detectRssHub(): Promise<RssHubDetectResult> {
  return rawRequest<RssHubDetectResult>('/api/v1/rsshub/detect')
}

export function previewOpmlImport(content: ArrayBuffer | string): Promise<OpmlImportPreview> {
  return rawRequest<OpmlImportPreview>('/api/v1/opml/import/preview', {
    method: 'POST',
    rawBody: content,
    contentType: 'application/xml',
  })
}

export function importOpml(
  content: ArrayBuffer | string,
  selectedIndexes?: number[],
): Promise<OpmlImportResult> {
  const qs =
    selectedIndexes && selectedIndexes.length > 0
      ? buildQuery({ selected_indexes: selectedIndexes.join(',') })
      : ''
  return rawRequest<OpmlImportResult>(`/api/v1/opml/import${qs}`, {
    method: 'POST',
    rawBody: content,
    contentType: 'application/xml',
  })
}

export async function downloadOpmlExport(): Promise<string> {
  const response = await fetch('/api/v1/opml/export', { credentials: 'same-origin' })
  if (!response.ok) {
    throw new ApiError(response.status, 'export_failed', 'OPML 导出失败。')
  }
  return response.text()
}

// ---- On-Demand AI Summary, Translation & AI Settings -----------------------

export function getEntrySummary(
  entryRef: string,
  signal?: AbortSignal,
): Promise<EntrySummary> {
  return rawRequest<EntrySummary>(
    `/api/v1/entries/${encodeURIComponent(entryRef)}/summary`,
    { signal },
  )
}

export function generateEntrySummary(
  entryRef: string,
  maxChars?: number,
): Promise<EntrySummary> {
  return rawRequest<EntrySummary>(
    `/api/v1/entries/${encodeURIComponent(entryRef)}/summary`,
    { method: 'POST', body: maxChars ? { maxChars } : {} },
  )
}

export function getEntryTranslation(
  entryRef: string,
  signal?: AbortSignal,
): Promise<EntryTranslation> {
  return rawRequest<EntryTranslation>(
    `/api/v1/entries/${encodeURIComponent(entryRef)}/translation`,
    { signal },
  )
}

export function generateEntryTranslation(entryRef: string): Promise<EntryTranslation> {
  return rawRequest<EntryTranslation>(
    `/api/v1/entries/${encodeURIComponent(entryRef)}/translation`,
    { method: 'POST' },
  )
}

export function lookupTranslationSegments(
  entryRef: string,
  blocks: Array<{ index: number; text: string }>,
  signal?: AbortSignal,
): Promise<TranslationSegmentsView> {
  return rawRequest<TranslationSegmentsView>(
    `/api/v1/entries/${encodeURIComponent(entryRef)}/translation/segments/lookup`,
    { method: 'POST', body: { blocks }, signal },
  )
}

export function generateTranslationSegments(
  entryRef: string,
  blocks: Array<{ index: number; text: string }>,
  signal?: AbortSignal,
): Promise<TranslationSegmentsView> {
  return rawRequest<TranslationSegmentsView>(
    `/api/v1/entries/${encodeURIComponent(entryRef)}/translation/segments/generate`,
    { method: 'POST', body: { blocks }, signal },
  )
}

export function getAiSettings(signal?: AbortSignal): Promise<AiSettingsView> {
  return rawRequest<AiSettingsView>('/api/v1/settings/ai', { signal })
}

export function putAiSettings(update: AiSettingsUpdate): Promise<AiSettingsView> {
  return rawRequest<AiSettingsView>('/api/v1/settings/ai', {
    method: 'PUT',
    body: update,
  })
}

export function putDefaultAiKey(value: string): Promise<void> {
  return rawRequest<void>('/api/v1/settings/ai/key', {
    method: 'PUT',
    body: { value },
  })
}

export function deleteDefaultAiKey(): Promise<void> {
  return rawRequest<void>('/api/v1/settings/ai/key', { method: 'DELETE' })
}

export function listAiProfiles(signal?: AbortSignal): Promise<AiProfile[]> {
  return rawRequest<AiProfile[]>('/api/v1/settings/ai/profiles', { signal })
}

export function createAiProfile(payload: {
  label: string
  baseUrl?: string
  model?: string
  enabled?: boolean
  provider?: 'openai_compatible' | 'gemini'
}): Promise<AiProfile> {
  return rawRequest<AiProfile>('/api/v1/settings/ai/profiles', {
    method: 'POST',
    body: payload,
  })
}

export function updateAiProfile(
  profileId: string,
  payload: Partial<{
    label: string
    baseUrl: string
    model: string
    enabled: boolean
    provider: 'openai_compatible' | 'gemini'
  }>,
): Promise<AiProfile> {
  return rawRequest<AiProfile>(
    `/api/v1/settings/ai/profiles/${encodeURIComponent(profileId)}`,
    { method: 'PATCH', body: payload },
  )
}

export function deleteAiProfile(profileId: string): Promise<void> {
  return rawRequest<void>(
    `/api/v1/settings/ai/profiles/${encodeURIComponent(profileId)}`,
    { method: 'DELETE' },
  )
}

export function putAiProfileSecret(profileId: string, value: string): Promise<void> {
  return rawRequest<void>(
    `/api/v1/settings/ai/profiles/${encodeURIComponent(profileId)}/secret`,
    { method: 'PUT', body: { value } },
  )
}

export function deleteAiProfileSecret(profileId: string): Promise<void> {
  return rawRequest<void>(
    `/api/v1/settings/ai/profiles/${encodeURIComponent(profileId)}/secret`,
    { method: 'DELETE' },
  )
}

export function putAiPurposes(purposes: {
  summary?: string
  translation?: string
  chat?: string
}): Promise<Record<string, string>> {
  return rawRequest<Record<string, string>>('/api/v1/settings/ai/purposes', {
    method: 'PUT',
    body: purposes,
  })
}

// ---- Portable Settings, Search, Bookmarks & Clips --------------------------

export function getPortableSettings(signal?: AbortSignal): Promise<AppSettingsView> {
  return rawRequest<AppSettingsView>('/api/v1/settings', { signal })
}

export function patchPortableSettings(
  patch: Record<string, unknown>,
): Promise<AppSettingsView> {
  return rawRequest<AppSettingsView>('/api/v1/settings', {
    method: 'PATCH',
    body: patch,
  })
}

export function resetPortableSettings(): Promise<void> {
  return rawRequest<void>('/api/v1/settings', { method: 'DELETE' })
}

export function searchGlobal(
  params: {
    q: string
    cursor?: string | null
    libraryCursor?: string | null
    limit?: number
    feedUrl?: string | null
    categoryId?: string | null
    state?: 'unread' | null
    favorite?: boolean
  },
  signal?: AbortSignal,
): Promise<SearchResponse> {
  return rawRequest<SearchResponse>(`/api/v1/search${buildQuery(params)}`, { signal })
}

export function getSearchStatus(signal?: AbortSignal): Promise<SearchIndexInfo> {
  return rawRequest<SearchIndexInfo>('/api/v1/search/status', { signal })
}

export function rebuildSearchIndex(): Promise<SearchRebuildResult> {
  return rawRequest<SearchRebuildResult>('/api/v1/search/rebuild', { method: 'POST' })
}

export function listBookmarks(
  params: { cursor?: string | null; limit?: number; q?: string | null },
  signal?: AbortSignal,
): Promise<BookmarkListResponse> {
  return rawRequest<BookmarkListResponse>(
    `/api/v1/library/bookmarks${buildQuery(params)}`,
    { signal },
  )
}

export function createBookmark(payload: BookmarkCreate): Promise<Bookmark> {
  return rawRequest<Bookmark>('/api/v1/library/bookmarks', {
    method: 'POST',
    body: payload,
  })
}

export function updateBookmark(uuid: string, payload: BookmarkUpdate): Promise<Bookmark> {
  return rawRequest<Bookmark>(
    `/api/v1/library/bookmarks/${encodeURIComponent(uuid)}`,
    { method: 'PATCH', body: payload },
  )
}

export function deleteBookmark(uuid: string): Promise<void> {
  return rawRequest<void>(`/api/v1/library/bookmarks/${encodeURIComponent(uuid)}`, {
    method: 'DELETE',
  })
}

export function importBookmarksHtml(html: string | ArrayBuffer): Promise<BookmarkImportResult> {
  return rawRequest<BookmarkImportResult>('/api/v1/library/bookmarks/import', {
    method: 'POST',
    rawBody: html,
    contentType: 'text/html; charset=utf-8',
  })
}

export async function downloadBookmarksHtml(): Promise<string> {
  const response = await fetch('/api/v1/library/bookmarks/export.html', {
    credentials: 'same-origin',
  })
  if (!response.ok) {
    throw new ApiError(response.status, 'export_failed', '书签导出失败。')
  }
  return response.text()
}

export function listClips(
  params: { cursor?: string | null; limit?: number },
  signal?: AbortSignal,
): Promise<ClipListResponse> {
  return rawRequest<ClipListResponse>(`/api/v1/library/clips${buildQuery(params)}`, { signal })
}

export function getClipDetail(uuid: string, signal?: AbortSignal): Promise<ClipDetail> {
  return rawRequest<ClipDetail>(`/api/v1/library/clips/${encodeURIComponent(uuid)}`, { signal })
}

export function previewClipUrl(url: string): Promise<ClipFetchArticleResult> {
  return rawRequest<ClipFetchArticleResult>('/api/v1/library/clips/fetch', {
    method: 'POST',
    body: { url },
  })
}

export function createClipFromUrl(
  url: string,
  finalUrl?: string,
): Promise<ClipDetail> {
  return rawRequest<ClipDetail>('/api/v1/library/clips', {
    method: 'POST',
    body: { url, ...(finalUrl ? { finalUrl } : {}) },
  })
}

export function deleteClip(uuid: string): Promise<void> {
  return rawRequest<void>(`/api/v1/library/clips/${encodeURIComponent(uuid)}`, {
    method: 'DELETE',
  })
}

export function extractLibraryUuid(ref: string): string {
  return ref.startsWith('library:') ? ref.slice('library:'.length) : ref
}

export type { Clip }

// ---- Operations, Version & Backup/Restore ----------------------------------

export function getApiVersion(signal?: AbortSignal): Promise<ApiVersionInfo> {
  return rawRequest<ApiVersionInfo>('/api/v1/version', { signal })
}

export function getOperationsStatus(signal?: AbortSignal): Promise<OperationsStatus> {
  return rawRequest<OperationsStatus>('/api/v1/operations/status', { signal })
}

export function getBackupCapabilities(signal?: AbortSignal): Promise<BackupCapabilities> {
  return rawRequest<BackupCapabilities>('/api/v1/backups/capabilities', { signal })
}

export function listBackups(signal?: AbortSignal): Promise<BackupJob[]> {
  return rawRequest<BackupJob[]>('/api/v1/backups', { signal })
}

export function createBackupJob(
  target: 'local' | 'webdav' = 'local',
  include?: BackupScopeInclude,
): Promise<BackupJob> {
  return rawRequest<BackupJob>('/api/v1/backups', {
    method: 'POST',
    body: { target, ...(include ? { include } : {}) },
  })
}

export function previewBackupScope(include?: BackupScopeInclude): Promise<BackupScopePreview> {
  return rawRequest<BackupScopePreview>('/api/v1/backups/preview-scope', {
    method: 'POST',
    body: include ? { include } : {},
  })
}

export function verifyBackupPackage(payload: {
  source: 'local' | 'remote'
  jobId?: string
  fileName?: string
}): Promise<BackupVerifyReport> {
  return rawRequest<BackupVerifyReport>('/api/v1/backups/verify', {
    method: 'POST',
    body: payload,
  })
}

export function getWebDavSettings(signal?: AbortSignal): Promise<WebDavSettingsView> {
  return rawRequest<WebDavSettingsView>('/api/v1/backups/webdav', { signal })
}

export function putWebDavSettings(payload: {
  serverUrl?: string
  username?: string
  password?: string
  remoteDir?: string
  tlsVerify?: boolean
  clearPassword?: boolean
}): Promise<WebDavSettingsView> {
  return rawRequest<WebDavSettingsView>('/api/v1/backups/webdav', {
    method: 'PUT',
    body: payload,
  })
}

export function testWebDavConnection(): Promise<WebDavTestResult> {
  return rawRequest<WebDavTestResult>('/api/v1/backups/webdav/test', { method: 'POST' })
}

export function listRemoteBackups(): Promise<RemoteBackupsResponse> {
  return rawRequest<RemoteBackupsResponse>('/api/v1/backups/remote')
}

export function previewRestorePackage(payload: {
  source: 'local' | 'remote'
  jobId?: string
  fileName?: string
}): Promise<RestorePreview> {
  return rawRequest<RestorePreview>('/api/v1/restore/preview', {
    method: 'POST',
    body: payload,
  })
}

export function executeRestorePackage(payload: {
  restoreSessionId: string
  confirmation: string
  decisions?: Record<string, string>
}): Promise<RestoreResult> {
  return rawRequest<RestoreResult>('/api/v1/restore', {
    method: 'POST',
    body: payload,
  })
}

// ---- Admin Console ---------------------------------------------------------

export function mintAdminStepUpToken(
  password: string,
  operation: string | null,
  targetUserId: string | null,
): Promise<{ token: string; expiresInMinutes: number; header: string }> {
  return rawRequest('/api/v1/admin/step-up', {
    method: 'POST',
    body: {
      password,
      operation: operation ?? 'user_paused',
      targetUserId: targetUserId ?? 'unknown',
    },
  })
}

export function listAdminUsers(): Promise<AdminUser[]> {
  return rawRequest<AdminUser[]>('/api/v1/admin/users')
}

export function pauseAdminUser(userId: string): Promise<{ id: string; status: string }> {
  return rawRequest(`/api/v1/admin/users/${encodeURIComponent(userId)}/pause`, {
    method: 'POST',
  })
}

export function resumeAdminUser(userId: string): Promise<{ id: string; status: string }> {
  return rawRequest(`/api/v1/admin/users/${encodeURIComponent(userId)}/resume`, {
    method: 'POST',
  })
}

export function setAdminUserRole(
  userId: string,
  role: 'member' | 'admin',
): Promise<{ id: string; role: string }> {
  return rawRequest(`/api/v1/admin/users/${encodeURIComponent(userId)}/role`, {
    method: 'POST',
    body: { role },
  })
}

export function revokeAdminUserSessions(userId: string): Promise<{ sessionsRevoked: boolean }> {
  return rawRequest(`/api/v1/admin/users/${encodeURIComponent(userId)}/revoke-sessions`, {
    method: 'POST',
  })
}

export function resetAdminUserPassword(
  userId: string,
): Promise<{ id: string; recoveryToken: string; invite: AdminInvite }> {
  return rawRequest(`/api/v1/admin/users/${encodeURIComponent(userId)}/reset-password`, {
    method: 'POST',
  })
}

export function listAdminInvites(): Promise<AdminInvite[]> {
  return rawRequest<AdminInvite[]>('/api/v1/admin/invites')
}

export function createAdminInvite(payload: {
  label?: string
  ttlHours?: number
  kind?: 'signup' | 'recovery'
  targetUsername?: string
  holdPool?: boolean
  force?: boolean
}): Promise<AdminInviteCreated> {
  return rawRequest<AdminInviteCreated>('/api/v1/admin/invites', {
    method: 'POST',
    body: payload,
  })
}

export function revokeAdminInvite(inviteId: string): Promise<{ revoked: boolean }> {
  return rawRequest(`/api/v1/admin/invites/${encodeURIComponent(inviteId)}`, {
    method: 'DELETE',
  })
}

export function listInviteSchemes(): Promise<InviteScheme[]> {
  return rawRequest<InviteScheme[]>('/api/v1/admin/invite-schemes')
}

export function createInviteScheme(payload: {
  name: string
  ttlHours?: number
  initialSourceUrls?: string[]
  freshrssPoolHold?: boolean
  quotaNote?: string
}): Promise<InviteScheme> {
  return rawRequest<InviteScheme>('/api/v1/admin/invite-schemes', {
    method: 'POST',
    body: payload,
  })
}

export function deleteInviteScheme(schemeId: string): Promise<{ deleted: boolean }> {
  return rawRequest(`/api/v1/admin/invite-schemes/${encodeURIComponent(schemeId)}`, {
    method: 'DELETE',
  })
}

export function getFreshRssPool(): Promise<AdminPoolStatus> {
  return rawRequest<AdminPoolStatus>('/api/v1/admin/pool')
}

export function registerFreshRssPool(payload: {
  freshrssUsername: string
  freshrssBaseUrl: string
  apiPassword: string
  publicUrl?: string
}): Promise<Record<string, unknown>> {
  return rawRequest('/api/v1/admin/pool', { method: 'POST', body: payload })
}

export function getAdminSystem(): Promise<AdminSystemStatus> {
  return rawRequest<AdminSystemStatus>('/api/v1/admin/system')
}

export function listAdminAudit(limit = 80): Promise<AdminAuditEntry[]> {
  return rawRequest<AdminAuditEntry[]>(`/api/v1/admin/audit?limit=${limit}`)
}

export function getRegistrationPolicy(): Promise<RegistrationPolicyView> {
  return rawRequest<RegistrationPolicyView>('/api/v1/admin/registration-policy')
}

export function updateRegistrationPolicy(
  allowPublicRegistration: boolean,
): Promise<RegistrationPolicyView> {
  return rawRequest<RegistrationPolicyView>('/api/v1/admin/registration-policy', {
    method: 'PUT',
    body: { allowPublicRegistration },
  })
}
