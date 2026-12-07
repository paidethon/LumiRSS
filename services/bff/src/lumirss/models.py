"""LumiRSS BFF API request & response models (SSOT for OpenAPI & Web/iOS codegen)."""

from typing import Literal

from pydantic import BaseModel, ConfigDict, Field

from lumirss.app_settings import PortableSettings

# ---------------------------------------------------------------------------
# Entries & Feed Filter Rules
# ---------------------------------------------------------------------------


class EntryHiddenByRule(BaseModel):
    ruleId: str
    reason: str


class EntryListItem(BaseModel):
    entryRef: str
    title: str
    feedTitle: str
    author: str | None = None
    url: str | None = None
    publishedAt: str | None = None
    read: bool
    starred: bool
    feedUrl: str | None = None
    snippet: str | None = None
    hiddenByRule: EntryHiddenByRule | None = None
    coverUrl: str | None = None
    timeCredibility: str | None = None


class EntryPage(BaseModel):
    items: list[EntryListItem]
    upstreamContinuation: str | None


class EntryListResponse(BaseModel):
    items: list[EntryListItem]
    nextCursor: str | None
    filteredCount: int | None = None


class BatchMarkReadRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    entryRefs: list[str] = Field(min_length=1, max_length=500)
    read: bool = Field(default=True, strict=True)


class BatchMarkReadResponse(BaseModel):
    updated: int


class FeedFilterRule(BaseModel):
    id: str
    feedUrl: str
    field: str
    op: str
    value: str
    enabled: bool
    createdAt: str


class FeedFilterRuleList(BaseModel):
    items: list[FeedFilterRule]


class FeedFilterRuleCreate(BaseModel):
    model_config = ConfigDict(extra="forbid")

    feedUrl: str
    field: str
    op: str
    value: str
    enabled: bool = True


class FeedFilterRuleTrial(BaseModel):
    model_config = ConfigDict(extra="forbid")

    feedUrl: str | None = None
    sampleTitle: str = Field(min_length=1, max_length=2000)
    sampleAuthor: str | None = None


class FeedFilterRuleTrialResult(BaseModel):
    matched: bool
    ruleId: str | None = None
    reason: str | None = None


class EntryEnclosure(BaseModel):
    href: str
    type: str | None = None


class EntryDetail(BaseModel):
    entryRef: str
    title: str
    feedTitle: str
    author: str | None = None
    url: str | None = None
    publishedAt: str | None = None
    crawledAt: str | None = None
    read: bool
    starred: bool
    contentText: str
    contentHtml: str | None = None
    feedUrl: str | None = None
    extractPolicy: str | None = None
    extractionFailed: bool | None = None
    enclosure: list[EntryEnclosure] = Field(default_factory=list)


# ---------------------------------------------------------------------------
# Read-Later Queue
# ---------------------------------------------------------------------------


class ReadLaterItemView(BaseModel):
    entryRef: str
    title: str
    feedTitle: str
    feedUrl: str | None = None
    url: str | None = None
    author: str | None = None
    publishedAt: str | None = None
    snippet: str | None = None
    read: bool
    starred: bool
    addedAt: str


class ReadLaterListResponse(BaseModel):
    items: list[ReadLaterItemView]
    nextCursor: str | None = None


class ReadLaterRefsResponse(BaseModel):
    refs: list[str]


# ---------------------------------------------------------------------------
# On-Demand AI Summary & Translation
# ---------------------------------------------------------------------------


class EntrySummary(BaseModel):
    status: Literal["not_generated", "generating", "success", "failed"]
    summary: str | None = None
    provider: str | None = None
    model: str | None = None
    promptVersion: str | None = None
    language: str | None = None
    generatedAt: str | None = None
    failureType: str | None = None
    cached: bool
    inputChars: int | None = None
    truncated: bool = False


class EntryTranslation(BaseModel):
    status: Literal["not_generated", "generating", "success", "failed"]
    translatedTitle: str | None = None
    translatedText: str | None = None
    provider: str | None = None
    model: str | None = None
    promptVersion: str | None = None
    targetLanguage: str | None = None
    generatedAt: str | None = None
    failureType: str | None = None
    cached: bool


class TranslationSegmentState(BaseModel):
    index: int
    status: Literal["success", "failed", "not_generated"]
    translatedText: str | None = None
    failureType: str | None = None
    cached: bool = False


class TranslationSegmentsView(BaseModel):
    engine: str
    targetLanguage: str
    segments: list[TranslationSegmentState] = Field(default_factory=list)


# ---------------------------------------------------------------------------
# Health, Version & Operations
# ---------------------------------------------------------------------------


class HealthStatus(BaseModel):
    status: str


class ComponentError(BaseModel):
    type: str


class ReadinessComponentDetail(BaseModel):
    status: str
    latencyMs: int | None = None
    lastCheckedAt: str | None = None
    error: ComponentError | None = None
    schemaVersion: int | None = None


class ReadinessLumi(BaseModel):
    status: str


class ReadinessComponents(BaseModel):
    lumi: ReadinessLumi
    sqlite: ReadinessComponentDetail
    freshrss: str
    rsshub: str


class ReadinessResponse(BaseModel):
    status: Literal["ok", "unavailable"]
    components: ReadinessComponents


class ApiVersionInfo(BaseModel):
    version: str
    commit: str
    apiVersion: int


class OperationsLumiStatus(BaseModel):
    status: str
    version: str


class OperationsSqliteStatus(BaseModel):
    status: str
    schemaVersion: int | None = None
    latencyMs: int | None = None
    lastCheckedAt: str | None = None
    error: ComponentError | None = None


class OperationsComponentStatus(BaseModel):
    status: str
    configured: bool
    latencyMs: int | None = None
    lastCheckedAt: str | None = None
    error: ComponentError | None = None


class OperationsRssHubStatus(OperationsComponentStatus):
    restartRequired: bool
    pendingConfigCount: int


class BackupJobSummary(BaseModel):
    model_config = ConfigDict(extra="allow")

    filename: str | None = None
    target: str | None = None
    sizeBytes: int | None = None
    components: list[str] | None = None
    fileCount: int | None = None
    remotePath: str | None = None
    localPath: str | None = None


class BackupJob(BaseModel):
    id: str
    type: Literal["full", "safety", "restore"]
    status: Literal["queued", "running", "succeeded", "failed", "interrupted"]
    stage: str | None = None
    target: str | None = None
    createdAt: str
    startedAt: str | None = None
    finishedAt: str | None = None
    summary: BackupJobSummary | None = None
    safeError: str | None = None


class OperationsBackupStatus(BaseModel):
    webdavConfigured: bool
    lastBackup: BackupJob | None = None


class OperationsStatus(BaseModel):
    lumi: OperationsLumiStatus
    sqlite: OperationsSqliteStatus
    freshrss: OperationsComponentStatus
    rsshub: OperationsRssHubStatus
    backup: OperationsBackupStatus


# ---------------------------------------------------------------------------
# Feeds, Categories, Subscriptions, Discovery, RSSHub & OPML
# ---------------------------------------------------------------------------


class FeedCategory(BaseModel):
    id: str
    label: str


class Feed(BaseModel):
    title: str
    feedUrl: str
    category: FeedCategory | None = None


class Category(BaseModel):
    id: str
    label: str


class Subscription(BaseModel):
    subscriptionRef: str
    title: str
    feedUrl: str
    category: FeedCategory | None = None


class FreshRssUiInfo(BaseModel):
    url: str | None = None


class FreshRssNativeUrl(BaseModel):
    origin: str
    username: str


class EncodingInspection(BaseModel):
    declared: str | None = None
    declaredMethod: str | None = None
    detected: str | None = None
    detectedMethod: str | None = None
    utf8Valid: bool = True
    mojibakeRisk: bool = False
    sample: str | None = None
    bodyBytes: int = 0


class RedirectHop(BaseModel):
    url: str
    status: int | None = None
    final: bool = False


class FeedPreviewResult(BaseModel):
    title: str
    feedUrl: str
    siteUrl: str | None = None
    description: str | None = None
    format: Literal["rss", "atom"]
    alreadySubscribed: bool
    encodingInspection: EncodingInspection | None = None
    redirectChain: list[RedirectHop] | None = None


class DiscoveryCandidate(BaseModel):
    feedUrl: str
    title: str | None = None
    source: Literal["declared", "probed"]
    format: Literal["rss", "atom"] | None = None


class SourceDiscoveryResponse(BaseModel):
    candidates: list[DiscoveryCandidate]


class RssHubParameter(BaseModel):
    key: str
    label: str
    required: bool
    pattern: str
    example: str
    help: str


class RssHubRequires(BaseModel):
    login: bool | None = None
    cookies: bool | None = None
    render: bool | None = None
    extraService: bool | None = None


class RssHubRoute(BaseModel):
    id: str
    title: str
    description: str
    pathTemplate: str
    parameters: list[RssHubParameter]
    requires: RssHubRequires | None = None


class RssHubCatalog(BaseModel):
    configured: bool
    routes: list[RssHubRoute]


class RssHubCacheInfo(BaseModel):
    ageS: float
    fresh: bool


class RssHubPreviewResult(FeedPreviewResult):
    routeKey: str
    cache: RssHubCacheInfo
    requires: RssHubRequires | None = None
    zeroEntryHint: str | None = None


class RssHubConfigItem(BaseModel):
    key: str
    label: str
    description: str
    group: str
    type: Literal["int", "bool", "string", "enum", "secret"]
    default: int | str | bool
    editable: bool
    secret: bool
    restartRequired: bool
    options: list[str] | None = None
    value: int | str | bool | None = None
    configured: bool | None = None


class RssHubConfigGroup(BaseModel):
    id: str
    label: str
    items: list[RssHubConfigItem]


class RssHubConfigView(BaseModel):
    schemaVersion: int
    configured: bool
    pendingCount: int
    pendingSecrets: bool
    groups: list[RssHubConfigGroup]


class OpmlImportPreviewCategory(BaseModel):
    label: str
    feedCount: int


class OpmlImportPreviewItem(BaseModel):
    index: int
    title: str = ""
    xmlUrl: str
    category: str | None = None
    status: str
    note: str | None = None


class OpmlImportPreview(BaseModel):
    totalFeeds: int
    newFeeds: int
    duplicates: int
    invalidEntries: int
    categories: list[OpmlImportPreviewCategory]
    items: list[OpmlImportPreviewItem] = Field(default_factory=list)


class OpmlImportAdded(BaseModel):
    feedUrl: str
    title: str
    categoryLabel: str | None = None
    categoryApplied: bool


class OpmlImportDuplicate(BaseModel):
    feedUrl: str
    title: str


class OpmlImportFailed(BaseModel):
    feedUrl: str
    title: str
    error: str


class OpmlImportSkipped(BaseModel):
    feedUrl: str
    title: str
    reason: str


class OpmlImportResult(BaseModel):
    added: list[OpmlImportAdded]
    duplicates: list[OpmlImportDuplicate]
    failed: list[OpmlImportFailed]
    skipped: list[OpmlImportSkipped] = Field(default_factory=list)
    categoriesCreated: list[str]


# ---------------------------------------------------------------------------
# Multi-Account Session Authentication
# ---------------------------------------------------------------------------


class LoginRequest(BaseModel):
    username: str | None = Field(default=None, min_length=1, max_length=64)
    password: str = Field(min_length=1, max_length=256)


class PasswordChangeRequest(BaseModel):
    currentPassword: str = Field(min_length=1, max_length=256)
    newPassword: str = Field(min_length=1, max_length=256)
    totpCode: str | None = Field(default=None, max_length=64)


class LoginChallenge(BaseModel):
    totpRequired: Literal[True]
    pendingToken: str


class ActivationSourceResult(BaseModel):
    url: str
    ok: bool
    error: str | None = None


class AuthStatus(BaseModel):
    authenticated: bool
    mode: Literal["basic", "session"] = "session"
    expiresAt: str | None = None
    userId: str | None = None
    username: str | None = None
    role: Literal["owner", "admin", "member"] | None = None
    initialSources: list[ActivationSourceResult] | None = None
    newDevice: bool | None = None


# ---------------------------------------------------------------------------
# AI Settings & Portable App Settings
# ---------------------------------------------------------------------------


class AiPurposeStatus(BaseModel):
    profileId: str
    source: Literal["default", "profile"]
    profileLabel: str | None = None
    baseUrl: str
    model: str
    keyConfigured: bool
    keySource: Literal["profile_secret", "default_secret", "env", "missing"]
    configured: bool


class AiSettingsView(BaseModel):
    provider: Literal["openai_compatible"]
    baseUrl: str
    model: str
    summaryLanguage: Literal["zh-CN", "en"]
    translationLanguage: Literal["zh-CN", "en"]
    translationEngine: Literal["ai", "browser"]
    configured: bool
    envKeyConfigured: bool
    defaultKeyConfigured: bool
    purposes: dict[str, str]
    purposeStatus: dict[str, AiPurposeStatus]
    quotaWindow: Literal["", "day", "month"] = ""
    quotaMaxCalls: int = 0


class AiProfile(BaseModel):
    id: str
    label: str
    provider: Literal["openai_compatible", "gemini"]
    baseUrl: str
    model: str
    enabled: bool
    keyConfigured: bool
    createdAt: str
    updatedAt: str


class AppSettingsView(PortableSettings):
    stored: bool
    revision: int
    storedKeys: list[str] = Field(default_factory=list)


# ---------------------------------------------------------------------------
# Backup, WebDAV & Restore
# ---------------------------------------------------------------------------


class WebDavSettingsView(BaseModel):
    configured: bool
    serverUrl: str
    username: str
    remoteDir: str
    tlsVerify: bool
    passwordConfigured: bool


class WebDavTestResult(BaseModel):
    status: Literal["ok", "failed"]
    message: str | None = None


class RemoteBackup(BaseModel):
    fileName: str
    sizeBytes: int


class RemoteBackupsResponse(BaseModel):
    backups: list[RemoteBackup]


class FreshrssDataBackupCapability(BaseModel):
    available: bool
    reasonCode: str | None = None
    reason: str | None = None
    fileCount: int | None = None
    sqliteFileCount: int | None = None
    dbType: str | None = None


class BackupCapabilities(BaseModel):
    fullBackupReady: bool
    includes: list[str]
    lumiDatabaseAvailable: bool
    freshrssData: FreshrssDataBackupCapability


class RestorePreviewFile(BaseModel):
    model_config = ConfigDict(extra="allow")

    path: str
    size: int
    sha256: str


class RestoreConflictItem(BaseModel):
    path: str
    component: str
    exists: bool
    differs: bool = False


class RestorePreview(BaseModel):
    restoreSessionId: str
    fileName: str | None = None
    createdAt: str | None = None
    lumiVersion: str | None = None
    lumiDbSchemaVersion: int
    currentDbSchemaVersion: int
    compatible: bool
    components: list[str] = Field(default_factory=list)
    files: list[RestorePreviewFile] = Field(default_factory=list)
    excludedSecrets: list[str] = Field(default_factory=list)
    secretConfigured: bool
    conflicts: list[RestoreConflictItem] = Field(default_factory=list)


class RestoreHealth(BaseModel):
    sqlite: Literal["healthy", "unavailable"]


class RestoreDecisionLog(BaseModel):
    restored: int = 0
    skipped: int = 0
    overwritten: int = 0
    samples: list[dict] = Field(default_factory=list)


class RestoreResult(BaseModel):
    lumiRestored: bool
    freshrss: Literal["not_included", "offline_restore_required"]
    safetyBackupId: str | None = None
    freshrssStagedAt: str | None = None
    health: RestoreHealth
    decisions: RestoreDecisionLog | None = None


class BackupScopeInclude(BaseModel):
    bookmarks: bool = True
    clips: bool = True
    readLater: bool = True
    settings: bool = True
    sourceConfig: bool = True


class BackupScopeComponent(BaseModel):
    component: str
    included: bool
    count: int


class BackupScopePreview(BaseModel):
    scope: BackupScopeInclude
    components: list[BackupScopeComponent] = Field(default_factory=list)
    alwaysExcluded: list[str] = Field(default_factory=list)


class BackupVerifyFindings(BaseModel):
    checksumOk: bool
    manifestCountsMatch: bool
    readable: bool
    versionCompatible: bool


class BackupVerifyIssues(BaseModel):
    corruptFile: list[str] = Field(default_factory=list)
    missingAttachment: list[str] = Field(default_factory=list)
    versionIncompatible: dict[str, object] | None = None


class BackupVerifyManifest(BaseModel):
    createdAt: str | None = None
    lumiVersion: str | None = None
    lumiDbSchemaVersion: int | None = None
    currentDbSchemaVersion: int | None = None
    components: list[str] = Field(default_factory=list)


class BackupVerifyReport(BaseModel):
    ok: bool
    findings: BackupVerifyFindings
    issues: BackupVerifyIssues
    manifest: BackupVerifyManifest | None = None


# ---------------------------------------------------------------------------
# Unified FTS5 Global Search
# ---------------------------------------------------------------------------


class EntryDocument(BaseModel):
    """Internal harvest item for building the derived search projection."""

    item_id: str
    entryRef: str
    feedUrl: str
    feedTitle: str
    title: str
    author: str | None = None
    url: str | None = None
    publishedAt: str
    read: bool
    starred: bool
    contentText: str
    contentHtml: str = ""
    crawledAt: str = ""


class EntryDocumentPage(BaseModel):
    documents: list[EntryDocument]
    upstreamContinuation: str | None


class SearchItem(BaseModel):
    entryRef: str
    title: str
    feedTitle: str
    feedUrl: str
    author: str | None = None
    url: str | None = None
    publishedAt: str
    read: bool
    starred: bool
    snippet: str
    matchedFields: list[str]


class SearchIndexInfo(BaseModel):
    entryCount: int
    lastSyncedAt: str | None = None
    partial: bool = False


class LibrarySearchItem(BaseModel):
    ref: str
    kind: str
    title: str
    url: str | None = None
    snippet: str = ""
    updatedAt: str = ""
    stale: bool = False


class SearchResponse(BaseModel):
    items: list[SearchItem]
    nextCursor: str | None
    hasMore: bool
    elapsedMs: int
    index: SearchIndexInfo
    library: list[LibrarySearchItem] | None = None
    libraryError: str | None = None
    libraryNextCursor: str | None = None
    libraryHasMore: bool = False


class SearchRebuildResult(BaseModel):
    entryCount: int
    pages: int
    partial: bool
    elapsedMs: int


# ---------------------------------------------------------------------------
# Library Domain — Bookmarks & Sanitized Web Clips
# ---------------------------------------------------------------------------


class BookmarkCreate(BaseModel):
    model_config = ConfigDict(extra="forbid")

    url: str | None = None
    rssItemRef: str | None = None
    title: str
    note: str = ""


class BookmarkUpdate(BaseModel):
    model_config = ConfigDict(extra="forbid")

    title: str | None = None
    note: str | None = None


class Bookmark(BaseModel):
    ref: str
    itemType: str
    url: str | None = None
    rssItemRef: str | None = None
    title: str
    note: str
    createdAt: str


class BookmarkListResponse(BaseModel):
    items: list[Bookmark]
    nextCursor: str | None


class BookmarkImportFailedItem(BaseModel):
    index: int
    url: str
    reason: str


class BookmarkImportResult(BaseModel):
    imported: int
    skipped: int
    failed: list[BookmarkImportFailedItem]


class ClipFetchRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    url: str


class ClipFetchArticleResult(BaseModel):
    url: str
    finalUrl: str
    title: str
    byline: str | None = None
    contentHtml: str
    contentText: str


class ClipCreateRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    url: str
    finalUrl: str | None = None
    title: str | None = None
    byline: str | None = None
    contentHtml: str | None = None
    contentText: str | None = None
    fetchedAt: str | None = None


class Clip(BaseModel):
    ref: str
    url: str
    title: str
    byline: str | None = None
    fetchedAt: str
    createdAt: str


class ClipDetail(Clip):
    contentHtml: str
    contentText: str


class ClipListResponse(BaseModel):
    items: list[Clip]
    nextCursor: str | None
