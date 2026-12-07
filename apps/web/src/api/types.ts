/** Authoritative LumiRSS Web API Types (derived from OpenAPI `schema.ts`). */

import type { components } from './generated/schema'

type S = components['schemas']

export type ApiVersionInfo = S['ApiVersionInfo']
export type AuthStatus = S['AuthStatus']
export type LoginChallenge = S['LoginChallenge']
export type LoginRequest = S['LoginRequest']
export type PasswordChangeRequest = S['PasswordChangeRequest']
export type ActivationSourceResult = S['ActivationSourceResult']

export type Feed = S['Feed']
export type FeedCategory = S['FeedCategory']
export type Category = S['Category']
export type Subscription = S['Subscription']
export type FreshRssUiInfo = S['FreshRssUiInfo']
export type FreshRssNativeUrl = S['FreshRssNativeUrl']

export type EntryListItem = S['EntryListItem']
export type EntryListResponse = S['EntryListResponse']
export type EntryDetail = S['EntryDetail']
export type EntryEnclosure = S['EntryEnclosure']
export type BatchMarkReadRequest = S['BatchMarkReadRequest']
export type BatchMarkReadResponse = S['BatchMarkReadResponse']

export type ReadLaterItemView = S['ReadLaterItemView']
export type ReadLaterListResponse = S['ReadLaterListResponse']
export type ReadLaterRefsResponse = S['ReadLaterRefsResponse']
export type ReadLaterPutBody = S['ReadLaterPutBody']

export type FeedFilterRule = S['FeedFilterRule']
export type FeedFilterRuleList = S['FeedFilterRuleList']
export type FeedFilterRuleCreate = S['FeedFilterRuleCreate']
export type FeedFilterRuleTrial = S['FeedFilterRuleTrial']
export type FeedFilterRuleTrialResult = S['FeedFilterRuleTrialResult']

export type FeedPreviewResult = S['FeedPreviewResult']
export type DiscoveryCandidate = S['DiscoveryCandidate']
export type SourceDiscoveryResponse = S['SourceDiscoveryResponse']

export type RssHubRoute = S['RssHubRoute']
export type RssHubParameter = S['RssHubParameter']
export type RssHubCatalog = S['RssHubCatalog']
export type RssHubPreviewResult = S['RssHubPreviewResult']
export type RssHubConfigView = S['RssHubConfigView']
export type RssHubConfigGroup = S['RssHubConfigGroup']
export type RssHubConfigItem = S['RssHubConfigItem']
export type RssHubDetectResult = S['RssHubDetectResult']

export type OpmlImportPreview = S['OpmlImportPreview']
export type OpmlImportResult = S['OpmlImportResult']

export type AiSettingsView = S['AiSettingsView']
export type AiSettingsUpdate = S['AiSettingsUpdate']
export type AiProfile = S['AiProfile']
export type AiPurposeStatus = S['AiPurposeStatus']
export type EntrySummary = S['EntrySummary']
export type EntryTranslation = S['EntryTranslation']
export type TranslationSegmentState = S['TranslationSegmentState']
export type TranslationSegmentsView = S['TranslationSegmentsView']

export type AppSettingsView = S['AppSettingsView']
export type OperationsStatus = S['OperationsStatus']

export type BackupJob = S['BackupJob']
export type BackupCapabilities = S['BackupCapabilities']
export type BackupScopeInclude = S['BackupScopeInclude']
export type BackupScopePreview = S['BackupScopePreview']
export type BackupVerifyReport = S['BackupVerifyReport']
export type RemoteBackupsResponse = S['RemoteBackupsResponse']
export type RestorePreview = S['RestorePreview']
export type RestoreResult = S['RestoreResult']
export type WebDavSettingsView = S['WebDavSettingsView']
export type WebDavTestResult = S['WebDavTestResult']

export type SearchItem = S['SearchItem']
export type SearchIndexInfo = S['SearchIndexInfo']
export type LibrarySearchItem = S['LibrarySearchItem']
export type SearchResponse = S['SearchResponse']
export type SearchRebuildResult = S['SearchRebuildResult']

export type Bookmark = S['Bookmark']
export type BookmarkCreate = S['BookmarkCreate']
export type BookmarkUpdate = S['BookmarkUpdate']
export type BookmarkListResponse = S['BookmarkListResponse']
export type BookmarkImportResult = S['BookmarkImportResult']

export type Clip = S['Clip']
export type ClipDetail = S['ClipDetail']
export type ClipListResponse = S['ClipListResponse']
export type ClipFetchArticleResult = S['ClipFetchArticleResult']

// Admin & Security Console View Shapes
export interface AuthSessionItem {
  id: string
  createdAt: string
  expiresAt: string
  lastSeenAt: string | null
  userAgent: string | null
  current: boolean
}

export interface LoginEventItem {
  id: number
  kind: 'login' | 'new_device'
  userAgent: string | null
  createdAt: string
  seenAt: string | null
}

export interface TotpStatus {
  enabled: boolean
  recoveryCodesRemaining: number
}

export interface PasskeyItem {
  id: string
  label: string
  createdAt: string
  lastUsedAt: string | null
}

export interface AdminUser {
  id: string
  username: string
  displayName: string | null
  role: 'owner' | 'admin' | 'member'
  status: 'active' | 'paused'
  createdAt: string
  lastLoginAt: string | null
  schemeId: string | null
  schemeName: string | null
}

export interface AdminInvite {
  id: string
  kind: 'signup' | 'recovery'
  label: string | null
  createdBy: string
  createdAt: string
  notBefore: string | null
  expiresAt: string | null
  usedAt: string | null
  usedBy: string | null
  revokedAt: string | null
  targetUser: string | null
  schemeId: string | null
  heldPoolAccount: string | null
}

export interface AdminInviteCreated {
  token: string
  invite: AdminInvite
}

export interface InviteScheme {
  id: string
  name: string
  ttlHours: number
  initialSourceUrls: string[]
  freshrssPoolHold: boolean
  quotaNote: string | null
  createdAt: number
}

export interface AdminPoolStatus {
  ready: number
  held: number
  assigned: number
  members: Array<{
    id: string
    username: string
    bound: boolean
    boundTo: string | null
  }>
}

export interface AdminSystemStatus {
  version: string
  commit: string
  python: string
  apiVersion: number
  uptimeS: number | null
  uptimeCheckedAt: string
  process: {
    rssBytes: number | null
    peakRssBytes: number | null
    cpuTimeS: number | null
  }
  counts: {
    users: number
    activeUsers: number
    invites: number
    freshrssPoolReady: number
    freshrssPoolAssigned: number
    sessions: number
    feeds: number
    entriesIndexed: number
    libraryItems: number
  }
  services: Array<{
    name: string
    configured: boolean
    status: string
    latencyMs: number | null
    checkedAt: string | null
    stale: boolean
  }>
  tasks: Array<{
    name: string
    enabled: boolean
    state: string
    lastRunAt: string | null
  }>
}

export interface AdminAuditEntry {
  id: number
  at: string
  actor: string
  action: string
  objectType: string
  objectId: string
  outcome: string
  detail: string | null
}

export interface RegistrationPolicyView {
  allowPublicRegistration: boolean
  updatedAt?: string | null
  updatedBy?: string | null
}
