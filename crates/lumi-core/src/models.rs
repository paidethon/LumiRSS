use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::ErrorCode;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PROTOCOL_VERSION: u32 = 1;

fn default_protocol_version() -> u32 {
    PROTOCOL_VERSION
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeHabitat {
    Server,
    DesktopLocal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum UserRole {
    Admin,
    Member,
}

impl UserRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Member => "member",
        }
    }

    pub fn parse(raw: &str) -> Self {
        if raw == "admin" {
            Self::Admin
        } else {
            Self::Member
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct UserSummary {
    pub id: String,
    pub username: String,
    pub role: UserRole,
    #[ts(type = "number")]
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct BootstrapStatus {
    pub version: String,
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    pub habitat: RuntimeHabitat,
    pub needs_setup: bool,
    pub allow_public_registration: bool,
    pub current_user: Option<UserSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SetupRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AuthSuccessResponse {
    pub user: UserSummary,
    pub session_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct CreateInviteRequest {
    pub note: Option<String>,
    pub expires_in_hours: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct InviteSummary {
    pub id: String,
    pub note: Option<String>,
    pub created_by: String,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub expires_at: i64,
    pub used_by: Option<String>,
    #[ts(type = "number | null")]
    pub used_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct InviteCreatedResponse {
    pub invite: InviteSummary,
    pub invite_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ActivateInviteRequest {
    pub invite_code: String,
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct UpdateRegistrationPolicyRequest {
    pub allow_public_registration: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Rss,
    Atom,
    JsonFeed,
    WebsiteCms,
    Xpath,
    Newsletter,
    Book,
}

impl SourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rss => "rss",
            Self::Atom => "atom",
            Self::JsonFeed => "json_feed",
            Self::WebsiteCms => "website_cms",
            Self::Xpath => "xpath",
            Self::Newsletter => "newsletter",
            Self::Book => "book",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "atom" => Self::Atom,
            "json_feed" => Self::JsonFeed,
            "website_cms" => Self::WebsiteCms,
            "xpath" => Self::Xpath,
            "newsletter" => Self::Newsletter,
            "book" => Self::Book,
            _ => Self::Rss,
        }
    }

    pub fn is_live_feed(self) -> bool {
        matches!(self, Self::Rss | Self::Atom | Self::JsonFeed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ViewMode {
    Article,
    Gallery,
    Social,
    Media,
    Briefing,
}

impl ViewMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Article => "article",
            Self::Gallery => "gallery",
            Self::Social => "social",
            Self::Media => "media",
            Self::Briefing => "briefing",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "gallery" => Self::Gallery,
            "social" => Self::Social,
            "media" => Self::Media,
            "briefing" => Self::Briefing,
            _ => Self::Article,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DocumentKind {
    StreamItem,
    LibraryItem,
}

impl DocumentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StreamItem => "stream_item",
            Self::LibraryItem => "library_item",
        }
    }

    pub fn parse(raw: &str) -> Self {
        if raw == "library_item" {
            Self::LibraryItem
        } else {
            Self::StreamItem
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SourceFetchStatus {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub effective_url: Option<String>,
    #[ts(type = "number | null")]
    pub backoff_until: Option<i64>,
    pub consecutive_failures: u32,
    #[ts(type = "number | null")]
    pub last_fetched_at: Option<i64>,
    pub last_http_status: Option<u16>,
    pub last_error: Option<String>,
    #[ts(type = "number | null")]
    pub next_poll_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Source {
    pub id: String,
    pub kind: SourceKind,
    pub title: String,
    pub site_url: Option<String>,
    pub feed_url: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    #[ts(type = "number | null")]
    pub backoff_until: Option<i64>,
    #[serde(default)]
    pub fetch_status: Option<SourceFetchStatus>,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Subscription {
    pub id: String,
    pub source_id: String,
    pub folder: String,
    pub title_override: Option<String>,
    pub view_mode: ViewMode,
    pub is_muted: bool,
    pub is_paused: bool,
    pub sort_order: i32,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct ReadingCursor {
    pub chapter_index: u32,
    pub block_index: u32,
    pub sentence_index: u32,
    pub scroll_ratio: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DocumentCoordinates {
    pub chapter_index: u32,
    pub block_offsets: Vec<u32>,
    pub sentence_offsets: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DocumentState {
    pub document_id: String,
    pub is_read: bool,
    pub is_starred: bool,
    #[ts(type = "number | null")]
    pub read_later_at: Option<i64>,
    #[ts(type = "number | null")]
    pub progress_observed_at: Option<i64>,
    pub cursor: Option<ReadingCursor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DocumentView {
    pub id: String,
    pub source_id: Option<String>,
    pub kind: DocumentKind,
    pub canonical_url: Option<String>,
    pub title: String,
    pub author: Option<String>,
    pub summary: String,
    pub content_html: String,
    pub plain_text: String,
    #[serde(default)]
    pub has_extracted_content: bool,
    #[ts(type = "number")]
    pub published_at: i64,
    #[ts(type = "number")]
    pub created_at: i64,
    pub state: DocumentState,
    pub coordinates: Option<DocumentCoordinates>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Annotation {
    pub id: String,
    pub document_id: String,
    pub chapter_index: u32,
    pub start_block: u32,
    pub start_sentence: u32,
    pub end_block: u32,
    pub end_sentence: u32,
    pub quote_text: String,
    pub note_text: String,
    pub color: String,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum EventActor {
    User,
    Sync,
    Scheduler,
    Agent,
    Plugin,
}

impl EventActor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Sync => "sync",
            Self::Scheduler => "scheduler",
            Self::Agent => "agent",
            Self::Plugin => "plugin",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "sync" => Self::Sync,
            "scheduler" => Self::Scheduler,
            "agent" => Self::Agent,
            "plugin" => Self::Plugin,
            _ => Self::User,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DomainCommand {
    UpsertSource {
        id: String,
        kind: SourceKind,
        title: String,
        site_url: Option<String>,
        feed_url: Option<String>,
    },
    UpsertSubscription {
        id: String,
        source_id: String,
        folder: String,
        title_override: Option<String>,
        view_mode: ViewMode,
        is_muted: bool,
        is_paused: bool,
        sort_order: i32,
    },
    RemoveSubscription {
        id: String,
    },
    IngestDocument {
        id: String,
        source_id: Option<String>,
        kind: DocumentKind,
        canonical_url: Option<String>,
        title: String,
        author: Option<String>,
        summary: String,
        content_html: String,
        plain_text: String,
        #[ts(type = "number")]
        published_at: i64,
    },
    AttachExtractedContent {
        document_id: String,
        title: Option<String>,
        author: Option<String>,
        summary: Option<String>,
        content_html: String,
        plain_text: String,
        #[serde(default)]
        extractor_version: u32,
    },
    SetDocumentState {
        document_id: String,
        is_read: Option<bool>,
        is_starred: Option<bool>,
        read_later: Option<bool>,
        #[ts(type = "number | null")]
        progress_observed_at: Option<i64>,
        cursor: Option<ReadingCursor>,
    },
    PromoteToLibrary {
        document_id: String,
    },
    SaveAnnotation {
        id: String,
        document_id: String,
        chapter_index: u32,
        start_block: u32,
        start_sentence: u32,
        end_block: u32,
        end_sentence: u32,
        quote_text: String,
        note_text: String,
        color: String,
    },
    DeleteAnnotation {
        id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DomainEvent {
    #[ts(type = "number")]
    pub seq: i64,
    pub event_id: String,
    #[ts(type = "number")]
    pub hlc_ts: i64,
    pub actor: EventActor,
    pub command: DomainCommand,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct CommitBatchRequest {
    pub commands: Vec<DomainCommand>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct CommitBatchResponse {
    #[ts(type = "number")]
    pub head_seq: i64,
    pub applied_events: Vec<DomainEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SyncRejectedEvent {
    pub event_id: String,
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SyncPullResponse {
    #[serde(default)]
    pub store_epoch: String,
    #[ts(type = "number")]
    pub head_seq: i64,
    pub events: Vec<DomainEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SyncPushRequest {
    pub events: Vec<DomainEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SyncPushResponse {
    #[serde(default)]
    pub store_epoch: String,
    #[ts(type = "number")]
    pub head_seq: i64,
    #[ts(type = "number")]
    pub accepted: usize,
    #[serde(default)]
    pub rejected: Vec<SyncRejectedEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SearchHit {
    pub document_id: String,
    pub title: String,
    pub summary: String,
    pub kind: DocumentKind,
    #[ts(type = "number")]
    pub published_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct WorkspaceSnapshot {
    #[ts(type = "number")]
    pub head_seq: i64,
    pub sources: Vec<Source>,
    pub subscriptions: Vec<Subscription>,
    pub documents: Vec<DocumentView>,
    pub annotations: Vec<Annotation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RebuildReport {
    #[ts(type = "number")]
    pub replayed_events: i64,
    #[ts(type = "number")]
    pub documents_count: usize,
    #[ts(type = "number")]
    pub annotations_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SubscribeSourceRequest {
    pub feed_url: String,
    pub title: Option<String>,
    pub folder: Option<String>,
    pub view_mode: Option<ViewMode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RefreshOutcomeKind {
    Updated,
    NotModified,
    SkippedBackoff,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SourceRefreshOutcome {
    pub source_id: String,
    pub title: String,
    pub outcome: RefreshOutcomeKind,
    #[ts(type = "number")]
    pub ingested_count: usize,
    pub http_status: Option<u16>,
    #[ts(type = "number | null")]
    pub backoff_until: Option<i64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SubscribeSourceResponse {
    pub source: Source,
    pub subscription: Subscription,
    pub refresh: SourceRefreshOutcome,
    #[ts(type = "number")]
    pub head_seq: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct RefreshSourcesRequest {
    pub source_ids: Option<Vec<String>>,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RefreshSourcesResponse {
    pub outcomes: Vec<SourceRefreshOutcome>,
    #[ts(type = "number")]
    pub total_ingested: usize,
    #[ts(type = "number")]
    pub head_seq: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ExtractDocumentRequest {
    pub document_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct OpmlImportRequest {
    pub opml_xml: String,
    pub default_folder: Option<String>,
    #[serde(default)]
    pub refresh_after_import: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct OpmlImportResponse {
    #[ts(type = "number")]
    pub imported_sources: usize,
    #[ts(type = "number")]
    pub skipped_existing: usize,
    #[ts(type = "number")]
    pub skipped_invalid: usize,
    #[ts(type = "number")]
    pub ingested_documents: usize,
    pub errors: Vec<String>,
    #[ts(type = "number")]
    pub head_seq: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct OpmlExportResponse {
    pub filename: String,
    pub opml_xml: String,
    #[ts(type = "number")]
    pub subscription_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SyncRunState {
    Disabled,
    Idle,
    Syncing,
    Backoff,
    AuthRequired,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ConfigureSyncRequest {
    pub server_url: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub session_token: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SyncStatusSnapshot {
    pub enabled: bool,
    pub state: SyncRunState,
    pub server_url: Option<String>,
    pub remote_user_id: Option<String>,
    pub remote_username: Option<String>,
    #[ts(type = "number")]
    pub last_pulled_remote_seq: i64,
    #[ts(type = "number")]
    pub last_pushed_local_seq: i64,
    #[ts(type = "number | null")]
    pub remote_head_seq: Option<i64>,
    #[ts(type = "number | null")]
    pub last_synced_at: Option<i64>,
    #[ts(type = "number | null")]
    pub backoff_until: Option<i64>,
    pub last_error: Option<String>,
}
