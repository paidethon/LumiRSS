use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::ErrorCode;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PROTOCOL_VERSION: u32 = 2;

fn default_protocol_version() -> u32 {
    PROTOCOL_VERSION
}

fn default_capture_max_items() -> u32 {
    30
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
    WebCapture,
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
            Self::WebCapture => "web_capture",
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
            "web_capture" => Self::WebCapture,
            "website_cms" => Self::WebsiteCms,
            "xpath" => Self::Xpath,
            "newsletter" => Self::Newsletter,
            "book" => Self::Book,
            _ => Self::Rss,
        }
    }

    pub fn is_live_feed(self) -> bool {
        matches!(
            self,
            Self::Rss | Self::Atom | Self::JsonFeed | Self::WebCapture
        )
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
            "gallery" | "image" => Self::Gallery,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Image,
    Audio,
    Video,
    HlsStream,
    Attachment,
}

impl MediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::HlsStream => "hls_stream",
            Self::Attachment => "attachment",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "image" => Self::Image,
            "audio" => Self::Audio,
            "video" => Self::Video,
            "hls_stream" => Self::HlsStream,
            _ => Self::Attachment,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MediaAttachment {
    pub url: String,
    pub mime_type: Option<String>,
    pub kind: MediaKind,
    pub title: Option<String>,
    pub duration_secs: Option<u32>,
    #[ts(type = "number | null")]
    pub byte_length: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub thumbnail_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SiteCaptureRule {
    pub list_url: String,
    pub item_selector: String,
    #[serde(default)]
    pub title_selector: Option<String>,
    #[serde(default)]
    pub title_attr: Option<String>,
    #[serde(default)]
    pub link_selector: Option<String>,
    #[serde(default)]
    pub link_attr: Option<String>,
    #[serde(default)]
    pub summary_selector: Option<String>,
    #[serde(default)]
    pub summary_attr: Option<String>,
    #[serde(default)]
    pub content_selector: Option<String>,
    #[serde(default)]
    pub author_selector: Option<String>,
    #[serde(default)]
    pub author_attr: Option<String>,
    #[serde(default)]
    pub published_selector: Option<String>,
    #[serde(default)]
    pub published_attr: Option<String>,
    #[serde(default)]
    pub image_selector: Option<String>,
    #[serde(default)]
    pub image_attr: Option<String>,
    #[serde(default)]
    pub media_selector: Option<String>,
    #[serde(default)]
    pub media_attr: Option<String>,
    #[serde(default)]
    pub thread_parent_selector: Option<String>,
    #[serde(default)]
    pub thread_parent_attr: Option<String>,
    #[serde(default)]
    pub use_json_ld: bool,
    #[serde(default = "default_capture_max_items")]
    pub max_items: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SourceCaptureRuleRecord {
    pub source_id: String,
    pub rule: SiteCaptureRule,
    pub catalog_id: Option<String>,
    #[ts(type = "number")]
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SiteCatalogEntry {
    pub id: String,
    pub name: String,
    pub domain_pattern: String,
    pub description: String,
    pub recommended_view_mode: ViewMode,
    pub default_rule: SiteCaptureRule,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryMethod {
    DirectFeed,
    HtmlAlternateLink,
    CmsHeuristic,
    JsonLd,
    SiteCatalog,
    DeclarativeHeuristic,
    RsshubBridge,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DiscoveryCandidate {
    pub id: String,
    pub method: DiscoveryMethod,
    pub title: String,
    pub description: String,
    pub confidence: f64,
    pub recommended_view_mode: ViewMode,
    pub source_kind: SourceKind,
    pub feed_url: Option<String>,
    pub site_url: Option<String>,
    pub capture_rule: Option<SiteCaptureRule>,
    pub catalog_id: Option<String>,
    #[ts(type = "number")]
    pub sample_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SiteDiscoverRequest {
    pub url: String,
    #[serde(default)]
    pub rsshub_base_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SiteDiscoverResponse {
    pub normalized_site_url: String,
    pub page_title: Option<String>,
    pub candidates: Vec<DiscoveryCandidate>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PreviewCaptureRequest {
    pub rule: SiteCaptureRule,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PreviewCaptureItem {
    pub title: String,
    pub canonical_url: Option<String>,
    pub author: Option<String>,
    pub summary: String,
    #[ts(type = "number")]
    pub published_at: i64,
    pub attachments: Vec<MediaAttachment>,
    pub thread_parent_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PreviewCaptureResponse {
    pub resolved_url: String,
    pub page_title: Option<String>,
    pub items: Vec<PreviewCaptureItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SubscribeCaptureRequest {
    pub rule: SiteCaptureRule,
    #[serde(default)]
    pub catalog_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub view_mode: Option<ViewMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FilterScope {
    All,
    Folder { folder: String },
    Sources { source_ids: Vec<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum FilterMatchMode {
    All,
    Any,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum FilterField {
    Title,
    PlainText,
    Summary,
    Author,
    Url,
    AnyText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum FilterOperator {
    Contains,
    NotContains,
    Equals,
    DomainIs,
    MatchesRegex,
    NotMatchesRegex,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FilterCondition {
    pub field: FilterField,
    pub operator: FilterOperator,
    pub value: String,
    #[serde(default)]
    pub case_sensitive: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FilterRuleActions {
    #[serde(default)]
    pub mark_read: Option<bool>,
    #[serde(default)]
    pub star: Option<bool>,
    #[serde(default)]
    pub read_later: Option<bool>,
    #[serde(default)]
    pub override_view_mode: Option<ViewMode>,
}

impl FilterRuleActions {
    pub fn has_any_action(&self) -> bool {
        self.mark_read.is_some()
            || self.star.is_some()
            || self.read_later.is_some()
            || self.override_view_mode.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RuleValidationState {
    Valid,
    Invalid,
}

impl RuleValidationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Invalid => "invalid",
        }
    }

    pub fn parse(raw: &str) -> Self {
        if raw == "invalid" {
            Self::Invalid
        } else {
            Self::Valid
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FilterRule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub priority: i32,
    pub scope: FilterScope,
    pub match_mode: FilterMatchMode,
    pub conditions: Vec<FilterCondition>,
    pub actions: FilterRuleActions,
    pub validation_state: RuleValidationState,
    pub invalid_reason: Option<String>,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct ApplyFilterRulesRequest {
    #[serde(default)]
    pub rule_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ApplyFilterRulesResponse {
    #[ts(type = "number")]
    pub evaluated_documents: usize,
    #[ts(type = "number")]
    pub matched_documents: usize,
    #[ts(type = "number")]
    pub applied_commands: usize,
    #[ts(type = "number")]
    pub head_seq: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum StreamSortMode {
    #[default]
    Chronological,
    AntiBubble,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum StreamFilterKind {
    #[default]
    All,
    Unread,
    Starred,
    ReadLater,
    Library,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct StreamCursor {
    #[ts(type = "number")]
    pub published_at: i64,
    pub document_id: String,
    #[serde(default)]
    pub offset: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct DocumentStreamQuery {
    #[serde(default)]
    pub source_id: Option<String>,
    #[serde(default)]
    pub subscription_id: Option<String>,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub view_mode: Option<ViewMode>,
    #[serde(default)]
    pub filter: StreamFilterKind,
    #[serde(default)]
    pub sort_mode: StreamSortMode,
    #[serde(default)]
    pub collapse_stories: bool,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub cursor: Option<StreamCursor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct StoryDuplicateItem {
    pub document_id: String,
    pub source_id: Option<String>,
    pub source_title: Option<String>,
    pub title: String,
    pub canonical_url: Option<String>,
    #[ts(type = "number")]
    pub published_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct StoryClusterSummary {
    pub cluster_id: String,
    #[ts(type = "number")]
    pub duplicate_count: usize,
    pub duplicates: Vec<StoryDuplicateItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DocumentStreamItem {
    pub id: String,
    pub source_id: Option<String>,
    pub source_title: Option<String>,
    pub kind: DocumentKind,
    pub effective_view_mode: ViewMode,
    pub canonical_url: Option<String>,
    pub title: String,
    pub author: Option<String>,
    pub summary: String,
    pub has_extracted_content: bool,
    #[ts(type = "number")]
    pub published_at: i64,
    #[ts(type = "number")]
    pub created_at: i64,
    pub state: DocumentState,
    pub attachments: Vec<MediaAttachment>,
    pub thread_parent_id: Option<String>,
    pub thread_root_id: Option<String>,
    pub story_cluster: Option<StoryClusterSummary>,
    pub rerank_score: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DocumentStreamPage {
    pub items: Vec<DocumentStreamItem>,
    pub next_cursor: Option<StreamCursor>,
    #[ts(type = "number")]
    pub total_matching: usize,
    #[ts(type = "number")]
    pub head_seq: i64,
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
    #[serde(default)]
    #[ts(optional = nullable, type = "number | null")]
    pub media_position_ms: Option<u64>,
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
    #[serde(default)]
    #[ts(optional = nullable)]
    pub attachments: Option<Vec<MediaAttachment>>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub thread_parent_id: Option<String>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub thread_root_id: Option<String>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub view_mode_override: Option<ViewMode>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub library_meta: Option<LibraryDocumentMeta>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub chapters: Option<Vec<DocumentChapterSummary>>,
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

#[allow(clippy::large_enum_variant)]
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
    UpsertSourceCaptureRule {
        source_id: String,
        rule: SiteCaptureRule,
        #[serde(default)]
        catalog_id: Option<String>,
    },
    DeleteSourceCaptureRule {
        source_id: String,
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
        #[serde(default)]
        #[ts(optional = nullable)]
        published_at_estimated: Option<bool>,
        #[serde(default)]
        #[ts(optional = nullable)]
        attachments: Option<Vec<MediaAttachment>>,
        #[serde(default)]
        #[ts(optional = nullable)]
        thread_parent_id: Option<String>,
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
        #[serde(default)]
        #[ts(optional = nullable)]
        rule_id: Option<String>,
    },
    SetDocumentViewMode {
        document_id: String,
        view_mode_override: Option<ViewMode>,
        #[serde(default)]
        #[ts(optional = nullable)]
        rule_id: Option<String>,
    },
    UpsertFilterRule {
        id: String,
        name: String,
        enabled: bool,
        priority: i32,
        scope: FilterScope,
        match_mode: FilterMatchMode,
        conditions: Vec<FilterCondition>,
        actions: FilterRuleActions,
    },
    DeleteFilterRule {
        id: String,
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
    ImportLibraryDocument {
        document_id: String,
        #[serde(default)]
        source_id: Option<String>,
        format: LibraryFormat,
        title: String,
        #[serde(default)]
        author: Option<String>,
        summary: String,
        #[ts(type = "number")]
        published_at: i64,
        #[serde(default)]
        blob_sha256: Option<String>,
        #[serde(default)]
        blob_mime: Option<String>,
        #[serde(default)]
        #[ts(type = "number | null")]
        blob_bytes: Option<u64>,
        total_chapters: u32,
        linear_chapters: u32,
        #[serde(default)]
        toc: Vec<TocEntry>,
        #[serde(default)]
        language: Option<String>,
        #[serde(default)]
        isbn: Option<String>,
        #[serde(default)]
        publisher: Option<String>,
        revision_id: String,
    },
    AttachLibraryChapter {
        document_id: String,
        revision_id: String,
        chapter_index: u32,
        part_index: u32,
        total_parts: u32,
        title: String,
        content_html_part: String,
        plain_text_part: String,
        #[serde(default)]
        is_nonlinear: bool,
        #[serde(default)]
        source_href: Option<String>,
        #[serde(default)]
        chapter_key: Option<String>,
        #[serde(default)]
        expected_chapter_sha256: Option<String>,
        #[serde(default)]
        expected_char_count: Option<u32>,
    },
    UpsertVocabCard {
        id: String,
        word: String,
        normalized_lemma: String,
        #[serde(default)]
        phonetic: Option<String>,
        definition: String,
        #[serde(default)]
        translation: Option<String>,
        #[serde(default)]
        document_id: Option<String>,
        chapter_index: u32,
        block_index: u32,
        sentence_index: u32,
        context_sentence: String,
        #[serde(default)]
        source_title: Option<String>,
        fsrs: FsrsMemoryState,
    },
    DeleteVocabCard {
        id: String,
    },
    RecordVocabReview {
        review_id: String,
        card_id: String,
        rating: VocabReviewRating,
        #[ts(type = "number")]
        reviewed_at: i64,
        next_fsrs: FsrsMemoryState,
    },
    #[serde(other)]
    #[ts(skip)]
    Unknown,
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
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    #[ts(type = "number")]
    pub head_seq: i64,
    pub events: Vec<DomainEvent>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub raw_commands: Option<std::collections::BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SyncPushRequest {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    pub events: Vec<DomainEvent>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub raw_commands: Option<std::collections::BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SyncPushResponse {
    #[serde(default)]
    pub store_epoch: String,
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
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
    #[serde(default)]
    #[ts(optional = nullable)]
    pub capture_rules: Option<Vec<SourceCaptureRuleRecord>>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub filter_rules: Option<Vec<FilterRule>>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub vocab_cards: Option<Vec<VocabCard>>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub library_metas: Option<Vec<LibraryDocumentMeta>>,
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

// ==================== M3: CAS BLOBS, BOOKSHELF, BILINGUAL, VOCAB & E2EE ====================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BlobObjectState {
    Incoming,
    Ready,
}

impl BlobObjectState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Incoming => "incoming",
            Self::Ready => "ready",
        }
    }

    pub fn parse(raw: &str) -> Self {
        if raw == "ready" {
            Self::Ready
        } else {
            Self::Incoming
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct BlobUploadInitRequest {
    pub sha256: String,
    #[ts(type = "number")]
    pub byte_length: u64,
    pub mime: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct BlobUploadSession {
    pub upload_id: String,
    pub sha256: String,
    #[ts(type = "number")]
    pub byte_length: u64,
    pub mime: String,
    #[ts(type = "number")]
    pub received_bytes: u64,
    pub state: BlobObjectState,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct BlobObjectMeta {
    pub sha256: String,
    #[ts(type = "number")]
    pub byte_length: u64,
    pub mime: String,
    pub state: BlobObjectState,
    #[ts(type = "number")]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum LibraryFormat {
    Epub,
    Pdf,
    Markdown,
    Email,
}

impl LibraryFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Epub => "epub",
            Self::Pdf => "pdf",
            Self::Markdown => "markdown",
            Self::Email => "email",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "epub" => Self::Epub,
            "pdf" => Self::Pdf,
            "email" | "eml" | "rfc822" => Self::Email,
            _ => Self::Markdown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TocEntry {
    pub title: String,
    pub chapter_index: u32,
    #[serde(default)]
    pub block_index: Option<u32>,
    pub level: u32,
    #[serde(default)]
    pub href: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LibraryDocumentMeta {
    pub document_id: String,
    pub format: LibraryFormat,
    #[serde(default)]
    pub blob_sha256: Option<String>,
    #[serde(default)]
    pub blob_mime: Option<String>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub blob_bytes: Option<u64>,
    pub total_chapters: u32,
    pub linear_chapters: u32,
    #[serde(default)]
    pub toc: Vec<TocEntry>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub isbn: Option<String>,
    #[serde(default)]
    pub publisher: Option<String>,
    pub revision_id: String,
    #[ts(type = "number")]
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DocumentChapterSummary {
    pub chapter_index: u32,
    pub title: String,
    pub is_nonlinear: bool,
    pub char_count: u32,
    pub block_count: u32,
    pub sentence_count: u32,
    pub content_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DocumentChapterView {
    pub document_id: String,
    pub chapter_index: u32,
    pub title: String,
    pub content_html: String,
    pub plain_text: String,
    pub content_sha256: String,
    pub is_nonlinear: bool,
    #[serde(default)]
    pub source_href: Option<String>,
    pub coordinates: DocumentCoordinates,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ImportLibraryFileRequest {
    pub filename: String,
    #[serde(default)]
    pub mime: Option<String>,
    #[serde(default)]
    pub data_base64: Option<String>,
    #[serde(default)]
    pub blob_sha256: Option<String>,
    #[serde(default)]
    pub title_override: Option<String>,
    #[serde(default)]
    pub author_override: Option<String>,
    #[serde(default)]
    pub folder: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ImportLibraryFileResponse {
    pub document: DocumentView,
    pub meta: LibraryDocumentMeta,
    pub chapters_count: u32,
    #[serde(default)]
    pub blob_sha256: Option<String>,
    #[ts(type = "number")]
    pub head_seq: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ImapMailboxConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub folder: String,
    pub use_tls: bool,
    pub has_secret: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ConfigureImapRequest {
    pub host: String,
    pub port: u16,
    pub username: String,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub folder: Option<String>,
    pub use_tls: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ImapPullResponse {
    #[ts(type = "number")]
    pub fetched_messages: usize,
    #[ts(type = "number")]
    pub imported_documents: usize,
    #[ts(type = "number")]
    pub head_seq: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BilingualDisplayMode {
    #[default]
    Original,
    Interlinear,
    SideBySide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum TranslationProviderKind {
    LocalNeural,
    OpenAiCompatible,
    DeepL,
    Anthropic,
    Ollama,
}

impl TranslationProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalNeural => "local_neural",
            Self::OpenAiCompatible => "open_ai_compatible",
            Self::DeepL => "deep_l",
            Self::Anthropic => "anthropic",
            Self::Ollama => "ollama",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "open_ai_compatible" | "openai" => Self::OpenAiCompatible,
            "deep_l" | "deepl" => Self::DeepL,
            "anthropic" => Self::Anthropic,
            "ollama" => Self::Ollama,
            _ => Self::LocalNeural,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TranslationProviderConfig {
    pub id: String,
    pub name: String,
    pub kind: TranslationProviderKind,
    #[serde(default)]
    pub endpoint_url: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    pub allow_private_endpoint: bool,
    pub enabled: bool,
    pub has_secret: bool,
    pub consecutive_failures: u32,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub backoff_until: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[ts(type = "number")]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct UpsertTranslationProviderRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub kind: TranslationProviderKind,
    #[serde(default)]
    pub endpoint_url: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub allow_private_endpoint: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TranslateBlocksRequest {
    pub document_id: String,
    pub chapter_index: u32,
    pub block_indices: Vec<u32>,
    pub target_lang: String,
    #[serde(default)]
    pub provider_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TranslatedBlockItem {
    pub chapter_index: u32,
    pub block_index: u32,
    pub block_sha256: String,
    pub source_text: String,
    pub translated_text: String,
    pub target_lang: String,
    pub provider_id: String,
    pub cached: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TranslateBlocksResponse {
    pub document_id: String,
    pub chapter_index: u32,
    pub content_sha256: String,
    pub items: Vec<TranslatedBlockItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DictionaryEntry {
    pub word: String,
    pub lemma: String,
    #[serde(default)]
    pub phonetic: Option<String>,
    #[serde(default)]
    pub pos: Option<String>,
    pub definition: String,
    #[serde(default)]
    pub translation: Option<String>,
    #[serde(default)]
    pub exchange: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DictionaryLookupResponse {
    pub query: String,
    pub normalized_query: String,
    #[serde(default)]
    pub exact: Option<DictionaryEntry>,
    pub suggestions: Vec<DictionaryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ImportDictionaryRequest {
    pub format: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ImportDictionaryResponse {
    #[ts(type = "number")]
    pub imported_entries: usize,
    #[ts(type = "number")]
    pub total_entries: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum VocabCardState {
    #[default]
    New,
    Learning,
    Review,
    Relearning,
}

impl VocabCardState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Learning => "learning",
            Self::Review => "review",
            Self::Relearning => "relearning",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "learning" => Self::Learning,
            "review" => Self::Review,
            "relearning" => Self::Relearning,
            _ => Self::New,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum VocabReviewRating {
    Again,
    Hard,
    Good,
    Easy,
}

impl VocabReviewRating {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Again => "again",
            Self::Hard => "hard",
            Self::Good => "good",
            Self::Easy => "easy",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "again" => Self::Again,
            "hard" => Self::Hard,
            "easy" => Self::Easy,
            _ => Self::Good,
        }
    }

    pub fn as_u8(self) -> u8 {
        match self {
            Self::Again => 1,
            Self::Hard => 2,
            Self::Good => 3,
            Self::Easy => 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct FsrsMemoryState {
    pub stability: f64,
    pub difficulty: f64,
    pub elapsed_days: f64,
    pub scheduled_days: f64,
    pub reps: u32,
    pub lapses: u32,
    pub state: VocabCardState,
    #[ts(type = "number")]
    pub due_at: i64,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub last_reviewed_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct VocabCard {
    pub id: String,
    pub word: String,
    pub normalized_lemma: String,
    #[serde(default)]
    pub phonetic: Option<String>,
    pub definition: String,
    #[serde(default)]
    pub translation: Option<String>,
    #[serde(default)]
    pub document_id: Option<String>,
    pub chapter_index: u32,
    pub block_index: u32,
    pub sentence_index: u32,
    pub context_sentence: String,
    #[serde(default)]
    pub source_title: Option<String>,
    pub fsrs: FsrsMemoryState,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct VocabReviewRecord {
    pub id: String,
    pub card_id: String,
    pub rating: VocabReviewRating,
    #[ts(type = "number")]
    pub reviewed_at: i64,
    pub scheduled_days: f64,
    #[ts(type = "number")]
    pub next_due_at: i64,
    pub stability: f64,
    pub difficulty: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ReviewVocabCardRequest {
    pub card_id: String,
    pub rating: VocabReviewRating,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub now_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ReviewVocabCardResponse {
    pub card: VocabCard,
    pub review: VocabReviewRecord,
    #[ts(type = "number")]
    pub head_seq: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct VocabStatsSnapshot {
    #[ts(type = "number")]
    pub total_cards: usize,
    #[ts(type = "number")]
    pub due_now: usize,
    #[ts(type = "number")]
    pub new_count: usize,
    #[ts(type = "number")]
    pub learning_count: usize,
    #[ts(type = "number")]
    pub review_count: usize,
    #[ts(type = "number")]
    pub relearning_count: usize,
    #[ts(type = "number")]
    pub total_reviews: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum E2eeBackendKind {
    Memory,
    #[default]
    WebDav,
    S3,
}

impl E2eeBackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::WebDav => "web_dav",
            Self::S3 => "s3",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "memory" => Self::Memory,
            "s3" => Self::S3,
            _ => Self::WebDav,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct E2eeStatusSnapshot {
    pub enabled: bool,
    pub initialized: bool,
    pub unlocked: bool,
    pub backend: E2eeBackendKind,
    #[serde(default)]
    pub endpoint_url: Option<String>,
    #[serde(default)]
    pub bucket_or_root: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
    pub allow_private_endpoint: bool,
    #[serde(default)]
    pub vault_id: Option<String>,
    #[serde(default)]
    pub local_peer_id: Option<String>,
    pub wrap_generation: u32,
    pub has_credentials: bool,
    #[ts(type = "number")]
    pub last_pushed_local_seq: i64,
    #[ts(type = "number")]
    pub peers_known: usize,
    #[ts(type = "number")]
    pub blobs_synced: usize,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub last_synced_at: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ConfigureE2eeRequest {
    pub enabled: bool,
    pub backend: E2eeBackendKind,
    pub endpoint_url: String,
    pub bucket_or_root: String,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub access_key_or_user: Option<String>,
    #[serde(default)]
    pub secret_key_or_password: Option<String>,
    #[serde(default)]
    pub passphrase: Option<String>,
    #[serde(default)]
    pub allow_private_endpoint: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct UnlockE2eeRequest {
    pub passphrase: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RotateE2eePassphraseRequest {
    pub old_passphrase: String,
    pub new_passphrase: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct E2eeSyncReport {
    #[ts(type = "number")]
    pub pushed_packs: usize,
    #[ts(type = "number")]
    pub pushed_events: usize,
    #[ts(type = "number")]
    pub pulled_packs: usize,
    #[ts(type = "number")]
    pub pulled_events_accepted: usize,
    #[ts(type = "number")]
    pub uploaded_blobs: usize,
    #[ts(type = "number")]
    pub downloaded_blobs: usize,
    pub wrap_generation: u32,
    #[ts(type = "number")]
    pub head_seq: i64,
}
