use chrono::Utc;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use ts_rs::TS;

use crate::error::ErrorCode;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PROTOCOL_VERSION: u32 = 2;

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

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
    #[serde(default)]
    #[ts(optional = nullable)]
    pub revision_id: Option<String>,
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
    #[serde(default)]
    #[ts(optional = nullable)]
    pub revision_id: Option<String>,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, TS)]
#[ts(type = "\"user\" | \"sync\" | \"scheduler\" | \"agent\" | \"plugin\" | (string & {})")]
pub enum EventActor {
    User,
    Sync,
    Scheduler,
    Agent,
    Plugin,
    Unknown(String),
}

impl EventActor {
    pub fn unknown() -> Self {
        Self::Unknown("unknown".to_string())
    }

    pub fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown(_))
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::User => "user",
            Self::Sync => "sync",
            Self::Scheduler => "scheduler",
            Self::Agent => "agent",
            Self::Plugin => "plugin",
            Self::Unknown(raw) => {
                if raw.is_empty() {
                    "unknown"
                } else {
                    raw.as_str()
                }
            }
        }
    }

    pub fn try_parse_known(raw: &str) -> Option<Self> {
        match raw {
            "user" => Some(Self::User),
            "sync" => Some(Self::Sync),
            "scheduler" => Some(Self::Scheduler),
            "agent" => Some(Self::Agent),
            "plugin" => Some(Self::Plugin),
            _ => None,
        }
    }

    pub fn is_valid_unknown_identifier(raw: &str) -> bool {
        let bytes = raw.as_bytes();
        if bytes.is_empty() || bytes.len() > 64 {
            return false;
        }
        bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'.' | b':' | b'-'))
    }

    pub fn parse(raw: &str) -> Self {
        if let Some(known) = Self::try_parse_known(raw) {
            return known;
        }
        if Self::is_valid_unknown_identifier(raw) {
            Self::Unknown(raw.to_string())
        } else {
            Self::unknown()
        }
    }

    /// Normalizes a deserialized remote wire actor so valid unknown identifiers (`1..=64` safe ASCII)
    /// are preserved verbatim in `domain_events.actor`, while malformed/oversized unknown strings
    /// fall back inertly to `"unknown"` without breaking sync batches.
    pub fn normalize_for_remote_storage(&self) -> Self {
        match self {
            Self::Unknown(raw) => Self::parse(raw),
            known => known.clone(),
        }
    }
}

impl Serialize for EventActor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for EventActor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        if let Some(known) = Self::try_parse_known(&raw) {
            Ok(known)
        } else {
            Ok(Self::Unknown(raw))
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
        #[serde(default)]
        #[ts(optional = nullable)]
        revision_id: Option<String>,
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
    UpsertKnowledgeEntity {
        id: String,
        entity_kind: KnowledgeEntityKind,
        canonical_name: String,
        name_norm: String,
        #[serde(default)]
        aliases: Vec<String>,
        #[serde(default)]
        description: String,
    },
    DeleteKnowledgeEntity {
        id: String,
    },
    UpsertKnowledgeEdge {
        id: String,
        relation: KnowledgeRelation,
        from_entity_id: String,
        to_entity_id: String,
        strength_milli: u32,
        #[serde(default)]
        evidence: Vec<CitationAnchor>,
    },
    DeleteKnowledgeEdge {
        id: String,
        relation: KnowledgeRelation,
        from_entity_id: String,
        to_entity_id: String,
    },
    SaveSynthesisNote {
        id: String,
        title: String,
        note_kind: SynthesisNoteKind,
        markdown: String,
        #[serde(default)]
        entity_ids: Vec<String>,
        #[serde(default)]
        anchors: Vec<CitationAnchor>,
        #[serde(default)]
        provenance: Option<AgentProvenance>,
    },
    DeleteSynthesisNote {
        id: String,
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
    #[serde(default)]
    #[ts(optional = nullable)]
    pub knowledge_entities: Option<Vec<KnowledgeEntity>>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub knowledge_edges: Option<Vec<KnowledgeEdge>>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub synthesis_notes: Option<Vec<SynthesisNote>>,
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

// ==================== M4 Pillar 1: Hard Spoiler-Fence Reading Agent ====================

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum FenceStrictness {
    #[default]
    Sentence,
    Block,
    Chapter,
}

impl FenceStrictness {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sentence => "sentence",
            Self::Block => "block",
            Self::Chapter => "chapter",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "block" => Self::Block,
            "chapter" => Self::Chapter,
            _ => Self::Sentence,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum FenceAnchorPolicy {
    #[default]
    FollowCursor,
    SessionHighWaterMark,
    PinnedCursor,
}

impl FenceAnchorPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FollowCursor => "follow_cursor",
            Self::SessionHighWaterMark => "session_high_water_mark",
            Self::PinnedCursor => "pinned_cursor",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "session_high_water_mark" => Self::SessionHighWaterMark,
            "pinned_cursor" => Self::PinnedCursor,
            _ => Self::FollowCursor,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AnchorState {
    Ready,
    NoCursor,
    InvalidCursor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FenceSettings {
    pub strictness: FenceStrictness,
    pub anchor_policy: FenceAnchorPolicy,
    #[serde(default)]
    pub pinned_chapter: Option<u32>,
    #[serde(default)]
    pub pinned_block: Option<u32>,
    #[serde(default)]
    pub pinned_sentence: Option<u32>,
    #[ts(type = "number")]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct UpdateFenceSettingsRequest {
    pub strictness: FenceStrictness,
    pub anchor_policy: FenceAnchorPolicy,
    #[serde(default)]
    pub pinned_chapter: Option<u32>,
    #[serde(default)]
    pub pinned_block: Option<u32>,
    #[serde(default)]
    pub pinned_sentence: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ContextPurpose {
    InstantSummary,
    SpoilerSafeChat,
    CharacterCards,
    DailyDigest,
    EntityExtraction,
    PluginContribution,
}

impl ContextPurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InstantSummary => "instant_summary",
            Self::SpoilerSafeChat => "spoiler_safe_chat",
            Self::CharacterCards => "character_cards",
            Self::DailyDigest => "daily_digest",
            Self::EntityExtraction => "entity_extraction",
            Self::PluginContribution => "plugin_contribution",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "instant_summary" => Self::InstantSummary,
            "character_cards" => Self::CharacterCards,
            "daily_digest" => Self::DailyDigest,
            "entity_extraction" => Self::EntityExtraction,
            "plugin_contribution" => Self::PluginContribution,
            _ => Self::SpoilerSafeChat,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ReadingContextRequest {
    pub document_id: String,
    pub purpose: ContextPurpose,
    #[serde(default)]
    pub query: Option<String>,
    pub max_spans: u16,
    pub max_chars: u32,
    #[serde(default)]
    pub include_footnotes: bool,
    #[serde(default)]
    pub max_cursor: Option<ReadingCursor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct FencedSpan {
    pub span_id: String,
    pub document_id: String,
    pub revision_id: String,
    pub chapter_index: u32,
    pub block_index: u32,
    pub sentence_index: u32,
    pub char_start: u32,
    pub char_end: u32,
    pub text: String,
    #[serde(default)]
    pub chapter_title: Option<String>,
    pub injection_flagged: bool,
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FenceManifest {
    pub schema_version: u32,
    pub document_id: String,
    pub revision_id: String,
    pub anchor_state: AnchorState,
    pub strictness: FenceStrictness,
    pub cursor_chapter: u32,
    pub cursor_block: u32,
    pub cursor_sentence: u32,
    pub cursor_char_limit: u32,
    pub visible_chapters: u32,
    pub total_chapters: u32,
    pub visible_chars: u32,
    pub total_chars: u32,
    pub dropped_cross_fence_spans: u32,
    pub footnote_chapters_included: Vec<u32>,
    pub cursor_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
pub struct CitationAnchor {
    pub document_id: String,
    pub revision_id: String,
    pub chapter_index: u32,
    pub block_index: u32,
    pub sentence_index: u32,
    pub char_start: u32,
    pub char_end: u32,
    pub quote_sha256: String,
    pub quote_prefix: String,
}

impl CitationAnchor {
    pub fn bracket_tag(&self) -> String {
        format!(
            "[{}#{}:{}:{}]",
            self.document_id, self.chapter_index, self.block_index, self.sentence_index
        )
    }

    pub fn to_lumi_uri(&self) -> String {
        format!(
            "lumi://doc/{}?c={}&b={}&s={}",
            self.document_id, self.chapter_index, self.block_index, self.sentence_index
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CitationState {
    Verified,
    Drifted,
    OutOfFence,
    Unresolvable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CitedStatement {
    pub text: String,
    pub anchors: Vec<CitationAnchor>,
    pub state: CitationState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ScanScope {
    Full,
    Partial,
}

impl ScanScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Partial => "partial",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "partial" => Self::Partial,
            _ => Self::Full,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FenceScanResult {
    pub clean: bool,
    pub scanned_chars: u32,
    pub scope: ScanScope,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AiProviderKind {
    #[default]
    LocalDeterministic,
    Ollama,
    OpenAiCompatible,
    Anthropic,
}

impl AiProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalDeterministic => "local_deterministic",
            Self::Ollama => "ollama",
            Self::OpenAiCompatible => "open_ai_compatible",
            Self::Anthropic => "anthropic",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "ollama" => Self::Ollama,
            "open_ai_compatible" => Self::OpenAiCompatible,
            "anthropic" => Self::Anthropic,
            _ => Self::LocalDeterministic,
        }
    }

    pub fn requires_egress_grant(self) -> bool {
        matches!(self, Self::OpenAiCompatible | Self::Anthropic)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AiProviderConfig {
    pub id: String,
    pub name: String,
    pub kind: AiProviderKind,
    #[serde(default)]
    pub endpoint_url: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    pub allow_private_endpoint: bool,
    pub enabled: bool,
    pub has_secret: bool,
    pub max_context_chars: u32,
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
pub struct UpsertAiProviderRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub kind: AiProviderKind,
    #[serde(default)]
    pub endpoint_url: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub allow_private_endpoint: bool,
    pub enabled: bool,
    #[serde(default)]
    pub max_context_chars: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum EgressScopeKind {
    Document,
    Source,
    Folder,
    All,
}

impl EgressScopeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Document => "document",
            Self::Source => "source",
            Self::Folder => "folder",
            Self::All => "all",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "document" => Self::Document,
            "source" => Self::Source,
            "folder" => Self::Folder,
            _ => Self::All,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AiEgressGrant {
    pub grant_id: String,
    pub provider_id: String,
    pub scope_kind: EgressScopeKind,
    pub scope_id: String,
    pub allow_metadata: bool,
    pub allow_body: bool,
    #[ts(type = "number")]
    pub created_at: i64,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct UpsertAiEgressGrantRequest {
    pub provider_id: String,
    pub scope_kind: EgressScopeKind,
    #[serde(default)]
    pub scope_id: Option<String>,
    pub allow_metadata: bool,
    pub allow_body: bool,
    #[serde(default)]
    pub expires_in_hours: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentSummaryRequest {
    pub document_id: String,
    #[serde(default)]
    pub target_sentences: Option<u16>,
    #[serde(default)]
    pub include_footnotes: bool,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub max_cursor: Option<ReadingCursor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentSummaryResponse {
    pub document_id: String,
    pub manifest: FenceManifest,
    pub statements: Vec<CitedStatement>,
    pub provider_id: String,
    #[ts(type = "number")]
    pub generated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentAskRequest {
    pub document_id: String,
    #[serde(default)]
    pub thread_id: Option<String>,
    pub question: String,
    #[serde(default)]
    pub include_footnotes: bool,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub max_cursor: Option<ReadingCursor>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentMessageRole {
    System,
    User,
    Assistant,
}

impl AgentMessageRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "system" => Self::System,
            "user" => Self::User,
            _ => Self::Assistant,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentMessageView {
    pub id: String,
    pub thread_id: String,
    pub role: AgentMessageRole,
    pub content: String,
    pub citations: Vec<CitationAnchor>,
    pub statements: Vec<CitedStatement>,
    #[ts(type = "number")]
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentThreadSummary {
    pub id: String,
    #[serde(default)]
    pub document_id: Option<String>,
    pub title: String,
    pub purpose: ContextPurpose,
    pub fence_fingerprint: String,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    pub message_count: u32,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentThreadDetail {
    pub thread: AgentThreadSummary,
    pub messages: Vec<AgentMessageView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentAskResponse {
    pub thread: AgentThreadSummary,
    pub answer: AgentMessageView,
    pub manifest: FenceManifest,
    #[ts(type = "number")]
    pub matched_spans: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct CharacterConceptCard {
    pub canonical_name: String,
    pub entity_kind: KnowledgeEntityKind,
    pub summary: String,
    pub mentions: u32,
    pub co_occurring_names: Vec<String>,
    pub anchors: Vec<CitationAnchor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentCardsRequest {
    pub document_id: String,
    #[serde(default)]
    pub max_cards: Option<u16>,
    #[serde(default)]
    pub include_footnotes: bool,
    #[serde(default)]
    pub max_cursor: Option<ReadingCursor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentCardsResponse {
    pub document_id: String,
    pub manifest: FenceManifest,
    pub cards: Vec<CharacterConceptCard>,
    #[ts(type = "number")]
    pub proposals_created: usize,
}

// ==================== M4 Pillar 2: Knowledge Synthesis, Digests & Export ====================

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeEntityKind {
    Person,
    Concept,
    Term,
    Place,
    Work,
    Org,
}

impl KnowledgeEntityKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Concept => "concept",
            Self::Term => "term",
            Self::Place => "place",
            Self::Work => "work",
            Self::Org => "org",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "person" => Self::Person,
            "term" => Self::Term,
            "place" => Self::Place,
            "work" => Self::Work,
            "org" => Self::Org,
            _ => Self::Concept,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeRelation {
    RelatedTo,
    CoOccursWith,
    Cites,
    DerivedFrom,
    Contradicts,
}

impl KnowledgeRelation {
    pub fn is_symmetric(self) -> bool {
        matches!(self, Self::RelatedTo | Self::CoOccursWith)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RelatedTo => "related_to",
            Self::CoOccursWith => "co_occurs_with",
            Self::Cites => "cites",
            Self::DerivedFrom => "derived_from",
            Self::Contradicts => "contradicts",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "co_occurs_with" => Self::CoOccursWith,
            "cites" => Self::Cites,
            "derived_from" => Self::DerivedFrom,
            "contradicts" => Self::Contradicts,
            _ => Self::RelatedTo,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SynthesisNoteKind {
    Synthesis,
    CharacterCard,
    ThesisCard,
    HighlightDigest,
    DailyDigest,
}

impl SynthesisNoteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Synthesis => "synthesis",
            Self::CharacterCard => "character_card",
            Self::ThesisCard => "thesis_card",
            Self::HighlightDigest => "highlight_digest",
            Self::DailyDigest => "daily_digest",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "character_card" => Self::CharacterCard,
            "thesis_card" => Self::ThesisCard,
            "highlight_digest" => Self::HighlightDigest,
            "daily_digest" => Self::DailyDigest,
            _ => Self::Synthesis,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AgentProvenance {
    pub agent_id: String,
    pub model_id: String,
    pub fence_fingerprint: String,
    #[ts(type = "number")]
    pub generated_at: i64,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub confirmed_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct KnowledgeEntity {
    pub id: String,
    pub entity_kind: KnowledgeEntityKind,
    pub canonical_name: String,
    pub name_norm: String,
    pub aliases: Vec<String>,
    pub description: String,
    #[ts(type = "number")]
    pub updated_hlc: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct KnowledgeEdge {
    pub id: String,
    pub relation: KnowledgeRelation,
    pub from_entity_id: String,
    pub to_entity_id: String,
    pub strength_milli: u32,
    pub evidence: Vec<CitationAnchor>,
    #[ts(type = "number")]
    pub updated_hlc: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SynthesisNote {
    pub id: String,
    pub title: String,
    pub note_kind: SynthesisNoteKind,
    pub markdown: String,
    pub entity_ids: Vec<String>,
    pub anchors: Vec<CitationAnchor>,
    #[serde(default)]
    pub provenance: Option<AgentProvenance>,
    #[ts(type = "number")]
    pub updated_hlc: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentProposalKind {
    Entity,
    Edge,
    Note,
    Annotation,
    VocabCard,
}

impl AgentProposalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Entity => "entity",
            Self::Edge => "edge",
            Self::Note => "note",
            Self::Annotation => "annotation",
            Self::VocabCard => "vocab_card",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "edge" => Self::Edge,
            "note" => Self::Note,
            "annotation" => Self::Annotation,
            "vocab_card" => Self::VocabCard,
            _ => Self::Entity,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentProposerKind {
    #[default]
    Synthesis,
    Plugin,
    Mcp,
}

impl AgentProposerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Synthesis => "synthesis",
            Self::Plugin => "plugin",
            Self::Mcp => "mcp",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "plugin" => Self::Plugin,
            "mcp" => Self::Mcp,
            _ => Self::Synthesis,
        }
    }
}

fn default_proposer_id() -> String {
    "lumi-synthesis".to_string()
}

/// Closed, overwrite-safe whitelist of domain mutations an Agent, WASM Plugin, or MCP PAT may propose.
/// Server-minted UUIDs are generated on confirmation for notes, annotations, and vocab cards;
/// FSRS scheduling overrides and `SetDocumentState` / `FilterRule` / `Delete*` operations are unrepresentable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ProposedDomainCommand {
    ProposeKnowledgeEntity {
        entity_kind: KnowledgeEntityKind,
        canonical_name: String,
        #[serde(default)]
        aliases: Vec<String>,
        #[serde(default)]
        description: String,
        #[serde(default)]
        #[ts(type = "number | null")]
        base_updated_hlc: Option<i64>,
    },
    ProposeKnowledgeEdge {
        relation: KnowledgeRelation,
        from_entity_id: String,
        to_entity_id: String,
        strength_milli: u32,
        #[serde(default)]
        evidence: Vec<CitationAnchor>,
        #[serde(default)]
        #[ts(type = "number | null")]
        base_updated_hlc: Option<i64>,
    },
    ProposeSynthesisNote {
        title: String,
        note_kind: SynthesisNoteKind,
        markdown: String,
        #[serde(default)]
        entity_ids: Vec<String>,
        #[serde(default)]
        anchors: Vec<CitationAnchor>,
    },
    ProposeAnnotation {
        document_id: String,
        chapter_index: u32,
        start_block: u32,
        start_sentence: u32,
        end_block: u32,
        end_sentence: u32,
        quote_text: String,
        note_text: String,
        color: String,
        #[serde(default)]
        #[ts(optional = nullable)]
        revision_id: Option<String>,
    },
    ProposeVocabCard {
        word: String,
        #[serde(default)]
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
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentProposalState {
    Draft,
    NeedsConfirmation,
    Confirmed,
    Discarded,
}

impl AgentProposalState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::NeedsConfirmation => "needs_confirmation",
            Self::Confirmed => "confirmed",
            Self::Discarded => "discarded",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "draft" => Self::Draft,
            "confirmed" => Self::Confirmed,
            "discarded" => Self::Discarded,
            _ => Self::NeedsConfirmation,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentProposal {
    pub id: String,
    pub proposal_kind: AgentProposalKind,
    pub payload_json: String,
    pub fence_fingerprint: String,
    pub scan_scope: ScanScope,
    pub state: AgentProposalState,
    #[serde(default)]
    pub proposer_kind: AgentProposerKind,
    #[serde(default = "default_proposer_id")]
    pub proposer_id: String,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TopicClusterView {
    pub cluster_id: String,
    pub label: String,
    pub entity_ids: Vec<String>,
    pub cohesion: f64,
    #[ts(type = "number")]
    pub size: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct KnowledgeGraphSnapshot {
    pub entities: Vec<KnowledgeEntity>,
    pub edges: Vec<KnowledgeEdge>,
    pub notes: Vec<SynthesisNote>,
    pub clusters: Vec<TopicClusterView>,
    pub proposals: Vec<AgentProposal>,
    #[ts(type = "number")]
    pub head_seq: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct ExtractKnowledgeRequest {
    #[serde(default)]
    pub document_ids: Option<Vec<String>>,
    #[serde(default)]
    pub auto_confirm: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ExtractKnowledgeResponse {
    #[ts(type = "number")]
    pub evaluated_documents: usize,
    #[ts(type = "number")]
    pub fenced_spans_scanned: usize,
    #[ts(type = "number")]
    pub proposals_created: usize,
    #[ts(type = "number")]
    pub committed_entities: usize,
    #[ts(type = "number")]
    pub committed_edges: usize,
    #[ts(type = "number")]
    pub head_seq: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MergeKnowledgeEntityRequest {
    pub old_entity_id: String,
    pub new_canonical_name: String,
    #[serde(default)]
    pub extra_aliases: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DailyDigestRecord {
    pub id: String,
    pub digest_date: String,
    pub title: String,
    pub markdown: String,
    pub statements: Vec<CitedStatement>,
    #[ts(type = "number")]
    pub unread_stream_count: usize,
    #[ts(type = "number")]
    pub fenced_book_count: usize,
    #[ts(type = "number")]
    pub due_vocab_count: usize,
    #[ts(type = "number")]
    pub generated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct GenerateDailyDigestRequest {
    #[serde(default)]
    pub digest_date: Option<String>,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub provider_id: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ExportTargetKind {
    #[default]
    ObsidianVault,
    MarkdownDir,
}

impl ExportTargetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ObsidianVault => "obsidian_vault",
            Self::MarkdownDir => "markdown_dir",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "markdown_dir" => Self::MarkdownDir,
            _ => Self::ObsidianVault,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ExportConflictKind {
    NotLumiOwned,
    UserModified,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ExportConflictRecord {
    pub rel_path: String,
    pub kind: ExportConflictKind,
    #[serde(default)]
    pub sidecar_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ExportedMarkdownFile {
    pub rel_path: String,
    pub content: String,
    pub content_sha256: String,
    pub spoiler_risk: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct SynthesisExportRequest {
    #[serde(default)]
    pub format: ExportTargetKind,
    #[serde(default)]
    pub include_digests: bool,
    #[serde(default)]
    pub overwrite_conflicts: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SynthesisExportBundle {
    pub format: ExportTargetKind,
    pub files: Vec<ExportedMarkdownFile>,
    #[ts(type = "number")]
    pub entity_count: usize,
    #[ts(type = "number")]
    pub note_count: usize,
    #[ts(type = "number")]
    pub digest_count: usize,
    #[ts(type = "number")]
    pub generated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DirectoryExportReport {
    pub root_path: String,
    #[ts(type = "number")]
    pub written_files: usize,
    #[ts(type = "number")]
    pub skipped_unchanged: usize,
    #[ts(type = "number")]
    pub preserved_user_sections: usize,
    pub conflicts: Vec<ExportConflictRecord>,
}

// ==================== M4 Pillar 3: Zero-Privilege Capability-Gated Plugin Sandbox ====================

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PluginRuntime {
    #[default]
    Declarative,
    Wasm32,
}

impl PluginRuntime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Declarative => "declarative",
            Self::Wasm32 => "wasm32",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "wasm32" => Self::Wasm32,
            _ => Self::Declarative,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PluginDomain {
    Reader,
    Synthesis,
    Stream,
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Capability {
    ReadFencedContext {
        max_spans: u16,
    },
    SaveAgentProposal,
    ReadAnnotations,
    ReadVocabCards,
    EmitExport,
    NetworkFetchAllowlisted {
        hosts: Vec<String>,
    },
    SecretGet {
        secret_key: String,
    },
    LlmInvoke {
        provider_ids: Vec<String>,
        max_tokens_per_call: u32,
        max_calls_per_day: u32,
    },
    EmitDomainCommand {
        ops: Vec<String>,
    },
}

impl Capability {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::ReadFencedContext { .. } => "read_fenced_context",
            Self::SaveAgentProposal => "save_agent_proposal",
            Self::ReadAnnotations => "read_annotations",
            Self::ReadVocabCards => "read_vocab_cards",
            Self::EmitExport => "emit_export",
            Self::NetworkFetchAllowlisted { .. } => "network_fetch_allowlisted",
            Self::SecretGet { .. } => "secret_get",
            Self::LlmInvoke { .. } => "llm_invoke",
            Self::EmitDomainCommand { .. } => "emit_domain_command",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CapabilityRequest {
    pub capability: Capability,
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PluginGlossaryEntry {
    pub canonical_name: String,
    pub entity_kind: KnowledgeEntityKind,
    #[serde(default)]
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PluginContribution {
    ReaderPanel {
        id: String,
        title: String,
        max_spans: u16,
        template_body: String,
    },
    AgentPromptTool {
        id: String,
        name: String,
        description: String,
        max_spans: u16,
        template_body: String,
    },
    NoteSection {
        id: String,
        heading: String,
        template_body: String,
    },
    RulePreset {
        id: String,
        name: String,
        rules: Vec<FilterRule>,
    },
    EntityGlossary {
        id: String,
        entries: Vec<PluginGlossaryEntry>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PluginServiceDescriptor {
    pub id: String,
    pub domain: PluginDomain,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct PluginManifestV1 {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub runtime: PluginRuntime,
    #[serde(default)]
    pub domains: Vec<PluginDomain>,
    #[serde(default)]
    pub capabilities: Vec<CapabilityRequest>,
    #[serde(default)]
    pub contributions: Vec<PluginContribution>,
    #[serde(default)]
    pub services: Vec<PluginServiceDescriptor>,
    #[serde(default)]
    pub entry_sha256: Option<String>,
    pub min_core_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PluginRecord {
    pub plugin_id: String,
    pub manifest: PluginManifestV1,
    pub manifest_sha256: String,
    pub enabled: bool,
    pub granted_capabilities: Vec<Capability>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub publisher_key_id: Option<String>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub publisher_pubkey_fingerprint: Option<String>,
    #[serde(default)]
    pub signature_verified: bool,
    #[serde(default)]
    #[ts(type = "number | null")]
    #[ts(optional = nullable)]
    pub signed_at: Option<i64>,
    #[ts(type = "number")]
    pub installed_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PluginSignatureEnvelopeV1 {
    pub alg: String,
    pub publisher_key_id: String,
    pub pubkey_hex: String,
    pub signature_hex: String,
    #[ts(type = "number")]
    pub signed_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PluginPackageV1 {
    pub package_version: u32,
    pub manifest_raw_json: String,
    pub manifest_sha256: String,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub wasm_base64: Option<String>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub signature: Option<PluginSignatureEnvelopeV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PluginTrustRoot {
    pub key_id: String,
    pub label: String,
    pub pubkey_hex: String,
    pub fingerprint_sha256: String,
    #[ts(type = "number")]
    pub added_at: i64,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub revoked_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AddPluginTrustRootRequest {
    pub key_id: String,
    pub label: String,
    pub pubkey_hex: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PluginRegistryEntryV1 {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub runtime: PluginRuntime,
    pub package_url: String,
    pub manifest_sha256: String,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub entry_sha256: Option<String>,
    pub publisher_key_id: String,
    pub min_core_version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PluginRegistryIndexV1 {
    pub registry_version: u32,
    pub registry_name: String,
    #[ts(type = "number")]
    pub sequence: u64,
    #[ts(type = "number")]
    pub issued_at: i64,
    #[ts(type = "number")]
    pub expires_at: i64,
    pub plugins: Vec<PluginRegistryEntryV1>,
    pub signature: PluginSignatureEnvelopeV1,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct FetchPluginRegistryRequest {
    pub registry_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct InstallPluginFromRegistryRequest {
    pub registry_url: String,
    pub plugin_id: String,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub allow_downgrade: Option<bool>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub allow_publisher_change: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct InstallPluginPackageRequest {
    pub package: PluginPackageV1,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub allow_unsigned_dev: Option<bool>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub allow_downgrade: Option<bool>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub allow_publisher_change: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PutPluginSecretRequest {
    pub secret_key: String,
    pub secret_value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct InstallPluginRequest {
    pub manifest: PluginManifestV1,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub package: Option<PluginPackageV1>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub allow_unsigned_dev: Option<bool>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub allow_downgrade: Option<bool>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub allow_publisher_change: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct GrantPluginCapabilitiesRequest {
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    pub enabled: bool,
    #[serde(default)]
    pub expires_in_days: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct EvaluatePluginRequest {
    #[serde(default)]
    pub document_id: Option<String>,
    #[serde(default)]
    pub contribution_id: Option<String>,
    #[serde(default)]
    pub invoke_capability: Option<Capability>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub user_input: Option<String>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub selection_text: Option<String>,
    #[serde(default)]
    #[ts(type = "number | null")]
    #[ts(optional = nullable)]
    pub fuel_limit: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct EvaluatePluginResponse {
    pub plugin_id: String,
    #[serde(default)]
    pub contribution_id: Option<String>,
    pub rendered_output: String,
    #[serde(default)]
    pub manifest: Option<FenceManifest>,
    #[serde(default)]
    #[ts(type = "number | null")]
    #[ts(optional = nullable)]
    pub fuel_consumed: Option<u64>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub runtime: Option<PluginRuntime>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PluginAuditDecision {
    Allow,
    Deny,
}

impl PluginAuditDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "allow" => Self::Allow,
            _ => Self::Deny,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PluginCapabilityAuditEntry {
    pub id: String,
    pub plugin_id: String,
    pub capability: String,
    pub decision: PluginAuditDecision,
    pub reason: String,
    #[serde(default)]
    pub payload_sha256: Option<String>,
    #[ts(type = "number")]
    pub created_at: i64,
}

// ==================== M5 Pillar 3 & 4: Spoiler-Fenced MCP, Scoped PATs & Hot Backup ====================

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ReadingContextResponse {
    pub document_id: String,
    pub manifest: FenceManifest,
    pub spans: Vec<FencedSpan>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum McpAccessScope {
    #[default]
    ReadFencedOnly,
    ReadAndPropose,
}

impl McpAccessScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadFencedOnly => "read_fenced_only",
            Self::ReadAndPropose => "read_and_propose",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "read_fenced_only" => Some(Self::ReadFencedOnly),
            "read_and_propose" => Some(Self::ReadAndPropose),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct McpTokenSummary {
    pub id: String,
    pub user_id: String,
    pub label: String,
    pub token_prefix: String,
    pub scope: McpAccessScope,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub expires_at: i64,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub last_used_at: Option<i64>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub revoked_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct CreateMcpTokenRequest {
    pub label: String,
    #[serde(default)]
    pub scope: McpAccessScope,
    #[serde(default)]
    pub expires_in_days: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct CreateMcpTokenResponse {
    pub token: McpTokenSummary,
    pub plaintext_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct McpKnowledgeGraphView {
    pub entities: Vec<KnowledgeEntity>,
    pub edges: Vec<KnowledgeEdge>,
    #[ts(type = "number")]
    pub head_seq: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct McpSubmitProposalRequest {
    pub proposal_kind: AgentProposalKind,
    pub title: String,
    pub summary_md: String,
    #[serde(default)]
    pub document_id: Option<String>,
    #[serde(default)]
    pub max_cursor: Option<ReadingCursor>,
    #[serde(default)]
    pub citations: Vec<CitationAnchor>,
    pub command: ProposedDomainCommand,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct BackupBlobEntry {
    pub sha256: String,
    #[ts(type = "number")]
    pub byte_length: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct BackupManifestV1 {
    pub format_version: u32,
    pub app_version: String,
    pub store_epoch: String,
    #[ts(type = "number")]
    pub head_seq: i64,
    #[ts(type = "number")]
    pub events_count: i64,
    #[ts(type = "number")]
    pub documents_count: usize,
    pub sqlite_sha256: String,
    #[ts(type = "number")]
    pub sqlite_byte_length: u64,
    pub blobs: Vec<BackupBlobEntry>,
    #[serde(default)]
    pub uncached_remote_blobs: Vec<String>,
    #[ts(type = "number")]
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct BackupVerifyReport {
    pub ok: bool,
    pub store_epoch: String,
    #[ts(type = "number")]
    pub head_seq: i64,
    #[ts(type = "number")]
    pub events_count: i64,
    #[ts(type = "number")]
    pub documents_count: usize,
    pub sqlite_sha256: String,
    #[ts(type = "number")]
    pub sqlite_byte_length: u64,
    #[ts(type = "number")]
    pub verified_blobs: usize,
    #[serde(default)]
    pub uncached_remote_blobs: Vec<String>,
    #[ts(type = "number")]
    pub elapsed_ms: u64,
}
