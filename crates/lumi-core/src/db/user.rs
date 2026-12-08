use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::coordinates::{
    build_coordinates, chapter_content_sha256, reanchor_quote_nearest_exclusive,
};
use crate::db::{ensure_schema_kind, now_ms, open_wal_connection};
use crate::error::{ErrorCode, LumiError, LumiResult, PUBLIC_SSRF_BLOCKED_MESSAGE};
use crate::fetcher::{compute_backoff_until, compute_next_poll_at};
use crate::intelligence::{
    cluster_cross_source_stories, compute_document_simhash, rerank_anti_bubble, RankableDocument,
};
use crate::models::{
    AgentProvenance, Annotation, ApplyFilterRulesRequest, ApplyFilterRulesResponse, CitationAnchor,
    CommitBatchResponse, DocumentChapterSummary, DocumentChapterView, DocumentCoordinates,
    DocumentKind, DocumentState, DocumentStreamItem, DocumentStreamPage, DocumentStreamQuery,
    DocumentView, DomainCommand, DomainEvent, EventActor, FilterRule, FsrsMemoryState,
    KnowledgeEdge, KnowledgeEntity, KnowledgeEntityKind, KnowledgeRelation, LibraryDocumentMeta,
    LibraryFormat, MediaAttachment, ReadingCursor, RebuildReport, RuleValidationState, SearchHit,
    SiteCaptureRule, Source, SourceCaptureRuleRecord, SourceFetchStatus, SourceKind,
    StoryClusterSummary, StreamCursor, StreamFilterKind, StreamSortMode, Subscription,
    SyncPullResponse, SyncPushResponse, SyncRejectedEvent, SynthesisNote, SynthesisNoteKind,
    TocEntry, ViewMode, VocabCard, VocabCardState, WorkspaceSnapshot, PROTOCOL_VERSION,
};
use crate::rules::{
    plan_ingest_rule_commands, plan_manual_rule_commands, validate_filter_rule_input,
    CompiledFilterRuleSet, RuleEvalContext,
};

const MAX_HLC_FUTURE_DRIFT_MS: i64 = 5 * 60 * 1_000;
const MAX_SYNC_BATCH_BYTES: usize = 960 * 1024;
const MAX_COMMAND_JSON_BYTES: usize = 256 * 1024;
const MAX_CLOCK_JUMP_CLAMP_MS: i64 = 48 * 60 * 60 * 1_000;
const PROJECTION_SCHEMA_VERSION: u32 = 6;

#[derive(Debug, Clone)]
pub struct ScheduledFeedTarget {
    pub source_id: String,
    pub kind: SourceKind,
    pub title: String,
    pub site_url: Option<String>,
    pub feed_url: String,
    pub capture_rule: Option<SiteCaptureRule>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub backoff_until: Option<i64>,
    pub consecutive_failures: u32,
}

#[derive(Debug, Clone)]
pub struct CandidateFeedDocument {
    pub id: String,
    pub canonical_url: Option<String>,
    pub title: String,
    pub author: Option<String>,
    pub summary: String,
    pub content_html: String,
    pub plain_text: String,
    pub published_at: i64,
    pub published_at_estimated: bool,
    pub attachments: Vec<MediaAttachment>,
    pub thread_parent_id: Option<String>,
    pub feed_content_hash: String,
}

pub struct CommitFeedPollSuccess<'a> {
    pub actor: EventActor,
    pub source_id: &'a str,
    pub expected_feed_url: &'a str,
    pub effective_url: &'a str,
    pub require_active_subscription: bool,
    pub detected_kind: Option<SourceKind>,
    pub discovered_title: Option<&'a str>,
    pub discovered_site_url: Option<&'a str>,
    pub etag: Option<&'a str>,
    pub last_modified: Option<&'a str>,
    pub http_status: u16,
    pub now_ms: i64,
    pub poll_interval_ms: i64,
    pub candidates: &'a [CandidateFeedDocument],
}

#[derive(Debug, Clone)]
pub struct SyncPeerRecord {
    pub peer_key: String,
    pub enabled: bool,
    pub auth_paused: bool,
    pub server_url: String,
    pub remote_user_id: Option<String>,
    pub remote_username: Option<String>,
    pub remote_store_epoch: Option<String>,
    pub last_pulled_remote_seq: i64,
    pub last_pushed_local_seq: i64,
    pub remote_head_seq: Option<i64>,
    pub last_synced_at: Option<i64>,
    pub backoff_until: Option<i64>,
    pub consecutive_failures: u32,
    pub last_error: Option<String>,
}

/// Per-user or local-first reading database (`lumi.sqlite`, `schema_kind = "user"`).
/// Every domain state mutation appends to `domain_events` and updates projections
/// inside one atomic `BEGIN IMMEDIATE` transaction.
pub struct UserStore {
    path: PathBuf,
    conn: Mutex<Connection>,
}

impl UserStore {
    pub fn open(path: impl AsRef<Path>) -> LumiResult<Self> {
        let path_buf = path.as_ref().to_path_buf();
        let conn = open_wal_connection(&path_buf)?;
        conn.pragma_update(None, "foreign_keys", "OFF")?;
        ensure_schema_kind(&conn, "user")?;
        Self::migrate(&conn)?;
        let store = Self {
            path: path_buf,
            conn: Mutex::new(conn),
        };
        store.ensure_projection_schema_version()?;
        store.ensure_seed_onboarding()?;
        Ok(store)
    }

    pub fn open_empty(path: impl AsRef<Path>) -> LumiResult<Self> {
        let path_buf = path.as_ref().to_path_buf();
        let conn = open_wal_connection(&path_buf)?;
        conn.pragma_update(None, "foreign_keys", "OFF")?;
        ensure_schema_kind(&conn, "user")?;
        Self::migrate(&conn)?;
        let store = Self {
            path: path_buf,
            conn: Mutex::new(conn),
        };
        store.ensure_projection_schema_version()?;
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn migrate(conn: &Connection) -> LumiResult<()> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS domain_events (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                event_id TEXT NOT NULL UNIQUE,
                hlc_ts INTEGER NOT NULL,
                actor TEXT NOT NULL,
                command_json TEXT NOT NULL,
                origin_peer TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_domain_events_hlc_ts ON domain_events(hlc_ts DESC);

            CREATE TABLE IF NOT EXISTS sources (
                id TEXT PRIMARY KEY NOT NULL,
                kind TEXT NOT NULL,
                title TEXT NOT NULL,
                site_url TEXT,
                feed_url TEXT,
                etag TEXT,
                last_modified TEXT,
                backoff_until INTEGER,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS subscriptions (
                id TEXT PRIMARY KEY NOT NULL,
                source_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
                folder TEXT NOT NULL,
                title_override TEXT,
                view_mode TEXT NOT NULL,
                is_muted INTEGER NOT NULL DEFAULT 0,
                is_paused INTEGER NOT NULL DEFAULT 0,
                sort_order INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_subscriptions_source_id ON subscriptions(source_id);

            CREATE TABLE IF NOT EXISTS documents (
                id TEXT PRIMARY KEY NOT NULL,
                source_id TEXT REFERENCES sources(id) ON DELETE SET NULL,
                kind TEXT NOT NULL CHECK (kind IN ('stream_item', 'library_item')),
                canonical_url TEXT,
                title TEXT NOT NULL,
                author TEXT,
                summary TEXT NOT NULL,
                content_html TEXT NOT NULL,
                plain_text TEXT NOT NULL,
                feed_content_hash TEXT,
                has_extracted_content INTEGER NOT NULL DEFAULT 0,
                published_at INTEGER NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_documents_published_at ON documents(published_at DESC);
            CREATE INDEX IF NOT EXISTS idx_documents_kind ON documents(kind);
            CREATE INDEX IF NOT EXISTS idx_documents_source_id ON documents(source_id);

            CREATE TABLE IF NOT EXISTS document_states (
                document_id TEXT PRIMARY KEY NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
                is_read INTEGER NOT NULL DEFAULT 0,
                is_starred INTEGER NOT NULL DEFAULT 0,
                read_later_at INTEGER,
                progress_observed_at INTEGER,
                cursor_json TEXT,
                read_hlc INTEGER NOT NULL DEFAULT 0,
                starred_hlc INTEGER NOT NULL DEFAULT 0,
                later_hlc INTEGER NOT NULL DEFAULT 0,
                cursor_hlc INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS document_coordinates (
                document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
                chapter_index INTEGER NOT NULL,
                block_offsets_json TEXT NOT NULL,
                sentence_offsets_json TEXT NOT NULL,
                PRIMARY KEY (document_id, chapter_index)
            );

            CREATE TABLE IF NOT EXISTS annotations (
                id TEXT PRIMARY KEY NOT NULL,
                document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
                chapter_index INTEGER NOT NULL,
                start_block INTEGER NOT NULL,
                start_sentence INTEGER NOT NULL,
                end_block INTEGER NOT NULL,
                end_sentence INTEGER NOT NULL,
                quote_text TEXT NOT NULL,
                note_text TEXT NOT NULL,
                color TEXT NOT NULL,
                revision_id TEXT,
                origin_revision_id TEXT,
                origin_start_block INTEGER,
                origin_start_sentence INTEGER,
                origin_end_block INTEGER,
                origin_end_sentence INTEGER,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_annotations_document_id ON annotations(document_id);

            CREATE TABLE IF NOT EXISTS deleted_tombstones (
                entity_kind TEXT NOT NULL,
                entity_id TEXT NOT NULL,
                deleted_hlc INTEGER NOT NULL,
                deleted_event_id TEXT NOT NULL DEFAULT '',
                PRIMARY KEY (entity_kind, entity_id)
            );

            -- M2 declarative CSS site capture rules (intentionally NO FK to `sources` so
            -- out-of-order multi-peer event replay never fails on FK constraints).
            CREATE TABLE IF NOT EXISTS source_capture_rules (
                source_id TEXT PRIMARY KEY NOT NULL,
                rule_json TEXT NOT NULL,
                catalog_id TEXT,
                updated_at INTEGER NOT NULL,
                updated_event_id TEXT NOT NULL DEFAULT ''
            );

            -- M2 event-sourced IF-THEN filter & automation rules.
            CREATE TABLE IF NOT EXISTS filter_rules (
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1,
                priority INTEGER NOT NULL DEFAULT 0,
                rule_json TEXT NOT NULL,
                validation_state TEXT NOT NULL DEFAULT 'valid',
                invalid_reason TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                updated_event_id TEXT NOT NULL DEFAULT ''
            );

            -- M2 per-document view_mode override (decoupled so SetDocumentViewMode survives
            -- re-ingest and out-of-order sync arrival cleanly).
            CREATE TABLE IF NOT EXISTS document_view_overrides (
                document_id TEXT PRIMARY KEY NOT NULL,
                view_mode TEXT,
                updated_hlc INTEGER NOT NULL,
                updated_event_id TEXT NOT NULL DEFAULT ''
            );

            CREATE TABLE IF NOT EXISTS document_library_promotions (
                document_id TEXT PRIMARY KEY NOT NULL,
                promoted_hlc INTEGER NOT NULL,
                promoted_event_id TEXT NOT NULL DEFAULT ''
            );

            CREATE TABLE IF NOT EXISTS document_extracted_contents (
                document_id TEXT PRIMARY KEY NOT NULL,
                title TEXT,
                author TEXT,
                summary TEXT,
                content_html TEXT NOT NULL,
                plain_text TEXT NOT NULL,
                updated_hlc INTEGER NOT NULL,
                updated_event_id TEXT NOT NULL DEFAULT ''
            );

            -- Operational HTTP cache & scheduler backoff state (intentionally NO foreign key
            -- cascade to `sources` so `rebuild_projections()` never wipes ETag / backoff state).
            CREATE TABLE IF NOT EXISTS source_fetch_states (
                source_id TEXT PRIMARY KEY NOT NULL,
                fetched_url TEXT,
                effective_url TEXT,
                etag TEXT,
                last_modified TEXT,
                backoff_until INTEGER,
                consecutive_failures INTEGER NOT NULL DEFAULT 0,
                last_fetched_at INTEGER,
                last_http_status INTEGER,
                last_error TEXT,
                next_poll_at INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_source_fetch_next_poll ON source_fetch_states(next_poll_at);

            -- Operational desktop <-> lumid delta sync peer cursor state.
            CREATE TABLE IF NOT EXISTS sync_peers (
                peer_key TEXT PRIMARY KEY NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 0,
                auth_paused INTEGER NOT NULL DEFAULT 0,
                server_url TEXT NOT NULL,
                remote_user_id TEXT,
                remote_username TEXT,
                remote_store_epoch TEXT,
                last_pulled_remote_seq INTEGER NOT NULL DEFAULT 0,
                last_pushed_local_seq INTEGER NOT NULL DEFAULT 0,
                remote_head_seq INTEGER,
                last_synced_at INTEGER,
                backoff_until INTEGER,
                consecutive_failures INTEGER NOT NULL DEFAULT 0,
                last_error TEXT
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS documents_fts USING fts5(
                document_id UNINDEXED,
                title,
                summary,
                plain_text,
                tokenize = 'trigram'
            );",
        )?;

        ensure_column_exists(conn, "domain_events", "origin_peer", "TEXT")?;
        ensure_column_exists(conn, "documents", "feed_content_hash", "TEXT")?;
        ensure_column_exists(
            conn,
            "documents",
            "has_extracted_content",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column_exists(
            conn,
            "documents",
            "ingest_hlc",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column_exists(
            conn,
            "sync_peers",
            "auth_paused",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column_exists(
            conn,
            "document_states",
            "read_hlc",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column_exists(
            conn,
            "document_states",
            "starred_hlc",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column_exists(
            conn,
            "document_states",
            "later_hlc",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column_exists(
            conn,
            "document_states",
            "cursor_hlc",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column_exists(
            conn,
            "deleted_tombstones",
            "deleted_event_id",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        ensure_column_exists(
            conn,
            "documents",
            "attachments_json",
            "TEXT NOT NULL DEFAULT '[]'",
        )?;
        ensure_column_exists(conn, "documents", "thread_parent_id", "TEXT")?;
        ensure_column_exists(
            conn,
            "documents",
            "published_at_estimated",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column_exists(conn, "documents", "simhash", "INTEGER")?;
        ensure_column_exists(
            conn,
            "sources",
            "updated_event_id",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        ensure_column_exists(
            conn,
            "subscriptions",
            "updated_event_id",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        ensure_column_exists(
            conn,
            "documents",
            "ingest_event_id",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        ensure_column_exists(
            conn,
            "document_states",
            "read_event_id",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        ensure_column_exists(
            conn,
            "document_states",
            "starred_event_id",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        ensure_column_exists(
            conn,
            "document_states",
            "later_event_id",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        ensure_column_exists(
            conn,
            "document_states",
            "cursor_event_id",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        ensure_column_exists(conn, "document_states", "text_obs", "INTEGER")?;
        ensure_column_exists(conn, "document_states", "media_obs", "INTEGER")?;
        ensure_column_exists(conn, "document_states", "media_position_ms", "INTEGER")?;
        ensure_column_exists(
            conn,
            "document_states",
            "media_hlc",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column_exists(
            conn,
            "document_states",
            "media_event_id",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        ensure_column_exists(conn, "document_states", "media_scroll_ratio", "REAL")?;
        ensure_column_exists(
            conn,
            "annotations",
            "updated_event_id",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_documents_keyset ON documents(published_at DESC, id DESC);
             CREATE INDEX IF NOT EXISTS idx_documents_source_keyset ON documents(source_id, published_at DESC, id DESC);

             -- ==================== M3 DOMAIN PROJECTION TABLES ====================
             CREATE TABLE IF NOT EXISTS library_document_meta (
                 document_id TEXT PRIMARY KEY NOT NULL,
                 format TEXT NOT NULL,
                 blob_sha256 TEXT,
                 blob_mime TEXT,
                 blob_bytes INTEGER,
                 total_chapters INTEGER NOT NULL DEFAULT 1,
                 linear_chapters INTEGER NOT NULL DEFAULT 1,
                 toc_json TEXT NOT NULL DEFAULT '[]',
                 language TEXT,
                 isbn TEXT,
                 publisher TEXT,
                 revision_id TEXT NOT NULL,
                 updated_hlc INTEGER NOT NULL,
                 updated_event_id TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX IF NOT EXISTS idx_library_meta_blob_sha256 ON library_document_meta(blob_sha256);

             CREATE TABLE IF NOT EXISTS document_chapter_parts (
                 document_id TEXT NOT NULL,
                 revision_id TEXT NOT NULL,
                 chapter_index INTEGER NOT NULL,
                 part_index INTEGER NOT NULL,
                 total_parts INTEGER NOT NULL,
                 title TEXT NOT NULL,
                 content_html_part TEXT NOT NULL,
                 plain_text_part TEXT NOT NULL,
                 is_nonlinear INTEGER NOT NULL DEFAULT 0,
                 source_href TEXT,
                 chapter_key TEXT,
                 expected_chapter_sha256 TEXT,
                 expected_char_count INTEGER,
                 updated_hlc INTEGER NOT NULL,
                 updated_event_id TEXT NOT NULL DEFAULT '',
                 PRIMARY KEY (document_id, revision_id, chapter_index, part_index)
             );

             CREATE TABLE IF NOT EXISTS document_chapters (
                 document_id TEXT NOT NULL,
                 chapter_index INTEGER NOT NULL,
                 revision_id TEXT NOT NULL,
                 title TEXT NOT NULL,
                 content_html TEXT NOT NULL,
                 plain_text TEXT NOT NULL,
                 content_sha256 TEXT NOT NULL,
                 is_nonlinear INTEGER NOT NULL DEFAULT 0,
                 source_href TEXT,
                 chapter_key TEXT,
                 char_count INTEGER NOT NULL DEFAULT 0,
                 block_count INTEGER NOT NULL DEFAULT 1,
                 sentence_count INTEGER NOT NULL DEFAULT 1,
                 updated_hlc INTEGER NOT NULL,
                 updated_event_id TEXT NOT NULL DEFAULT '',
                 PRIMARY KEY (document_id, chapter_index)
             );

             CREATE TABLE IF NOT EXISTS vocab_cards (
                 id TEXT PRIMARY KEY NOT NULL,
                 word TEXT NOT NULL,
                 normalized_lemma TEXT NOT NULL,
                 phonetic TEXT,
                 definition TEXT NOT NULL,
                 translation TEXT,
                 document_id TEXT,
                 chapter_index INTEGER NOT NULL DEFAULT 0,
                 block_index INTEGER NOT NULL DEFAULT 0,
                 sentence_index INTEGER NOT NULL DEFAULT 0,
                 context_sentence TEXT NOT NULL DEFAULT '',
                 source_title TEXT,
                 stability REAL NOT NULL DEFAULT 0.0,
                 difficulty REAL NOT NULL DEFAULT 5.0,
                 elapsed_days REAL NOT NULL DEFAULT 0.0,
                 scheduled_days REAL NOT NULL DEFAULT 0.0,
                 reps INTEGER NOT NULL DEFAULT 0,
                 lapses INTEGER NOT NULL DEFAULT 0,
                 card_state TEXT NOT NULL DEFAULT 'new',
                 due_at INTEGER NOT NULL DEFAULT 0,
                 last_reviewed_at INTEGER,
                 created_at INTEGER NOT NULL,
                 meta_hlc INTEGER NOT NULL,
                 meta_event_id TEXT NOT NULL DEFAULT '',
                 fsrs_hlc INTEGER NOT NULL,
                 fsrs_event_id TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX IF NOT EXISTS idx_vocab_cards_due_at ON vocab_cards(due_at ASC);
             CREATE INDEX IF NOT EXISTS idx_vocab_cards_lemma ON vocab_cards(normalized_lemma);

             CREATE TABLE IF NOT EXISTS vocab_reviews (
                 id TEXT PRIMARY KEY NOT NULL,
                 card_id TEXT NOT NULL,
                 rating TEXT NOT NULL,
                 reviewed_at INTEGER NOT NULL,
                 scheduled_days REAL NOT NULL,
                 elapsed_days REAL NOT NULL DEFAULT 0.0,
                 reps INTEGER NOT NULL DEFAULT 0,
                 lapses INTEGER NOT NULL DEFAULT 0,
                 card_state TEXT NOT NULL DEFAULT 'review',
                 next_due_at INTEGER NOT NULL,
                 stability REAL NOT NULL,
                 difficulty REAL NOT NULL,
                 event_hlc INTEGER NOT NULL,
                 event_id TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX IF NOT EXISTS idx_vocab_reviews_card_id ON vocab_reviews(card_id, reviewed_at DESC);

             -- ==================== M3 OPERATIONAL / CACHE TABLES ====================
             CREATE TABLE IF NOT EXISTS blob_objects (
                 sha256 TEXT PRIMARY KEY NOT NULL,
                 byte_length INTEGER NOT NULL,
                 mime TEXT NOT NULL,
                 state TEXT NOT NULL CHECK (state IN ('incoming', 'ready')),
                 received_bytes INTEGER NOT NULL DEFAULT 0,
                 updated_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS blob_upload_sessions (
                 upload_id TEXT PRIMARY KEY NOT NULL,
                 sha256 TEXT NOT NULL,
                 byte_length INTEGER NOT NULL,
                 mime TEXT NOT NULL,
                 received_bytes INTEGER NOT NULL DEFAULT 0,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS translation_blocks (
                 content_sha256 TEXT NOT NULL,
                 chapter_index INTEGER NOT NULL,
                 block_index INTEGER NOT NULL,
                 target_lang TEXT NOT NULL,
                 provider_id TEXT NOT NULL,
                 block_sha256 TEXT NOT NULL,
                 translated_text TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 PRIMARY KEY (content_sha256, chapter_index, block_index, target_lang, provider_id)
             );
             CREATE INDEX IF NOT EXISTS idx_translation_blocks_bsha
                 ON translation_blocks(block_sha256, target_lang, provider_id);

             CREATE TABLE IF NOT EXISTS translation_jobs (
                 job_key TEXT PRIMARY KEY NOT NULL,
                 document_id TEXT NOT NULL,
                 content_sha256 TEXT NOT NULL,
                 chapter_index INTEGER NOT NULL,
                 block_index INTEGER NOT NULL,
                 block_sha256 TEXT NOT NULL,
                 target_lang TEXT NOT NULL,
                 provider_id TEXT NOT NULL,
                 priority INTEGER NOT NULL DEFAULT 0,
                 state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'done', 'failed')),
                 last_error TEXT,
                 updated_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_translation_jobs_sched
                 ON translation_jobs(state, priority DESC, updated_at ASC);

             CREATE TABLE IF NOT EXISTS translation_providers (
                 id TEXT PRIMARY KEY NOT NULL,
                 name TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 endpoint_url TEXT,
                 model TEXT,
                 allow_private_endpoint INTEGER NOT NULL DEFAULT 0,
                 enabled INTEGER NOT NULL DEFAULT 1,
                 updated_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS translation_provider_runtime (
                 provider_id TEXT PRIMARY KEY NOT NULL,
                 consecutive_failures INTEGER NOT NULL DEFAULT 0,
                 backoff_until INTEGER,
                 last_latency_ms INTEGER,
                 last_error TEXT,
                 updated_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS dictionary_entries (
                 word_lower TEXT NOT NULL,
                 word TEXT NOT NULL,
                 phonetic TEXT,
                 pos TEXT,
                 definition TEXT NOT NULL,
                 translation TEXT,
                 exchange TEXT,
                 PRIMARY KEY (word_lower)
             );
             CREATE INDEX IF NOT EXISTS idx_dictionary_prefix ON dictionary_entries(word_lower);

             CREATE TABLE IF NOT EXISTS e2ee_config (
                 singleton_id INTEGER PRIMARY KEY CHECK (singleton_id = 1),
                 enabled INTEGER NOT NULL DEFAULT 0,
                 backend TEXT NOT NULL DEFAULT 'web_dav',
                 endpoint_url TEXT NOT NULL DEFAULT '',
                 bucket_or_root TEXT NOT NULL DEFAULT '',
                 region TEXT,
                 allow_private_endpoint INTEGER NOT NULL DEFAULT 0,
                 store_epoch TEXT,
                 vault_id_hex TEXT,
                 local_peer_id_hex TEXT,
                 min_wrap_generation INTEGER NOT NULL DEFAULT 0,
                 last_pushed_local_seq INTEGER NOT NULL DEFAULT 0,
                 last_synced_at INTEGER,
                 last_error TEXT
             );

             CREATE TABLE IF NOT EXISTS e2ee_peers (
                 peer_hmac_hex TEXT PRIMARY KEY NOT NULL,
                 peer_id_hex TEXT,
                 last_pack_seq INTEGER NOT NULL DEFAULT 0,
                 last_seen_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS e2ee_processed_packs (
                 peer_hmac_hex TEXT NOT NULL,
                 pack_seq INTEGER NOT NULL,
                 pack_id_hex TEXT NOT NULL,
                 processed_at INTEGER NOT NULL,
                 PRIMARY KEY (peer_hmac_hex, pack_seq, pack_id_hex)
             );

             CREATE TABLE IF NOT EXISTS e2ee_outbox (
                 pack_seq INTEGER PRIMARY KEY NOT NULL,
                 pack_id_hex TEXT NOT NULL,
                 min_local_seq INTEGER NOT NULL,
                 max_local_seq INTEGER NOT NULL,
                 sealed_bytes BLOB NOT NULL,
                 uploaded INTEGER NOT NULL DEFAULT 0,
                 created_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS e2ee_synced_blobs (
                 blob_sha256 TEXT PRIMARY KEY NOT NULL,
                 remote_hmac_hex TEXT NOT NULL,
                 byte_length INTEGER NOT NULL,
                 synced_at INTEGER NOT NULL
             );

             -- ==================== M4 METADATA TABLE ====================
             CREATE TABLE IF NOT EXISTS lumi_meta (
                 key TEXT PRIMARY KEY NOT NULL,
                 value TEXT NOT NULL
             );

             -- ==================== M4 DOMAIN PROJECTION TABLES ====================
             CREATE TABLE IF NOT EXISTS knowledge_entities (
                 id TEXT PRIMARY KEY NOT NULL,
                 entity_kind TEXT NOT NULL,
                 canonical_name TEXT NOT NULL,
                 name_norm TEXT NOT NULL,
                 aliases_json TEXT NOT NULL DEFAULT '[]',
                 description TEXT NOT NULL DEFAULT '',
                 updated_hlc INTEGER NOT NULL,
                 updated_event_id TEXT NOT NULL DEFAULT '',
                 user_hlc INTEGER NOT NULL DEFAULT 0,
                 user_event_id TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX IF NOT EXISTS idx_knowledge_entities_kind_norm
                 ON knowledge_entities(entity_kind, name_norm);

             CREATE TABLE IF NOT EXISTS knowledge_edges (
                 id TEXT PRIMARY KEY NOT NULL,
                 triple_key TEXT NOT NULL UNIQUE,
                 relation TEXT NOT NULL,
                 from_entity_id TEXT NOT NULL,
                 to_entity_id TEXT NOT NULL,
                 strength_milli INTEGER NOT NULL DEFAULT 500,
                 evidence_json TEXT NOT NULL DEFAULT '[]',
                 updated_hlc INTEGER NOT NULL,
                 updated_event_id TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX IF NOT EXISTS idx_knowledge_edges_from
                 ON knowledge_edges(from_entity_id);
             CREATE INDEX IF NOT EXISTS idx_knowledge_edges_to
                 ON knowledge_edges(to_entity_id);

             CREATE TABLE IF NOT EXISTS synthesis_notes (
                 id TEXT PRIMARY KEY NOT NULL,
                 title TEXT NOT NULL,
                 note_kind TEXT NOT NULL,
                 markdown TEXT NOT NULL,
                 entity_ids_json TEXT NOT NULL DEFAULT '[]',
                 provenance_json TEXT,
                 updated_hlc INTEGER NOT NULL,
                 updated_event_id TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX IF NOT EXISTS idx_synthesis_notes_updated
                 ON synthesis_notes(updated_hlc DESC, id ASC);

             CREATE TABLE IF NOT EXISTS synthesis_note_anchors (
                 note_id TEXT NOT NULL,
                 ordinal INTEGER NOT NULL,
                 document_id TEXT NOT NULL,
                 revision_id TEXT NOT NULL,
                 chapter_index INTEGER NOT NULL,
                 block_index INTEGER NOT NULL,
                 sentence_index INTEGER NOT NULL,
                 char_start INTEGER NOT NULL,
                 char_end INTEGER NOT NULL,
                 quote_sha256 TEXT NOT NULL,
                 quote_prefix TEXT NOT NULL,
                 PRIMARY KEY (note_id, ordinal)
             );
             CREATE INDEX IF NOT EXISTS idx_synthesis_note_anchors_doc
                 ON synthesis_note_anchors(document_id, chapter_index);

             -- ==================== M4 OPERATIONAL / CACHE TABLES ====================
             CREATE TABLE IF NOT EXISTS retrieval_spans (
                 span_id TEXT PRIMARY KEY NOT NULL,
                 document_id TEXT NOT NULL,
                 revision_id TEXT NOT NULL,
                 chapter_index INTEGER NOT NULL,
                 is_nonlinear INTEGER NOT NULL DEFAULT 0,
                 granularity TEXT NOT NULL CHECK (granularity IN ('sentence', 'block')),
                 block_index INTEGER NOT NULL,
                 sentence_index INTEGER NOT NULL,
                 char_start INTEGER NOT NULL,
                 char_end INTEGER NOT NULL,
                 chapter_title TEXT,
                 text TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_retrieval_spans_doc_rev_ch
                 ON retrieval_spans(document_id, revision_id, chapter_index, char_end);
             CREATE INDEX IF NOT EXISTS idx_retrieval_spans_doc_coord
                 ON retrieval_spans(document_id, revision_id, granularity, chapter_index, block_index, sentence_index);

             CREATE VIRTUAL TABLE IF NOT EXISTS spans_fts USING fts5(
                 span_id UNINDEXED,
                 document_id UNINDEXED,
                 revision_id UNINDEXED,
                 text,
                 tokenize = 'trigram'
             );

             CREATE TABLE IF NOT EXISTS chapter_anchor_refs (
                 document_id TEXT NOT NULL,
                 revision_id TEXT NOT NULL,
                 anchor_chapter_index INTEGER NOT NULL,
                 anchor_char_offset INTEGER NOT NULL,
                 footnote_chapter_index INTEGER NOT NULL,
                 PRIMARY KEY (document_id, revision_id, anchor_chapter_index, anchor_char_offset, footnote_chapter_index)
             );
             CREATE INDEX IF NOT EXISTS idx_chapter_anchor_refs_lookup
                 ON chapter_anchor_refs(document_id, revision_id, footnote_chapter_index, anchor_chapter_index, anchor_char_offset);

             CREATE TABLE IF NOT EXISTS chapter_fragment_offsets (
                 document_id TEXT NOT NULL,
                 revision_id TEXT NOT NULL,
                 chapter_index INTEGER NOT NULL,
                 fragment_id TEXT NOT NULL,
                 char_offset INTEGER NOT NULL,
                 PRIMARY KEY (document_id, revision_id, chapter_index, fragment_id)
             );

             CREATE TABLE IF NOT EXISTS retrieval_index_state (
                 document_id TEXT PRIMARY KEY NOT NULL,
                 revision_id TEXT NOT NULL,
                 chapters_digest TEXT NOT NULL,
                 index_algo_version INTEGER NOT NULL DEFAULT 1,
                 updated_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS fence_settings (
                 singleton_id INTEGER PRIMARY KEY CHECK (singleton_id = 1),
                 strictness TEXT NOT NULL DEFAULT 'sentence',
                 anchor_policy TEXT NOT NULL DEFAULT 'follow_cursor',
                 pinned_chapter INTEGER,
                 pinned_block INTEGER,
                 pinned_sentence INTEGER,
                 updated_at INTEGER NOT NULL DEFAULT 0
             );

             CREATE TABLE IF NOT EXISTS fence_watermarks (
                 document_id TEXT NOT NULL,
                 revision_id TEXT NOT NULL,
                 chapter_index INTEGER NOT NULL,
                 block_index INTEGER NOT NULL,
                 sentence_index INTEGER NOT NULL,
                 char_limit INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL,
                 PRIMARY KEY (document_id, revision_id)
             );

             CREATE TABLE IF NOT EXISTS agent_threads (
                 id TEXT PRIMARY KEY NOT NULL,
                 document_id TEXT,
                 title TEXT NOT NULL,
                 purpose TEXT NOT NULL,
                 fence_fingerprint TEXT NOT NULL,
                 provider_id TEXT,
                 model_id TEXT,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL,
                 owner_tag TEXT NOT NULL DEFAULT 'first_party'
             );
             CREATE INDEX IF NOT EXISTS idx_agent_threads_doc
                 ON agent_threads(document_id, updated_at DESC);

             CREATE TABLE IF NOT EXISTS agent_messages (
                 id TEXT PRIMARY KEY NOT NULL,
                 thread_id TEXT NOT NULL,
                 role TEXT NOT NULL,
                 content TEXT NOT NULL,
                 citations_json TEXT NOT NULL DEFAULT '[]',
                 statements_json TEXT NOT NULL DEFAULT '[]',
                 created_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_agent_messages_thread
                 ON agent_messages(thread_id, created_at ASC, id ASC);

             CREATE TABLE IF NOT EXISTS agent_proposals (
                 id TEXT PRIMARY KEY NOT NULL,
                 proposal_kind TEXT NOT NULL,
                 payload_json TEXT NOT NULL,
                 fence_fingerprint TEXT NOT NULL,
                 scan_scope TEXT NOT NULL DEFAULT 'full',
                 state TEXT NOT NULL DEFAULT 'needs_confirmation',
                 proposer_kind TEXT NOT NULL DEFAULT 'synthesis',
                 proposer_id TEXT NOT NULL DEFAULT 'lumi-synthesis',
                 target_cas_sha256 TEXT,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_agent_proposals_state
                 ON agent_proposals(state, updated_at DESC);

             CREATE TABLE IF NOT EXISTS ai_providers (
                 id TEXT PRIMARY KEY NOT NULL,
                 name TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 endpoint_url TEXT,
                 model TEXT,
                 allow_private_endpoint INTEGER NOT NULL DEFAULT 0,
                 enabled INTEGER NOT NULL DEFAULT 1,
                 max_context_chars INTEGER NOT NULL DEFAULT 24000,
                 updated_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS ai_provider_runtime (
                 provider_id TEXT PRIMARY KEY NOT NULL,
                 consecutive_failures INTEGER NOT NULL DEFAULT 0,
                 backoff_until INTEGER,
                 last_latency_ms INTEGER,
                 last_error TEXT,
                 updated_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS ai_egress_grants (
                 grant_id TEXT PRIMARY KEY NOT NULL,
                 provider_id TEXT NOT NULL,
                 scope_kind TEXT NOT NULL,
                 scope_id TEXT NOT NULL,
                 allow_metadata INTEGER NOT NULL DEFAULT 0,
                 allow_body INTEGER NOT NULL DEFAULT 0,
                 created_at INTEGER NOT NULL,
                 expires_at INTEGER,
                 UNIQUE(provider_id, scope_kind, scope_id)
             );
             CREATE INDEX IF NOT EXISTS idx_ai_egress_grants_lookup
                 ON ai_egress_grants(provider_id, scope_kind, scope_id);

             CREATE TABLE IF NOT EXISTS ai_egress_log (
                 id TEXT PRIMARY KEY NOT NULL,
                 provider_id TEXT NOT NULL,
                 document_id TEXT,
                 session_id TEXT,
                 fence_fingerprint TEXT NOT NULL,
                 grant_id TEXT,
                 span_count INTEGER NOT NULL,
                 prompt_chars INTEGER NOT NULL,
                 prompt_sha256 TEXT NOT NULL,
                 response_chars INTEGER NOT NULL,
                 fence_scan TEXT NOT NULL,
                 outcome TEXT NOT NULL,
                 created_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_ai_egress_log_created
                 ON ai_egress_log(created_at DESC);

             CREATE TABLE IF NOT EXISTS daily_digests (
                 id TEXT PRIMARY KEY NOT NULL,
                 digest_date TEXT NOT NULL UNIQUE,
                 title TEXT NOT NULL,
                 markdown TEXT NOT NULL,
                 statements_json TEXT NOT NULL DEFAULT '[]',
                 unread_stream_count INTEGER NOT NULL DEFAULT 0,
                 fenced_book_count INTEGER NOT NULL DEFAULT 0,
                 due_vocab_count INTEGER NOT NULL DEFAULT 0,
                 generated_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_daily_digests_date
                 ON daily_digests(digest_date DESC);

             CREATE TABLE IF NOT EXISTS cluster_runs (
                 run_id TEXT PRIMARY KEY NOT NULL,
                 method TEXT NOT NULL,
                 params_hash TEXT NOT NULL,
                 corpus_hash TEXT NOT NULL,
                 entity_count INTEGER NOT NULL,
                 created_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_cluster_runs_created
                 ON cluster_runs(created_at DESC, run_id DESC);

             CREATE TABLE IF NOT EXISTS topic_clusters (
                 run_id TEXT NOT NULL,
                 cluster_id TEXT NOT NULL,
                 label TEXT NOT NULL,
                 entity_ids_json TEXT NOT NULL DEFAULT '[]',
                 cohesion REAL NOT NULL DEFAULT 0.0,
                 size INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (run_id, cluster_id)
             );

             CREATE TABLE IF NOT EXISTS entity_mentions (
                 entity_id TEXT NOT NULL,
                 document_id TEXT NOT NULL,
                 revision_id TEXT NOT NULL,
                 chapter_index INTEGER NOT NULL,
                 block_index INTEGER NOT NULL,
                 sentence_index INTEGER NOT NULL,
                 mention_count INTEGER NOT NULL DEFAULT 1,
                 updated_at INTEGER NOT NULL,
                 PRIMARY KEY (entity_id, document_id, revision_id, chapter_index, block_index, sentence_index)
             );

             CREATE TABLE IF NOT EXISTS export_targets (
                 id TEXT PRIMARY KEY NOT NULL,
                 kind TEXT NOT NULL,
                 root_path TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS export_state (
                 target_id TEXT NOT NULL,
                 item_id TEXT NOT NULL,
                 rel_path TEXT NOT NULL,
                 content_sha256 TEXT NOT NULL,
                 user_modified INTEGER NOT NULL DEFAULT 0,
                 updated_at INTEGER NOT NULL,
                 PRIMARY KEY (target_id, item_id)
             );

             CREATE TABLE IF NOT EXISTS plugin_manifests (
                 plugin_id TEXT PRIMARY KEY NOT NULL,
                 manifest_json TEXT NOT NULL,
                 manifest_sha256 TEXT NOT NULL,
                 manifest_raw_json TEXT,
                 wasm_bytecode BLOB,
                 publisher_key_id TEXT,
                 publisher_pubkey_fingerprint TEXT,
                 signature_verified INTEGER NOT NULL DEFAULT 0,
                 signed_at INTEGER,
                 enabled INTEGER NOT NULL DEFAULT 0,
                 installed_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS local_plugin_trust_roots (
                 key_id TEXT PRIMARY KEY NOT NULL,
                 label TEXT NOT NULL,
                 pubkey_hex TEXT NOT NULL UNIQUE,
                 fingerprint_sha256 TEXT NOT NULL UNIQUE,
                 added_at INTEGER NOT NULL,
                 revoked_at INTEGER
             );

             CREATE TABLE IF NOT EXISTS plugin_registry_watermarks (
                 registry_url TEXT NOT NULL,
                 publisher_key_id TEXT NOT NULL,
                 max_sequence INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL,
                 PRIMARY KEY (registry_url, publisher_key_id)
             );

             CREATE TABLE IF NOT EXISTS plugin_grants (
                 plugin_id TEXT PRIMARY KEY NOT NULL,
                 capabilities_json TEXT NOT NULL DEFAULT '[]',
                 enabled INTEGER NOT NULL DEFAULT 0,
                 expires_at INTEGER,
                 updated_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS plugin_capability_audit (
                 id TEXT PRIMARY KEY NOT NULL,
                 plugin_id TEXT NOT NULL,
                 capability TEXT NOT NULL,
                 decision TEXT NOT NULL CHECK (decision IN ('allow', 'deny')),
                 reason TEXT NOT NULL,
                 payload_sha256 TEXT,
                 created_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_plugin_audit_plugin_time
                 ON plugin_capability_audit(plugin_id, created_at DESC, id DESC);
             CREATE INDEX IF NOT EXISTS idx_plugin_audit_time
                 ON plugin_capability_audit(created_at DESC, id DESC);

             CREATE TABLE IF NOT EXISTS plugin_security_counters (
                 plugin_id TEXT NOT NULL,
                 counter_kind TEXT NOT NULL,
                 bucket_id TEXT NOT NULL,
                 event_ts INTEGER NOT NULL,
                 PRIMARY KEY (plugin_id, counter_kind, bucket_id)
             );
             CREATE INDEX IF NOT EXISTS idx_plugin_security_counters_lookup
                 ON plugin_security_counters(plugin_id, counter_kind, event_ts DESC);",
        )?;
        ensure_column_exists(conn, "document_chapter_parts", "chapter_key", "TEXT")?;
        ensure_column_exists(
            conn,
            "document_chapter_parts",
            "expected_chapter_sha256",
            "TEXT",
        )?;
        ensure_column_exists(
            conn,
            "document_chapter_parts",
            "expected_char_count",
            "INTEGER",
        )?;
        ensure_column_exists(conn, "document_chapters", "chapter_key", "TEXT")?;
        ensure_column_exists(conn, "e2ee_config", "store_epoch", "TEXT")?;
        ensure_column_exists(
            conn,
            "vocab_reviews",
            "elapsed_days",
            "REAL NOT NULL DEFAULT 0.0",
        )?;
        ensure_column_exists(conn, "vocab_reviews", "reps", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column_exists(
            conn,
            "vocab_reviews",
            "lapses",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column_exists(
            conn,
            "vocab_reviews",
            "card_state",
            "TEXT NOT NULL DEFAULT 'review'",
        )?;
        ensure_column_exists(conn, "plugin_manifests", "manifest_raw_json", "TEXT")?;
        ensure_column_exists(conn, "plugin_manifests", "wasm_bytecode", "BLOB")?;
        ensure_column_exists(conn, "plugin_manifests", "publisher_key_id", "TEXT")?;
        ensure_column_exists(
            conn,
            "plugin_manifests",
            "publisher_pubkey_fingerprint",
            "TEXT",
        )?;
        ensure_column_exists(
            conn,
            "plugin_manifests",
            "signature_verified",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column_exists(conn, "plugin_manifests", "signed_at", "INTEGER")?;
        ensure_column_exists(
            conn,
            "agent_threads",
            "owner_tag",
            "TEXT NOT NULL DEFAULT 'first_party'",
        )?;
        ensure_column_exists(
            conn,
            "agent_proposals",
            "proposer_kind",
            "TEXT NOT NULL DEFAULT 'synthesis'",
        )?;
        ensure_column_exists(
            conn,
            "agent_proposals",
            "proposer_id",
            "TEXT NOT NULL DEFAULT 'lumi-synthesis'",
        )?;
        ensure_column_exists(conn, "agent_proposals", "target_cas_sha256", "TEXT")?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_agent_proposals_proposer_state
                 ON agent_proposals(proposer_kind, proposer_id, state)",
            [],
        )?;
        ensure_column_exists(conn, "annotations", "revision_id", "TEXT")?;
        ensure_column_exists(conn, "annotations", "origin_revision_id", "TEXT")?;
        ensure_column_exists(conn, "annotations", "origin_start_block", "INTEGER")?;
        ensure_column_exists(conn, "annotations", "origin_start_sentence", "INTEGER")?;
        ensure_column_exists(conn, "annotations", "origin_end_block", "INTEGER")?;
        ensure_column_exists(conn, "annotations", "origin_end_sentence", "INTEGER")?;
        conn.execute(
            "UPDATE annotations
             SET origin_revision_id = COALESCE(origin_revision_id, revision_id),
                 origin_start_block = COALESCE(origin_start_block, start_block),
                 origin_start_sentence = COALESCE(origin_start_sentence, start_sentence),
                 origin_end_block = COALESCE(origin_end_block, end_block),
                 origin_end_sentence = COALESCE(origin_end_sentence, end_sentence)
             WHERE origin_start_block IS NULL
                OR origin_start_sentence IS NULL
                OR origin_end_block IS NULL
                OR origin_end_sentence IS NULL",
            [],
        )?;

        let epoch: Option<String> = conn
            .query_row(
                "SELECT value FROM schema_meta WHERE key = 'store_epoch'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if epoch.is_none() {
            let generated = Uuid::new_v4().to_string();
            conn.execute(
                "INSERT INTO schema_meta (key, value) VALUES ('store_epoch', ?1)",
                [generated],
            )?;
        }

        Ok(())
    }

    pub fn store_epoch(&self) -> LumiResult<String> {
        let conn = self.conn.lock();
        read_store_epoch_on_conn(&conn)
    }

    pub fn with_connection<T, F>(&self, f: F) -> LumiResult<T>
    where
        F: FnOnce(&Connection) -> LumiResult<T>,
    {
        let conn = self.conn.lock();
        f(&conn)
    }

    pub fn with_immediate_tx<T, F>(&self, f: F) -> LumiResult<T>
    where
        F: FnOnce(&Transaction<'_>) -> LumiResult<T>,
    {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    pub fn is_blob_referenced(&self, sha256: &str) -> LumiResult<bool> {
        let trimmed = sha256.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let conn = self.conn.lock();
        let found: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM library_document_meta WHERE blob_sha256 = ?1 LIMIT 1",
                [trimmed],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    pub fn list_referenced_blob_sha256s(&self) -> LumiResult<Vec<(String, String)>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT blob_sha256, COALESCE(blob_mime, 'application/octet-stream')
             FROM library_document_meta
             WHERE blob_sha256 IS NOT NULL AND TRIM(blob_sha256) != ''
             ORDER BY blob_sha256 ASC",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn get_library_document_meta(
        &self,
        document_id: &str,
    ) -> LumiResult<Option<LibraryDocumentMeta>> {
        let conn = self.conn.lock();
        read_library_meta_for_doc_on_conn(&conn, document_id)
    }

    pub fn list_document_chapter_summaries(
        &self,
        document_id: &str,
    ) -> LumiResult<Vec<DocumentChapterSummary>> {
        let conn = self.conn.lock();
        read_chapter_summaries_for_doc_on_conn(&conn, document_id)
    }

    pub fn get_document_chapter(
        &self,
        document_id: &str,
        chapter_index: u32,
    ) -> LumiResult<Option<DocumentChapterView>> {
        let conn = self.conn.lock();
        let row: Option<(String, String, String, String, i64, Option<String>)> = conn
            .query_row(
                "SELECT title, content_html, plain_text, content_sha256, is_nonlinear, source_href
                 FROM document_chapters
                 WHERE document_id = ?1 AND chapter_index = ?2",
                params![document_id, chapter_index],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?;

        if let Some((title, content_html, plain_text, content_sha256, nonlin, source_href)) = row {
            let coordinates = read_coords_on_conn(&conn, document_id, chapter_index)?
                .unwrap_or_else(|| build_coordinates(chapter_index, &plain_text));
            return Ok(Some(DocumentChapterView {
                document_id: document_id.to_string(),
                chapter_index,
                title,
                content_html,
                plain_text,
                content_sha256,
                is_nonlinear: nonlin != 0,
                source_href,
                coordinates,
            }));
        }

        if chapter_index == 0 {
            let doc_row: Option<(String, String, String)> = conn
                .query_row(
                    "SELECT title, content_html, plain_text FROM documents WHERE id = ?1",
                    [document_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if let Some((title, content_html, plain_text)) = doc_row {
                let coordinates = read_coords_on_conn(&conn, document_id, 0)?
                    .unwrap_or_else(|| build_coordinates(0, &plain_text));
                let content_sha256 = chapter_content_sha256(&plain_text);
                return Ok(Some(DocumentChapterView {
                    document_id: document_id.to_string(),
                    chapter_index: 0,
                    title,
                    content_html,
                    plain_text,
                    content_sha256,
                    is_nonlinear: false,
                    source_href: None,
                    coordinates,
                }));
            }
        }

        Ok(None)
    }

    pub fn get_chapter_plain_and_coords(
        &self,
        document_id: &str,
        chapter_index: u32,
    ) -> LumiResult<Option<(String, DocumentCoordinates)>> {
        Ok(self
            .get_document_chapter(document_id, chapter_index)?
            .map(|ch| (ch.plain_text, ch.coordinates)))
    }

    pub fn pull_e2ee_local_events(
        &self,
        after_local_seq: i64,
        limit: usize,
        max_bytes: usize,
    ) -> LumiResult<(Vec<DomainEvent>, BTreeMap<String, String>, i64)> {
        let bounded = limit.clamp(1, 500) as i64;
        let byte_budget = max_bytes.max(16 * 1024);
        let conn = self.conn.lock();

        let mut stmt = conn.prepare(
            "SELECT seq, event_id, hlc_ts, actor, command_json
             FROM domain_events
             WHERE seq > ?1
               AND (origin_peer IS NULL OR origin_peer NOT LIKE 'e2ee:%')
             ORDER BY seq ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![after_local_seq, bounded], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;

        let mut events = Vec::new();
        let mut raw_commands = BTreeMap::new();
        let mut max_scanned_seq = after_local_seq;
        let mut used_bytes = 0usize;

        for row in rows {
            let (seq, event_id, hlc_ts, actor_str, cmd_json) = row?;
            let approx_len = cmd_json.len().saturating_add(128);
            if !events.is_empty() && used_bytes.saturating_add(approx_len) > byte_budget {
                break;
            }
            max_scanned_seq = seq;
            let Ok(command) = serde_json::from_str::<DomainCommand>(&cmd_json) else {
                continue;
            };
            used_bytes = used_bytes.saturating_add(approx_len);
            raw_commands.insert(event_id.clone(), cmd_json);
            events.push(DomainEvent {
                seq,
                event_id,
                hlc_ts,
                actor: EventActor::parse(&actor_str),
                command,
            });
        }

        Ok((events, raw_commands, max_scanned_seq))
    }

    fn ensure_projection_schema_version(&self) -> LumiResult<()> {
        let needs_check = {
            let conn = self.conn.lock();
            let lumi_ver: Option<u32> = conn
                .query_row(
                    "SELECT value FROM lumi_meta WHERE key = 'projection_schema_version'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .and_then(|v| v.trim().parse::<u32>().ok());
            let schema_ver: Option<u32> = conn
                .query_row(
                    "SELECT value FROM schema_meta WHERE key = 'projection_schema_version'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .and_then(|v| v.trim().parse::<u32>().ok());
            let current = match (lumi_ver, schema_ver) {
                (Some(a), Some(b)) => a.min(b),
                _ => 0,
            };
            if current >= PROJECTION_SCHEMA_VERSION {
                return Ok(());
            }
            let needs_rebuild_for_ops = {
                let mut stmt = conn.prepare(
                    "SELECT command_json FROM domain_events
                     WHERE command_json LIKE '%\"upsert_knowledge_entity\"%'
                        OR command_json LIKE '%\"delete_knowledge_entity\"%'
                        OR command_json LIKE '%\"upsert_knowledge_edge\"%'
                        OR command_json LIKE '%\"delete_knowledge_edge\"%'
                        OR command_json LIKE '%\"save_synthesis_note\"%'
                        OR command_json LIKE '%\"delete_synthesis_note\"%'
                        OR command_json LIKE '%\"save_annotation\"%'",
                )?;
                let mut rows = stmt.query([])?;
                let mut found = false;
                while let Some(row) = rows.next()? {
                    let raw: String = row.get(0)?;
                    if let Ok(cmd) = serde_json::from_str::<DomainCommand>(&raw) {
                        if matches!(
                            cmd,
                            DomainCommand::UpsertKnowledgeEntity { .. }
                                | DomainCommand::DeleteKnowledgeEntity { .. }
                                | DomainCommand::UpsertKnowledgeEdge { .. }
                                | DomainCommand::DeleteKnowledgeEdge { .. }
                                | DomainCommand::SaveSynthesisNote { .. }
                                | DomainCommand::DeleteSynthesisNote { .. }
                                | DomainCommand::SaveAnnotation { .. }
                        ) {
                            found = true;
                            break;
                        }
                    }
                }
                found
            };
            needs_rebuild_for_ops
        };

        if needs_check {
            self.rebuild_projections()?;
        }

        let ver_str = PROJECTION_SCHEMA_VERSION.to_string();
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO lumi_meta (key, value) VALUES ('projection_schema_version', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [&ver_str],
        )?;
        conn.execute(
            "INSERT INTO schema_meta (key, value) VALUES ('projection_schema_version', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [&ver_str],
        )?;
        Ok(())
    }

    fn ensure_seed_onboarding(&self) -> LumiResult<()> {
        let head = self.head_seq()?;
        if head > 0 {
            return Ok(());
        }
        let now = now_ms();
        let welcome_plain = "欢迎来到全新重建的 LumiRSS v3 双栖阅读引擎。这里将高频信息流筛选与沉浸式书架长文融为一体。\n\n每一个段落与每一个句子都拥有精确的坐标寻址！你可以点击顶栏开启「逐句专注模式」，也可以选中任意句子添加持久划线批注。\n\nOpening an article never auto-marks it read. All state changes commit atomically to the local SQLite WAL event log and remain 100% rebuildable.";
        let welcome_html = "<p>欢迎来到全新重建的 <strong>LumiRSS v3</strong> 双栖阅读引擎。这里将高频信息流筛选与沉浸式书架长文融为一体。</p><p>每一个段落与每一个句子都拥有精确的坐标寻址！你可以点击顶栏开启「逐句专注模式」，也可以选中任意句子添加持久划线批注。</p><p>Opening an article never auto-marks it read. All state changes commit atomically to the local SQLite WAL event log and remain 100% rebuildable.</p>";

        let commands = vec![
            DomainCommand::UpsertSource {
                id: "src_lumi_system".into(),
                kind: SourceKind::Atom,
                title: "LumiRSS 架构纪要".into(),
                site_url: Some("https://github.com/paidethon/LumiRSS".into()),
                feed_url: Some("https://github.com/paidethon/LumiRSS/commits/main.atom".into()),
            },
            DomainCommand::UpsertSubscription {
                id: "sub_lumi_system".into(),
                source_id: "src_lumi_system".into(),
                folder: "精读导览".into(),
                title_override: None,
                view_mode: ViewMode::Article,
                is_muted: false,
                is_paused: false,
                sort_order: 0,
            },
            DomainCommand::IngestDocument {
                id: "doc_welcome_m0".into(),
                source_id: Some("src_lumi_system".into()),
                kind: DocumentKind::StreamItem,
                canonical_url: Some("https://github.com/paidethon/LumiRSS".into()),
                title: "M0 基座就绪：快流筛选 × 坐标级精读 × 单二进制双栖架构".into(),
                author: Some("Lumi Core".into()),
                summary: "基于 Rust lumi-core 事件日志内核构建，同时支持 lumid 单二进制多账号自托管与 Tauri 本地离线直连。".into(),
                content_html: welcome_html.into(),
                plain_text: welcome_plain.into(),
                published_at: now,
                published_at_estimated: None,
                attachments: None,
                thread_parent_id: None,
            },
        ];
        self.commit_events(EventActor::Scheduler, &commands)?;
        Ok(())
    }

    pub fn head_seq(&self) -> LumiResult<i64> {
        let conn = self.conn.lock();
        let seq: Option<i64> =
            conn.query_row("SELECT MAX(seq) FROM domain_events", [], |r| r.get(0))?;
        Ok(seq.unwrap_or(0))
    }

    pub fn commit_events(
        &self,
        actor: EventActor,
        commands: &[DomainCommand],
    ) -> LumiResult<CommitBatchResponse> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let applied_events = append_commands_in_tx(&tx, actor, commands, false, true)?;
        let head_seq: Option<i64> =
            tx.query_row("SELECT MAX(seq) FROM domain_events", [], |r| r.get(0))?;
        tx.commit()?;

        Ok(CommitBatchResponse {
            head_seq: head_seq.unwrap_or(0),
            applied_events,
        })
    }

    pub fn pull_events(&self, after_seq: i64, limit: usize) -> LumiResult<SyncPullResponse> {
        self.pull_events_bounded(after_seq, limit, MAX_SYNC_BATCH_BYTES)
    }

    pub fn pull_events_bounded(
        &self,
        after_seq: i64,
        limit: usize,
        max_bytes: usize,
    ) -> LumiResult<SyncPullResponse> {
        let bounded = limit.clamp(1, 500) as i64;
        let byte_budget = max_bytes.max(16 * 1024);
        let conn = self.conn.lock();
        let store_epoch = read_store_epoch_on_conn(&conn)?;
        let head = conn
            .query_row("SELECT MAX(seq) FROM domain_events", [], |r| {
                r.get::<_, Option<i64>>(0)
            })?
            .unwrap_or(0);

        let mut stmt = conn.prepare(
            "SELECT seq, event_id, hlc_ts, actor, command_json
             FROM domain_events
             WHERE seq > ?1
             ORDER BY seq ASC
             LIMIT ?2",
        )?;

        let mut events = Vec::new();
        let mut raw_commands = BTreeMap::new();
        let mut used_bytes = 0usize;
        let mut cursor = after_seq;

        loop {
            let rows = stmt.query_map(params![cursor, bounded], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?;

            let mut scanned_in_chunk = 0usize;
            let mut hit_byte_cap = false;
            for row in rows {
                let (seq, event_id, hlc_ts, actor_str, cmd_json) = row?;
                scanned_in_chunk += 1;
                let approx_len = cmd_json.len().saturating_add(128);
                if !events.is_empty() && used_bytes.saturating_add(approx_len) > byte_budget {
                    hit_byte_cap = true;
                    break;
                }
                cursor = seq;
                let command = match serde_json::from_str::<DomainCommand>(&cmd_json) {
                    Ok(cmd) => cmd,
                    Err(_)
                        if serde_json::from_str::<serde_json::Value>(&cmd_json)
                            .is_ok_and(|v| v.is_object()) =>
                    {
                        DomainCommand::Unknown
                    }
                    Err(_) => continue,
                };
                used_bytes = used_bytes.saturating_add(approx_len);
                raw_commands.insert(event_id.clone(), cmd_json);
                events.push(DomainEvent {
                    seq,
                    event_id,
                    hlc_ts,
                    actor: EventActor::parse(&actor_str),
                    command,
                });
            }

            if !events.is_empty() || hit_byte_cap || scanned_in_chunk == 0 || cursor >= head {
                break;
            }
        }

        Ok(SyncPullResponse {
            store_epoch,
            protocol_version: PROTOCOL_VERSION,
            head_seq: head,
            events,
            raw_commands: if raw_commands.is_empty() {
                None
            } else {
                Some(raw_commands)
            },
        })
    }

    pub fn pull_local_events_for_push(
        &self,
        peer_key: &str,
        after_local_seq: i64,
        limit: usize,
        max_bytes: usize,
    ) -> LumiResult<(Vec<DomainEvent>, i64)> {
        let (events, _, max_seq) =
            self.pull_local_events_with_raw_for_push(peer_key, after_local_seq, limit, max_bytes)?;
        Ok((events, max_seq))
    }

    pub fn pull_local_events_with_raw_for_push(
        &self,
        peer_key: &str,
        after_local_seq: i64,
        limit: usize,
        max_bytes: usize,
    ) -> LumiResult<(Vec<DomainEvent>, BTreeMap<String, String>, i64)> {
        let bounded = limit.clamp(1, 500) as i64;
        let byte_budget = max_bytes.max(16 * 1024);
        let conn = self.conn.lock();

        let mut stmt = conn.prepare(
            "SELECT seq, event_id, hlc_ts, actor, command_json
             FROM domain_events
             WHERE seq > ?1
               AND (origin_peer IS NULL OR origin_peer != ?2)
             ORDER BY seq ASC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![after_local_seq, peer_key, bounded], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;

        let mut events = Vec::new();
        let mut raw_commands = BTreeMap::new();
        let mut max_scanned_seq = after_local_seq;
        let mut used_bytes = 0usize;

        for row in rows {
            let (seq, event_id, hlc_ts, actor_str, cmd_json) = row?;
            let approx_len = cmd_json.len().saturating_add(128);
            if !events.is_empty() && used_bytes.saturating_add(approx_len) > byte_budget {
                break;
            }
            max_scanned_seq = seq;
            let Ok(command) = serde_json::from_str::<DomainCommand>(&cmd_json) else {
                continue;
            };
            used_bytes = used_bytes.saturating_add(approx_len);
            raw_commands.insert(event_id.clone(), cmd_json);
            events.push(DomainEvent {
                seq,
                event_id,
                hlc_ts,
                actor: EventActor::parse(&actor_str),
                command,
            });
        }

        Ok((events, raw_commands, max_scanned_seq))
    }

    pub fn apply_remote_events(&self, incoming: &[DomainEvent]) -> LumiResult<SyncPushResponse> {
        self.apply_remote_events_from_peer_with_raw(Some("remote"), incoming, None)
    }

    pub fn apply_remote_events_with_raw(
        &self,
        incoming: &[DomainEvent],
        raw_commands: Option<&BTreeMap<String, String>>,
    ) -> LumiResult<SyncPushResponse> {
        self.apply_remote_events_from_peer_with_raw(Some("remote"), incoming, raw_commands)
    }

    pub fn apply_remote_events_from_peer(
        &self,
        origin_peer: Option<&str>,
        incoming: &[DomainEvent],
    ) -> LumiResult<SyncPushResponse> {
        self.apply_remote_events_from_peer_with_raw(origin_peer, incoming, None)
    }

    pub fn apply_remote_events_from_peer_with_raw(
        &self,
        origin_peer: Option<&str>,
        incoming: &[DomainEvent],
        raw_commands: Option<&BTreeMap<String, String>>,
    ) -> LumiResult<SyncPushResponse> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (accepted, rejected) =
            apply_remote_batch_in_tx(&tx, origin_peer, incoming, raw_commands)?;
        let store_epoch = read_store_epoch_on_conn(&tx)?;
        let head_seq: Option<i64> =
            tx.query_row("SELECT MAX(seq) FROM domain_events", [], |r| r.get(0))?;
        tx.commit()?;

        Ok(SyncPushResponse {
            store_epoch,
            protocol_version: PROTOCOL_VERSION,
            head_seq: head_seq.unwrap_or(0),
            accepted,
            rejected,
        })
    }

    /// Deterministically wipes all derived projection tables + FTS index and replays
    /// `domain_events` from `seq = 1`. Operational tables (`source_fetch_states`, `sync_peers`)
    /// are preserved, with orphaned fetch states pruned after replay.
    pub fn rebuild_projections(&self) -> LumiResult<RebuildReport> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        tx.execute_batch(
            "DELETE FROM documents_fts;
             DELETE FROM deleted_tombstones;
             DELETE FROM synthesis_note_anchors;
             DELETE FROM synthesis_notes;
             DELETE FROM knowledge_edges;
             DELETE FROM knowledge_entities;
             DELETE FROM vocab_reviews;
             DELETE FROM vocab_cards;
             DELETE FROM document_chapters;
             DELETE FROM document_chapter_parts;
             DELETE FROM library_document_meta;
             DELETE FROM document_extracted_contents;
             DELETE FROM document_library_promotions;
             DELETE FROM document_view_overrides;
             DELETE FROM filter_rules;
             DELETE FROM source_capture_rules;
             DELETE FROM annotations;
             DELETE FROM document_coordinates;
             DELETE FROM document_states;
             DELETE FROM documents;
             DELETE FROM subscriptions;
             DELETE FROM sources;",
        )?;

        let mut replayed = 0i64;
        {
            let mut stmt = tx.prepare(
                "SELECT seq, event_id, hlc_ts, actor, command_json
                 FROM domain_events ORDER BY seq ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?;
            let collected: Vec<_> = rows.collect::<Result<Vec<_>, _>>()?;
            for (seq, event_id, hlc_ts, actor_str, cmd_json) in collected {
                let command = match serde_json::from_str::<DomainCommand>(&cmd_json) {
                    Ok(cmd) => cmd,
                    Err(_)
                        if serde_json::from_str::<serde_json::Value>(&cmd_json)
                            .is_ok_and(|v| v.is_object()) =>
                    {
                        DomainCommand::Unknown
                    }
                    Err(_) => continue,
                };
                let ev = DomainEvent {
                    seq,
                    event_id,
                    hlc_ts,
                    actor: EventActor::parse(&actor_str),
                    command,
                };
                if !ev.actor.is_unknown()
                    && !matches!(ev.command, DomainCommand::Unknown)
                    && !actor_allows(&ev.actor, &ev.command)
                {
                    continue;
                }
                tx.execute_batch("SAVEPOINT sp_rebuild_event;")?;
                match apply_event(&tx, &ev) {
                    Ok(()) => {
                        tx.execute_batch("RELEASE SAVEPOINT sp_rebuild_event;")?;
                        replayed += 1;
                    }
                    Err(_) => {
                        tx.execute_batch(
                            "ROLLBACK TO SAVEPOINT sp_rebuild_event; RELEASE SAVEPOINT sp_rebuild_event;",
                        )?;
                    }
                }
            }
        }

        // Prune orphaned fetch-state rows whose source no longer exists in domain projections.
        tx.execute(
            "DELETE FROM source_fetch_states
             WHERE source_id NOT IN (SELECT id FROM sources)",
            [],
        )?;

        // Prune orphaned M4 retrieval index rows while retaining all valid operational tables.
        tx.execute_batch(
            "DELETE FROM spans_fts
              WHERE document_id NOT IN (SELECT id FROM documents);
             DELETE FROM retrieval_spans
              WHERE document_id NOT IN (SELECT id FROM documents);
             DELETE FROM chapter_anchor_refs
              WHERE document_id NOT IN (SELECT id FROM documents);
             DELETE FROM chapter_fragment_offsets
              WHERE document_id NOT IN (SELECT id FROM documents);
             DELETE FROM retrieval_index_state
              WHERE document_id NOT IN (SELECT id FROM documents);",
        )?;

        let docs_count: i64 = tx.query_row("SELECT COUNT(*) FROM documents", [], |r| r.get(0))?;
        let ann_count: i64 = tx.query_row("SELECT COUNT(*) FROM annotations", [], |r| r.get(0))?;
        tx.commit()?;

        Ok(RebuildReport {
            replayed_events: replayed,
            documents_count: docs_count as usize,
            annotations_count: ann_count as usize,
        })
    }

    pub fn snapshot(&self) -> LumiResult<WorkspaceSnapshot> {
        let conn = self.conn.lock();
        let head_seq: Option<i64> =
            conn.query_row("SELECT MAX(seq) FROM domain_events", [], |r| r.get(0))?;

        let mut src_stmt = conn.prepare(
            "SELECT s.id, s.kind, s.title, s.site_url, s.feed_url,
                    COALESCE(f.etag, s.etag),
                    COALESCE(f.last_modified, s.last_modified),
                    COALESCE(f.backoff_until, s.backoff_until),
                    f.effective_url,
                    COALESCE(f.consecutive_failures, 0),
                    f.last_fetched_at,
                    f.last_http_status,
                    f.last_error,
                    f.next_poll_at,
                    s.created_at, s.updated_at,
                    f.source_id IS NOT NULL
             FROM sources s
             LEFT JOIN source_fetch_states f ON f.source_id = s.id
             ORDER BY s.title ASC, s.id ASC",
        )?;
        let sources = src_stmt
            .query_map([], |r| {
                let kind_str: String = r.get(1)?;
                let etag: Option<String> = r.get(5)?;
                let last_modified: Option<String> = r.get(6)?;
                let backoff_until: Option<i64> = r.get(7)?;
                let effective_url: Option<String> = r.get(8)?;
                let consecutive_failures: u32 = r.get::<_, i64>(9)?.max(0) as u32;
                let last_fetched_at: Option<i64> = r.get(10)?;
                let last_http_status: Option<u16> =
                    r.get::<_, Option<i64>>(11)?.map(|code| code as u16);
                let last_error: Option<String> = r.get(12)?;
                let next_poll_at: Option<i64> = r.get(13)?;
                let has_fetch_row: bool = r.get(16)?;

                let fetch_status = if has_fetch_row {
                    Some(SourceFetchStatus {
                        etag: etag.clone(),
                        last_modified: last_modified.clone(),
                        effective_url,
                        backoff_until,
                        consecutive_failures,
                        last_fetched_at,
                        last_http_status,
                        last_error,
                        next_poll_at,
                    })
                } else {
                    None
                };

                Ok(Source {
                    id: r.get(0)?,
                    kind: SourceKind::parse(&kind_str),
                    title: r.get(2)?,
                    site_url: r.get(3)?,
                    feed_url: r.get(4)?,
                    etag,
                    last_modified,
                    backoff_until,
                    fetch_status,
                    created_at: r.get(14)?,
                    updated_at: r.get(15)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut sub_stmt = conn.prepare(
            "SELECT id, source_id, folder, title_override, view_mode, is_muted, is_paused, sort_order, created_at, updated_at
             FROM subscriptions ORDER BY sort_order ASC, created_at ASC, id ASC",
        )?;
        let subscriptions = sub_stmt
            .query_map([], |r| {
                let vm_str: String = r.get(4)?;
                Ok(Subscription {
                    id: r.get(0)?,
                    source_id: r.get(1)?,
                    folder: r.get(2)?,
                    title_override: r.get(3)?,
                    view_mode: ViewMode::parse(&vm_str),
                    is_muted: r.get::<_, i64>(5)? != 0,
                    is_paused: r.get::<_, i64>(6)? != 0,
                    sort_order: r.get(7)?,
                    created_at: r.get(8)?,
                    updated_at: r.get(9)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut coord_stmt = conn.prepare(
            "SELECT document_id, chapter_index, block_offsets_json, sentence_offsets_json
             FROM document_coordinates WHERE chapter_index = 0",
        )?;
        let mut coords_map: HashMap<String, DocumentCoordinates> = HashMap::new();
        let coord_rows = coord_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, u32>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in coord_rows {
            let (doc_id, ch, b_json, s_json) = row?;
            coords_map.insert(
                doc_id,
                DocumentCoordinates {
                    chapter_index: ch,
                    block_offsets: serde_json::from_str(&b_json)?,
                    sentence_offsets: serde_json::from_str(&s_json)?,
                },
            );
        }

        let mut doc_stmt = conn.prepare(
            "SELECT d.id, d.source_id, d.kind, d.canonical_url, d.title, d.author,
                    d.summary, d.content_html, d.plain_text, d.has_extracted_content,
                    d.published_at, d.created_at,
                    COALESCE(s.is_read, 0), COALESCE(s.is_starred, 0),
                    s.read_later_at, s.progress_observed_at, s.cursor_json,
                    COALESCE(d.attachments_json, '[]'), d.thread_parent_id,
                    v.view_mode
             FROM documents d
             LEFT JOIN document_states s ON s.document_id = d.id
             LEFT JOIN document_view_overrides v ON v.document_id = d.id
             ORDER BY d.published_at DESC, d.id DESC",
        )?;
        let doc_rows = doc_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, i64>(9)? != 0,
                r.get::<_, i64>(10)?,
                r.get::<_, i64>(11)?,
                r.get::<_, i64>(12)? != 0,
                r.get::<_, i64>(13)? != 0,
                r.get::<_, Option<i64>>(14)?,
                r.get::<_, Option<i64>>(15)?,
                r.get::<_, Option<String>>(16)?,
                r.get::<_, String>(17)?,
                r.get::<_, Option<String>>(18)?,
                r.get::<_, Option<String>>(19)?,
            ))
        })?;

        let mut parent_map: HashMap<String, String> = HashMap::new();
        let mut raw_docs = Vec::new();
        for row in doc_rows {
            let tup = row?;
            if let Some(ref pid) = tup.18 {
                if !pid.is_empty() {
                    parent_map.insert(tup.0.clone(), pid.clone());
                }
            }
            raw_docs.push(tup);
        }

        let mut lib_meta_map = read_all_library_metas_map_on_conn(&conn)?;
        let mut chapters_by_doc = read_all_chapter_summaries_map_on_conn(&conn)?;

        let mut documents = Vec::with_capacity(raw_docs.len());
        for (
            id,
            source_id,
            kind_str,
            canonical_url,
            title,
            author,
            summary,
            content_html,
            plain_text,
            has_extracted_content,
            published_at,
            created_at,
            is_read,
            is_starred,
            read_later_at,
            progress_observed_at,
            cursor_json,
            attachments_json,
            thread_parent_id,
            view_mode_raw,
        ) in raw_docs
        {
            let cursor: Option<ReadingCursor> = match cursor_json {
                Some(raw) => serde_json::from_str(&raw).ok(),
                None => None,
            };
            let parsed_atts: Vec<MediaAttachment> =
                serde_json::from_str(&attachments_json).unwrap_or_default();
            let attachments = if parsed_atts.is_empty() {
                None
            } else {
                Some(parsed_atts)
            };
            let thread_root_id = if thread_parent_id.is_some() {
                Some(resolve_thread_root(&id, &parent_map))
            } else {
                None
            };
            let view_mode_override = view_mode_raw.as_deref().map(ViewMode::parse);
            let coordinates = coords_map.remove(&id);
            let doc_id_for_meta = id.clone();
            documents.push(DocumentView {
                id: id.clone(),
                source_id,
                kind: DocumentKind::parse(&kind_str),
                canonical_url,
                title,
                author,
                summary,
                content_html,
                plain_text,
                has_extracted_content,
                published_at,
                created_at,
                state: DocumentState {
                    document_id: id,
                    is_read,
                    is_starred,
                    read_later_at,
                    progress_observed_at,
                    cursor,
                },
                coordinates,
                attachments,
                thread_parent_id,
                thread_root_id,
                view_mode_override,
                library_meta: lib_meta_map.remove(&doc_id_for_meta),
                chapters: chapters_by_doc.remove(&doc_id_for_meta),
            });
        }

        let mut ann_stmt = conn.prepare(
            "SELECT id, document_id, chapter_index, start_block, start_sentence,
                    end_block, end_sentence, quote_text, note_text, color, revision_id,
                    created_at, updated_at
             FROM annotations ORDER BY created_at DESC, id DESC",
        )?;
        let annotations = ann_stmt
            .query_map([], |r| {
                Ok(Annotation {
                    id: r.get(0)?,
                    document_id: r.get(1)?,
                    chapter_index: r.get(2)?,
                    start_block: r.get(3)?,
                    start_sentence: r.get(4)?,
                    end_block: r.get(5)?,
                    end_sentence: r.get(6)?,
                    quote_text: r.get(7)?,
                    note_text: r.get(8)?,
                    color: r.get(9)?,
                    revision_id: r.get(10)?,
                    created_at: r.get(11)?,
                    updated_at: r.get(12)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let capture_rules = read_capture_rules_on_conn(&conn)?;
        let filter_rules = read_filter_rules_on_conn(&conn)?;
        let vocab_cards = read_vocab_cards_on_conn(&conn)?;
        let library_metas = read_all_library_metas_on_conn(&conn)?;
        let knowledge_entities = read_knowledge_entities_on_conn(&conn)?;
        let knowledge_edges = read_knowledge_edges_on_conn(&conn)?;
        let synthesis_notes = read_synthesis_notes_on_conn(&conn)?;

        Ok(WorkspaceSnapshot {
            head_seq: head_seq.unwrap_or(0),
            sources,
            subscriptions,
            documents,
            annotations,
            capture_rules: Some(capture_rules),
            filter_rules: Some(filter_rules),
            vocab_cards: Some(vocab_cards),
            library_metas: Some(library_metas),
            knowledge_entities: Some(knowledge_entities),
            knowledge_edges: Some(knowledge_edges),
            synthesis_notes: Some(synthesis_notes),
        })
    }

    pub fn list_capture_rules(&self) -> LumiResult<Vec<SourceCaptureRuleRecord>> {
        let conn = self.conn.lock();
        read_capture_rules_on_conn(&conn)
    }

    pub fn get_capture_rule(&self, source_id: &str) -> LumiResult<Option<SourceCaptureRuleRecord>> {
        let conn = self.conn.lock();
        let row: Option<(String, Option<String>, i64)> = conn
            .query_row(
                "SELECT rule_json, catalog_id, updated_at
                 FROM source_capture_rules WHERE source_id = ?1",
                [source_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((rule_json, catalog_id, updated_at)) = row else {
            return Ok(None);
        };
        let Ok(rule) = serde_json::from_str::<SiteCaptureRule>(&rule_json) else {
            return Ok(None);
        };
        Ok(Some(SourceCaptureRuleRecord {
            source_id: source_id.to_string(),
            rule,
            catalog_id,
            updated_at,
        }))
    }

    pub fn list_filter_rules(&self) -> LumiResult<Vec<FilterRule>> {
        let conn = self.conn.lock();
        read_filter_rules_on_conn(&conn)
    }

    /// Evaluates active (or explicitly requested) IF-THEN filter rules against existing
    /// documents outside the SQLite write lock and commits diff-only state/view commands
    /// in bounded 500-command chunks.
    pub fn apply_filter_rules(
        &self,
        req: &ApplyFilterRulesRequest,
    ) -> LumiResult<ApplyFilterRulesResponse> {
        let all_rules = self.list_filter_rules()?;
        let filtered_rules: Vec<FilterRule> = match &req.rule_ids {
            Some(ids) if !ids.is_empty() => all_rules
                .into_iter()
                .filter(|r| ids.iter().any(|wanted| wanted == &r.id))
                .collect(),
            _ => all_rules,
        };
        let compiled = CompiledFilterRuleSet::compile(&filtered_rules);
        if compiled.is_empty() {
            return Ok(ApplyFilterRulesResponse {
                evaluated_documents: 0,
                matched_documents: 0,
                applied_commands: 0,
                head_seq: self.head_seq()?,
            });
        }

        type EvalDocRow = (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            String,
            String,
            Option<String>,
            bool,
            bool,
            bool,
            Option<ViewMode>,
        );
        let rows: Vec<EvalDocRow> = {
            let conn = self.conn.lock();
            let mut stmt = conn.prepare(
                "SELECT d.id, d.source_id,
                        (SELECT sub.folder FROM subscriptions sub
                         WHERE sub.source_id = d.source_id
                         ORDER BY sub.sort_order ASC, sub.created_at ASC LIMIT 1),
                        d.canonical_url, d.title, d.summary, d.plain_text, d.author,
                        COALESCE(s.is_read, 0), COALESCE(s.is_starred, 0),
                        s.read_later_at IS NOT NULL,
                        v.view_mode
                 FROM documents d
                 LEFT JOIN document_states s ON s.document_id = d.id
                 LEFT JOIN document_view_overrides v ON v.document_id = d.id
                 ORDER BY d.published_at DESC, d.id DESC
                 LIMIT 5000",
            )?;
            let mapped = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, i64>(8)? != 0,
                    r.get::<_, i64>(9)? != 0,
                    r.get::<_, bool>(10)?,
                    r.get::<_, Option<String>>(11)?
                        .as_deref()
                        .map(ViewMode::parse),
                ))
            })?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };

        let evaluated_documents = rows.len();
        let mut matched_documents = 0usize;
        let mut pending_commands: Vec<DomainCommand> = Vec::new();

        for (
            doc_id,
            source_id,
            folder,
            canonical_url,
            title,
            summary,
            plain_text,
            author,
            cur_read,
            cur_star,
            cur_later,
            cur_view_override,
        ) in &rows
        {
            let ctx = RuleEvalContext {
                document_id: doc_id,
                source_id: source_id.as_deref(),
                folder: folder.as_deref(),
                canonical_url: canonical_url.as_deref(),
                title,
                summary,
                plain_text,
                author: author.as_deref(),
            };
            let planned_eval = compiled.evaluate(&ctx);
            if !planned_eval.matched_rule_ids.is_empty() {
                matched_documents += 1;
            }
            let diff_cmds = plan_manual_rule_commands(
                &compiled,
                &ctx,
                *cur_read,
                *cur_star,
                *cur_later,
                *cur_view_override,
            );
            pending_commands.extend(diff_cmds);
        }

        let mut applied_commands = 0usize;
        let mut head_seq = self.head_seq()?;
        for chunk in pending_commands.chunks(500) {
            let resp = self.commit_events(EventActor::User, chunk)?;
            applied_commands += resp.applied_events.len();
            head_seq = resp.head_seq;
        }

        Ok(ApplyFilterRulesResponse {
            evaluated_documents,
            matched_documents,
            applied_commands,
            head_seq,
        })
    }

    /// Keyset-paginated (`(published_at, id)`), multi-dimensional document stream query
    /// supporting cross-source story deduplication and on-device TF-IDF anti-bubble reranking.
    pub fn query_document_stream(
        &self,
        query: &DocumentStreamQuery,
    ) -> LumiResult<DocumentStreamPage> {
        let limit = query.limit.unwrap_or(50).clamp(1, 200) as usize;
        let now = now_ms();

        struct RawStreamRow {
            id: String,
            source_id: Option<String>,
            source_title: Option<String>,
            sub_view_mode: Option<ViewMode>,
            kind: DocumentKind,
            canonical_url: Option<String>,
            title: String,
            author: Option<String>,
            summary: String,
            plain_text: String,
            has_extracted_content: bool,
            published_at: i64,
            created_at: i64,
            state: DocumentState,
            attachments: Vec<MediaAttachment>,
            thread_parent_id: Option<String>,
            view_mode_override: Option<ViewMode>,
            simhash: Option<u64>,
        }

        let (
            head_seq,
            resolved_source_filter,
            parent_map,
            candidate_rows,
            starred_rows,
            total_matching,
            older_cap_hit,
            oldest_fetched_key,
        ) = {
            let conn = self.conn.lock();
            let head_seq: i64 = conn
                .query_row("SELECT MAX(seq) FROM domain_events", [], |r| {
                    r.get::<_, Option<i64>>(0)
                })?
                .unwrap_or(0);

            let sub_source: Option<String> = if let Some(ref sub_id) = query.subscription_id {
                conn.query_row(
                    "SELECT source_id FROM subscriptions WHERE id = ?1",
                    [sub_id],
                    |r| r.get(0),
                )
                .optional()?
            } else {
                None
            };
            if query.subscription_id.is_some() && sub_source.is_none() {
                return Ok(DocumentStreamPage {
                    items: Vec::new(),
                    next_cursor: None,
                    total_matching: 0,
                    head_seq,
                });
            }
            let eff_source = query.source_id.clone().or(sub_source);
            let folder_filter = query
                .folder
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let exclude_muted = eff_source.is_none()
                && query.subscription_id.is_none()
                && !matches!(
                    query.filter,
                    StreamFilterKind::Starred
                        | StreamFilterKind::ReadLater
                        | StreamFilterKind::Library
                );

            let mut where_clauses: Vec<String> = Vec::new();
            let mut bind_vals: Vec<rusqlite::types::Value> = Vec::new();

            if let Some(ref sid) = eff_source {
                bind_vals.push(rusqlite::types::Value::Text(sid.clone()));
                where_clauses.push(format!("d.source_id = ?{}", bind_vals.len()));
            }
            if let Some(ref folder) = folder_filter {
                bind_vals.push(rusqlite::types::Value::Text(folder.clone()));
                where_clauses.push(format!(
                        "EXISTS (SELECT 1 FROM subscriptions sub WHERE sub.source_id = d.source_id AND sub.folder = ?{})",
                        bind_vals.len()
                    ));
            }
            if exclude_muted {
                where_clauses.push(
                        "(d.source_id IS NULL OR NOT EXISTS (SELECT 1 FROM subscriptions sub WHERE sub.source_id = d.source_id AND sub.is_muted = 1))".into()
                    );
            }
            match query.filter {
                StreamFilterKind::All => {}
                StreamFilterKind::Unread => {
                    where_clauses.push("COALESCE(s.is_read, 0) = 0".into());
                }
                StreamFilterKind::Starred => {
                    where_clauses.push("COALESCE(s.is_starred, 0) = 1".into());
                }
                StreamFilterKind::ReadLater => {
                    where_clauses.push("s.read_later_at IS NOT NULL".into());
                }
                StreamFilterKind::Library => {
                    where_clauses.push("d.kind = 'library_item'".into());
                }
            }
            if let Some(vm) = query.view_mode {
                bind_vals.push(rusqlite::types::Value::Text(vm.as_str().to_string()));
                let p = bind_vals.len();
                where_clauses.push(format!(
                        "COALESCE(v.view_mode, (SELECT sub.view_mode FROM subscriptions sub WHERE sub.source_id = d.source_id ORDER BY sub.sort_order ASC, sub.created_at ASC LIMIT 1), 'article') = ?{p}"
                    ));
            }

            let base_where_sql = if where_clauses.is_empty() {
                String::new()
            } else {
                format!("WHERE {}", where_clauses.join(" AND "))
            };

            let count_sql = format!(
                "SELECT COUNT(*) FROM documents d
                     LEFT JOIN document_states s ON s.document_id = d.id
                     LEFT JOIN document_view_overrides v ON v.document_id = d.id
                     {base_where_sql}"
            );
            let total_matching: i64 = conn.query_row(
                &count_sql,
                rusqlite::params_from_iter(bind_vals.iter()),
                |r| r.get(0),
            )?;

            const STORY_LOOKBACK_WINDOW_MS: i64 = 72 * 60 * 60 * 1_000;
            let is_chronological = query.sort_mode == StreamSortMode::Chronological;
            let need_text = !is_chronological || query.collapse_stories;

            let run_stream_select = |extra_clauses: &[String],
                                     extra_binds: &[rusqlite::types::Value],
                                     order_asc: bool,
                                     row_limit: usize|
             -> LumiResult<Vec<RawStreamRow>> {
                let mut clauses = where_clauses.clone();
                clauses.extend_from_slice(extra_clauses);
                let mut binds = bind_vals.clone();
                binds.extend_from_slice(extra_binds);

                binds.push(rusqlite::types::Value::Integer(row_limit as i64));
                let p_lim = binds.len();
                binds.push(rusqlite::types::Value::Integer(i64::from(need_text)));
                let need_text_flag = binds.len();

                let full_where_sql = if clauses.is_empty() {
                    String::new()
                } else {
                    format!("WHERE {}", clauses.join(" AND "))
                };
                let order_sql = if order_asc {
                    "ORDER BY d.published_at ASC, d.id ASC"
                } else {
                    "ORDER BY d.published_at DESC, d.id DESC"
                };
                let select_sql = format!(
                    "SELECT d.id, d.source_id,
                            COALESCE(
                                (SELECT sub.title_override FROM subscriptions sub WHERE sub.source_id = d.source_id AND sub.title_override IS NOT NULL ORDER BY sub.sort_order ASC LIMIT 1),
                                src.title
                            ),
                            (SELECT sub.view_mode FROM subscriptions sub WHERE sub.source_id = d.source_id ORDER BY sub.sort_order ASC, sub.created_at ASC LIMIT 1),
                            d.kind, d.canonical_url, d.title, d.author, d.summary,
                            CASE WHEN ?{need_text_flag} != 0 THEN substr(d.plain_text, 1, 16384) ELSE '' END,
                            d.has_extracted_content, d.published_at, d.created_at,
                            COALESCE(s.is_read, 0), COALESCE(s.is_starred, 0),
                            s.read_later_at, s.progress_observed_at, s.cursor_json,
                            COALESCE(d.attachments_json, '[]'), d.thread_parent_id,
                            v.view_mode, d.simhash
                     FROM documents d
                     LEFT JOIN sources src ON src.id = d.source_id
                     LEFT JOIN document_states s ON s.document_id = d.id
                     LEFT JOIN document_view_overrides v ON v.document_id = d.id
                     {full_where_sql}
                     {order_sql}
                     LIMIT ?{p_lim}"
                );
                let mut stmt = conn.prepare(&select_sql)?;
                let mapped = stmt.query_map(rusqlite::params_from_iter(binds.iter()), |r| {
                    let id: String = r.get(0)?;
                    let cursor_raw: Option<String> = r.get(17)?;
                    let cursor: Option<ReadingCursor> =
                        cursor_raw.and_then(|s| serde_json::from_str(&s).ok());
                    let atts_raw: String = r.get(18)?;
                    let attachments: Vec<MediaAttachment> =
                        serde_json::from_str(&atts_raw).unwrap_or_default();
                    let simhash_i64: Option<i64> = r.get(21)?;
                    Ok(RawStreamRow {
                        id: id.clone(),
                        source_id: r.get(1)?,
                        source_title: r.get(2)?,
                        sub_view_mode: r
                            .get::<_, Option<String>>(3)?
                            .as_deref()
                            .map(ViewMode::parse),
                        kind: DocumentKind::parse(&r.get::<_, String>(4)?),
                        canonical_url: r.get(5)?,
                        title: r.get(6)?,
                        author: r.get(7)?,
                        summary: r.get(8)?,
                        plain_text: r.get(9)?,
                        has_extracted_content: r.get::<_, i64>(10)? != 0,
                        published_at: r.get(11)?,
                        created_at: r.get(12)?,
                        state: DocumentState {
                            document_id: id,
                            is_read: r.get::<_, i64>(13)? != 0,
                            is_starred: r.get::<_, i64>(14)? != 0,
                            read_later_at: r.get(15)?,
                            progress_observed_at: r.get(16)?,
                            cursor,
                        },
                        attachments,
                        thread_parent_id: r.get(19)?,
                        view_mode_override: r
                            .get::<_, Option<String>>(20)?
                            .as_deref()
                            .map(ViewMode::parse),
                        simhash: simhash_i64.map(|v| v as u64),
                    })
                })?;
                Ok(mapped.collect::<Result<Vec<_>, _>>()?)
            };

            let (candidate_rows, older_cap_hit, oldest_fetched_key) =
                if is_chronological && query.collapse_stories {
                    if let Some(ref cur) = query.cursor {
                        const CONTEXT_CAP: usize = 1_000;
                        const OLDER_CAP: usize = 1_000;
                        let base_len = bind_vals.len();
                        let lookback_ceiling =
                            cur.published_at.saturating_add(STORY_LOOKBACK_WINDOW_MS);
                        let mut context_above = run_stream_select(
                            &[
                                format!(
                                    "(d.published_at, d.id) >= (?{}, ?{})",
                                    base_len + 1,
                                    base_len + 2
                                ),
                                format!("d.published_at <= ?{}", base_len + 3),
                            ],
                            &[
                                rusqlite::types::Value::Integer(cur.published_at),
                                rusqlite::types::Value::Text(cur.document_id.clone()),
                                rusqlite::types::Value::Integer(lookback_ceiling),
                            ],
                            true,
                            CONTEXT_CAP,
                        )?;
                        context_above.reverse();

                        let older_rows = run_stream_select(
                            &[format!(
                                "(d.published_at, d.id) < (?{}, ?{})",
                                base_len + 1,
                                base_len + 2
                            )],
                            &[
                                rusqlite::types::Value::Integer(cur.published_at),
                                rusqlite::types::Value::Text(cur.document_id.clone()),
                            ],
                            false,
                            OLDER_CAP,
                        )?;
                        let cap_hit = older_rows.len() >= OLDER_CAP;
                        let oldest_key = older_rows.last().map(|r| (r.published_at, r.id.clone()));
                        context_above.extend(older_rows);
                        (context_above, cap_hit, oldest_key)
                    } else {
                        const PAGE1_CAP: usize = 2_000;
                        let rows = run_stream_select(&[], &[], false, PAGE1_CAP)?;
                        let cap_hit = rows.len() >= PAGE1_CAP;
                        let oldest_key = rows.last().map(|r| (r.published_at, r.id.clone()));
                        (rows, cap_hit, oldest_key)
                    }
                } else if is_chronological {
                    let mut extra_clauses = Vec::new();
                    let mut extra_binds = Vec::new();
                    if let Some(ref cur) = query.cursor {
                        let base_len = bind_vals.len();
                        extra_binds.push(rusqlite::types::Value::Integer(cur.published_at));
                        extra_binds.push(rusqlite::types::Value::Text(cur.document_id.clone()));
                        extra_clauses.push(format!(
                            "(d.published_at, d.id) < (?{}, ?{})",
                            base_len + 1,
                            base_len + 2
                        ));
                    }
                    let rows = run_stream_select(&extra_clauses, &extra_binds, false, limit + 1)?;
                    (rows, false, None)
                } else {
                    let rows = run_stream_select(&[], &[], false, 500)?;
                    (rows, false, None)
                };

            let mut parent_stmt = conn.prepare(
                "SELECT id, thread_parent_id FROM documents WHERE thread_parent_id IS NOT NULL",
            )?;
            let mut pmap = HashMap::new();
            for row in parent_stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            {
                let (cid, pid) = row?;
                if !pid.is_empty() {
                    pmap.insert(cid, pid);
                }
            }

            let starred_rows: Vec<RankableDocument> = if !is_chronological {
                let mut st_stmt = conn.prepare(
                    "SELECT d.id, d.source_id, d.canonical_url, d.title, d.summary,
                                substr(d.plain_text, 1, 16384), d.published_at, d.simhash
                         FROM documents d
                         JOIN document_states s ON s.document_id = d.id
                         WHERE s.is_starred = 1
                         ORDER BY d.published_at DESC
                         LIMIT 50",
                )?;
                let st_mapped = st_stmt.query_map([], |r| {
                    Ok(RankableDocument {
                        id: r.get(0)?,
                        source_id: r.get(1)?,
                        source_title: None,
                        canonical_url: r.get(2)?,
                        title: r.get(3)?,
                        summary: r.get(4)?,
                        plain_text: r.get(5)?,
                        published_at: r.get(6)?,
                        is_read: false,
                        is_starred: true,
                        simhash: r.get::<_, Option<i64>>(7)?.map(|v| v as u64),
                    })
                })?;
                st_mapped.collect::<Result<Vec<_>, _>>()?
            } else {
                Vec::new()
            };

            (
                head_seq,
                eff_source,
                pmap,
                candidate_rows,
                starred_rows,
                total_matching.max(0) as usize,
                older_cap_hit,
                oldest_fetched_key,
            )
        };
        let _ = resolved_source_filter;

        let rankables: Vec<RankableDocument> = candidate_rows
            .iter()
            .map(|row| {
                let sh = row
                    .simhash
                    .unwrap_or_else(|| compute_document_simhash(&row.title, &row.plain_text));
                RankableDocument {
                    id: row.id.clone(),
                    source_id: row.source_id.clone(),
                    source_title: row.source_title.clone(),
                    canonical_url: row.canonical_url.clone(),
                    title: row.title.clone(),
                    summary: row.summary.clone(),
                    plain_text: row.plain_text.clone(),
                    published_at: row.published_at,
                    is_read: row.state.is_read,
                    is_starred: row.state.is_starred,
                    simhash: Some(sh),
                }
            })
            .collect();

        let mut row_by_id: HashMap<String, RawStreamRow> = candidate_rows
            .into_iter()
            .map(|r| (r.id.clone(), r))
            .collect();

        let to_stream_item = |row: RawStreamRow,
                              story_cluster: Option<StoryClusterSummary>,
                              rerank_score: Option<f64>|
         -> DocumentStreamItem {
            let effective_view_mode = row
                .view_mode_override
                .or(row.sub_view_mode)
                .unwrap_or(ViewMode::Article);
            let thread_root_id = if row.thread_parent_id.is_some() {
                Some(resolve_thread_root(&row.id, &parent_map))
            } else {
                None
            };
            DocumentStreamItem {
                id: row.id,
                source_id: row.source_id,
                source_title: row.source_title,
                kind: row.kind,
                effective_view_mode,
                canonical_url: row.canonical_url,
                title: row.title,
                author: row.author,
                summary: row.summary,
                has_extracted_content: row.has_extracted_content,
                published_at: row.published_at,
                created_at: row.created_at,
                state: row.state,
                attachments: row.attachments,
                thread_parent_id: row.thread_parent_id,
                thread_root_id,
                story_cluster,
                rerank_score: rerank_score.filter(|v| v.is_finite()),
            }
        };

        if query.sort_mode == StreamSortMode::Chronological {
            let mut clustered: Vec<(String, Option<StoryClusterSummary>)> =
                if query.collapse_stories {
                    cluster_cross_source_stories(&rankables)
                        .into_iter()
                        .map(|c| (c.lead_id, c.cluster))
                        .collect()
                } else {
                    rankables.into_iter().map(|r| (r.id, None)).collect()
                };

            if query.collapse_stories {
                if let Some(ref cur) = query.cursor {
                    clustered.retain(|(lead_id, _)| {
                        row_by_id.get(lead_id).is_some_and(|row| {
                            (row.published_at, row.id.as_str())
                                < (cur.published_at, cur.document_id.as_str())
                        })
                    });
                }
            }

            let exceeded_page_limit = clustered.len() > limit;
            let mut items = Vec::with_capacity(clustered.len().min(limit));
            for (lead_id, cluster) in clustered.into_iter().take(limit) {
                if let Some(row) = row_by_id.remove(&lead_id) {
                    items.push(to_stream_item(row, cluster, None));
                }
            }
            let next_cursor = if exceeded_page_limit {
                items.last().map(|last| StreamCursor {
                    published_at: last.published_at,
                    document_id: last.id.clone(),
                    offset: None,
                })
            } else if query.collapse_stories && older_cap_hit {
                oldest_fetched_key.map(|(published_at, document_id)| StreamCursor {
                    published_at,
                    document_id,
                    offset: None,
                })
            } else {
                None
            };

            return Ok(DocumentStreamPage {
                items,
                next_cursor,
                total_matching,
                head_seq,
            });
        }

        // StreamSortMode::AntiBubble
        let (lead_rankables, mut cluster_by_lead): (
            Vec<RankableDocument>,
            HashMap<String, Option<StoryClusterSummary>>,
        ) = if query.collapse_stories {
            let clustered = cluster_cross_source_stories(&rankables);
            let rank_map: HashMap<&str, &RankableDocument> =
                rankables.iter().map(|r| (r.id.as_str(), r)).collect();
            let mut leads = Vec::with_capacity(clustered.len());
            let mut cmap = HashMap::with_capacity(clustered.len());
            for entry in clustered {
                if let Some(rdoc) = rank_map.get(entry.lead_id.as_str()) {
                    leads.push((*rdoc).clone());
                    cmap.insert(entry.lead_id, entry.cluster);
                }
            }
            (leads, cmap)
        } else {
            (rankables, HashMap::new())
        };

        let scored = rerank_anti_bubble(&lead_rankables, &starred_rows, now);
        let offset = query
            .cursor
            .as_ref()
            .and_then(|c| c.offset)
            .unwrap_or(0)
            .min(1000) as usize;
        let has_more = scored.len() > offset.saturating_add(limit);

        let mut items = Vec::with_capacity(limit);
        for (doc_id, score) in scored.into_iter().skip(offset).take(limit) {
            if let Some(row) = row_by_id.remove(&doc_id) {
                let cluster = cluster_by_lead.remove(&doc_id).flatten();
                items.push(to_stream_item(row, cluster, Some(score)));
            }
        }
        let next_cursor = if has_more && !items.is_empty() {
            let last = items.last().unwrap();
            let next_off = (offset + items.len()).min(1000) as u32;
            Some(StreamCursor {
                published_at: last.published_at,
                document_id: last.id.clone(),
                offset: Some(next_off),
            })
        } else {
            None
        };

        Ok(DocumentStreamPage {
            items,
            next_cursor,
            total_matching,
            head_seq,
        })
    }

    pub fn get_document(&self, document_id: &str) -> LumiResult<Option<DocumentView>> {
        let conn = self.conn.lock();
        let row = conn
            .query_row(
                "SELECT d.id, d.source_id, d.kind, d.canonical_url, d.title, d.author,
                        d.summary, d.content_html, d.plain_text, d.has_extracted_content,
                        d.published_at, d.created_at,
                        COALESCE(s.is_read, 0), COALESCE(s.is_starred, 0),
                        s.read_later_at, s.progress_observed_at, s.cursor_json,
                        COALESCE(d.attachments_json, '[]'), d.thread_parent_id,
                        v.view_mode
                 FROM documents d
                 LEFT JOIN document_states s ON s.document_id = d.id
                 LEFT JOIN document_view_overrides v ON v.document_id = d.id
                 WHERE d.id = ?1",
                [document_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, String>(8)?,
                        r.get::<_, i64>(9)? != 0,
                        r.get::<_, i64>(10)?,
                        r.get::<_, i64>(11)?,
                        r.get::<_, i64>(12)? != 0,
                        r.get::<_, i64>(13)? != 0,
                        r.get::<_, Option<i64>>(14)?,
                        r.get::<_, Option<i64>>(15)?,
                        r.get::<_, Option<String>>(16)?,
                        r.get::<_, String>(17)?,
                        r.get::<_, Option<String>>(18)?,
                        r.get::<_, Option<String>>(19)?,
                    ))
                },
            )
            .optional()?;

        let Some((
            id,
            source_id,
            kind_str,
            canonical_url,
            title,
            author,
            summary,
            content_html,
            plain_text,
            has_extracted_content,
            published_at,
            created_at,
            is_read,
            is_starred,
            read_later_at,
            progress_observed_at,
            cursor_json,
            attachments_json,
            thread_parent_id,
            view_mode_raw,
        )) = row
        else {
            return Ok(None);
        };

        let cursor: Option<ReadingCursor> = match cursor_json {
            Some(raw) => serde_json::from_str(&raw).ok(),
            None => None,
        };
        let parsed_atts: Vec<MediaAttachment> =
            serde_json::from_str(&attachments_json).unwrap_or_default();
        let attachments = if parsed_atts.is_empty() {
            None
        } else {
            Some(parsed_atts)
        };
        let thread_root_id = if thread_parent_id.is_some() {
            Some(resolve_thread_root_on_conn(&conn, &id))
        } else {
            None
        };
        let view_mode_override = view_mode_raw.as_deref().map(ViewMode::parse);

        let coordinates = conn
            .query_row(
                "SELECT chapter_index, block_offsets_json, sentence_offsets_json
                 FROM document_coordinates
                 WHERE document_id = ?1 AND chapter_index = 0",
                [&id],
                |r| {
                    Ok((
                        r.get::<_, u32>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?
            .map(|(ch, b_json, s_json)| -> LumiResult<DocumentCoordinates> {
                Ok(DocumentCoordinates {
                    chapter_index: ch,
                    block_offsets: serde_json::from_str(&b_json)?,
                    sentence_offsets: serde_json::from_str(&s_json)?,
                })
            })
            .transpose()?;

        let library_meta = read_library_meta_for_doc_on_conn(&conn, &id)?;
        let chapters_vec = read_chapter_summaries_for_doc_on_conn(&conn, &id)?;
        let chapters = if chapters_vec.is_empty() {
            None
        } else {
            Some(chapters_vec)
        };

        Ok(Some(DocumentView {
            id: id.clone(),
            source_id,
            kind: DocumentKind::parse(&kind_str),
            canonical_url,
            title,
            author,
            summary,
            content_html,
            plain_text,
            has_extracted_content,
            published_at,
            created_at,
            state: DocumentState {
                document_id: id,
                is_read,
                is_starred,
                read_later_at,
                progress_observed_at,
                cursor,
            },
            coordinates,
            attachments,
            thread_parent_id,
            thread_root_id,
            view_mode_override,
            library_meta,
            chapters,
        }))
    }

    pub fn search(&self, raw_query: &str, limit: usize) -> LumiResult<Vec<SearchHit>> {
        let q = raw_query.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let bounded = limit.clamp(1, 100) as i64;
        let conn = self.conn.lock();

        if q.chars().count() >= 3 {
            let escaped = format!("\"{}\"", q.replace('"', "\"\""));
            let mut stmt = conn.prepare(
                "SELECT d.id, d.title, d.summary, d.kind, d.published_at
                 FROM documents_fts f
                 JOIN documents d ON d.id = f.document_id
                 WHERE documents_fts MATCH ?1
                 ORDER BY rank, d.published_at DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![escaped, bounded], |r| {
                let kind_str: String = r.get(3)?;
                Ok(SearchHit {
                    document_id: r.get(0)?,
                    title: r.get(1)?,
                    summary: r.get(2)?,
                    kind: DocumentKind::parse(&kind_str),
                    published_at: r.get(4)?,
                })
            })?;
            return rows.collect::<Result<Vec<_>, _>>().map_err(Into::into);
        }

        let like_pat = format!("%{}%", q.replace('%', "\\%").replace('_', "\\_"));
        let mut stmt = conn.prepare(
            "SELECT id, title, summary, kind, published_at
             FROM documents d
             WHERE d.title LIKE ?1 ESCAPE '\\'
                OR d.summary LIKE ?1 ESCAPE '\\'
                OR d.plain_text LIKE ?1 ESCAPE '\\'
                OR EXISTS (
                    SELECT 1 FROM document_chapters dc
                    WHERE dc.document_id = d.id
                      AND (dc.title LIKE ?1 ESCAPE '\\' OR dc.plain_text LIKE ?1 ESCAPE '\\')
                )
             ORDER BY d.published_at DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![like_pat, bounded], |r| {
            let kind_str: String = r.get(3)?;
            Ok(SearchHit {
                document_id: r.get(0)?,
                title: r.get(1)?,
                summary: r.get(2)?,
                kind: DocumentKind::parse(&kind_str),
                published_at: r.get(4)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn list_due_feed_targets(
        &self,
        now: i64,
        limit: usize,
    ) -> LumiResult<Vec<ScheduledFeedTarget>> {
        let bounded = limit.clamp(1, 500) as i64;
        let max_clamp = now.saturating_add(MAX_CLOCK_JUMP_CLAMP_MS);
        let conn = self.conn.lock();

        let mut stmt = conn.prepare(
            "SELECT s.id, s.kind, s.title, s.site_url, s.feed_url,
                    f.fetched_url, f.etag, f.last_modified, f.backoff_until,
                    COALESCE(f.consecutive_failures, 0),
                    cr.rule_json
             FROM sources s
             LEFT JOIN source_fetch_states f ON f.source_id = s.id
             LEFT JOIN source_capture_rules cr ON cr.source_id = s.id
             WHERE s.feed_url IS NOT NULL
               AND TRIM(s.feed_url) != ''
               AND s.kind IN ('rss', 'atom', 'json_feed', 'web_capture')
               AND EXISTS (
                   SELECT 1 FROM subscriptions sub
                   WHERE sub.source_id = s.id AND sub.is_paused = 0
               )
               AND (f.backoff_until IS NULL OR f.backoff_until <= ?1 OR f.backoff_until > ?2)
               AND (f.next_poll_at IS NULL OR f.next_poll_at <= ?1 OR f.next_poll_at > ?2)
             ORDER BY COALESCE(f.last_fetched_at, 0) ASC, s.created_at ASC
             LIMIT ?3",
        )?;

        let rows = stmt.query_map(params![now, max_clamp, bounded], |r| {
            let kind_str: String = r.get(1)?;
            let feed_url: String = r.get(4)?;
            let fetched_url: Option<String> = r.get(5)?;
            let rule_json: Option<String> = r.get(10)?;
            let capture_rule = rule_json.and_then(|raw| serde_json::from_str(&raw).ok());
            let same_url = fetched_url.as_deref() == Some(feed_url.as_str());
            Ok(ScheduledFeedTarget {
                source_id: r.get(0)?,
                kind: SourceKind::parse(&kind_str),
                title: r.get(2)?,
                site_url: r.get(3)?,
                feed_url,
                capture_rule,
                etag: if same_url { r.get(6)? } else { None },
                last_modified: if same_url { r.get(7)? } else { None },
                backoff_until: if same_url { r.get(8)? } else { None },
                consecutive_failures: if same_url {
                    r.get::<_, i64>(9)?.max(0) as u32
                } else {
                    0
                },
            })
        })?;

        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn list_refresh_targets(
        &self,
        source_ids: Option<&[String]>,
        force: bool,
    ) -> LumiResult<Vec<ScheduledFeedTarget>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT s.id, s.kind, s.title, s.site_url, s.feed_url,
                    f.fetched_url, f.etag, f.last_modified, f.backoff_until,
                    COALESCE(f.consecutive_failures, 0),
                    EXISTS (
                        SELECT 1 FROM subscriptions sub
                        WHERE sub.source_id = s.id AND sub.is_paused = 0
                    ),
                    cr.rule_json
             FROM sources s
             LEFT JOIN source_fetch_states f ON f.source_id = s.id
             LEFT JOIN source_capture_rules cr ON cr.source_id = s.id
             WHERE s.feed_url IS NOT NULL
               AND TRIM(s.feed_url) != ''
               AND s.kind IN ('rss', 'atom', 'json_feed', 'web_capture')
             ORDER BY s.title ASC",
        )?;

        let explicit_set: Option<std::collections::HashSet<&str>> = source_ids.and_then(|ids| {
            if ids.is_empty() {
                None
            } else {
                Some(ids.iter().map(String::as_str).collect())
            }
        });

        let rows = stmt.query_map([], |r| {
            let source_id: String = r.get(0)?;
            let kind_str: String = r.get(1)?;
            let title: String = r.get(2)?;
            let site_url: Option<String> = r.get(3)?;
            let feed_url: String = r.get(4)?;
            let fetched_url: Option<String> = r.get(5)?;
            let raw_etag: Option<String> = r.get(6)?;
            let raw_lm: Option<String> = r.get(7)?;
            let backoff_until: Option<i64> = r.get(8)?;
            let consecutive_failures = r.get::<_, i64>(9)?.max(0) as u32;
            let has_active_sub: bool = r.get(10)?;
            let rule_json: Option<String> = r.get(11)?;
            Ok((
                source_id,
                kind_str,
                title,
                site_url,
                feed_url,
                fetched_url,
                raw_etag,
                raw_lm,
                backoff_until,
                consecutive_failures,
                has_active_sub,
                rule_json,
            ))
        })?;

        let mut targets = Vec::new();
        for row in rows {
            let (
                source_id,
                kind_str,
                title,
                site_url,
                feed_url,
                fetched_url,
                raw_etag,
                raw_lm,
                backoff_until,
                consecutive_failures,
                has_active_sub,
                rule_json,
            ) = row?;

            if let Some(ref wanted) = explicit_set {
                if !wanted.contains(source_id.as_str()) {
                    continue;
                }
            } else if !has_active_sub {
                continue;
            }

            let same_url = !force && fetched_url.as_deref() == Some(feed_url.as_str());
            let capture_rule = rule_json.and_then(|raw| serde_json::from_str(&raw).ok());
            targets.push(ScheduledFeedTarget {
                source_id,
                kind: SourceKind::parse(&kind_str),
                title,
                site_url,
                feed_url,
                capture_rule,
                etag: if same_url { raw_etag } else { None },
                last_modified: if same_url { raw_lm } else { None },
                backoff_until: if same_url { backoff_until } else { None },
                consecutive_failures: if same_url { consecutive_failures } else { 0 },
            });
        }

        Ok(targets)
    }

    /// Atomically verifies the source is still active and matches `expected_feed_url`,
    /// deduplicates parsed entries against `documents.feed_content_hash`, commits only genuinely
    /// new/updated `DomainCommand`s, and updates `source_fetch_states` validators in ONE transaction.
    pub fn commit_feed_poll_success(&self, params: CommitFeedPollSuccess<'_>) -> LumiResult<usize> {
        let compiled_rules = CompiledFilterRuleSet::compile(&self.list_filter_rules()?);
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        let current_src: Option<(String, String, Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT kind, title, site_url, feed_url FROM sources WHERE id = ?1",
                [params.source_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;

        let Some((cur_kind_str, cur_title, cur_site_url, cur_feed_url)) = current_src else {
            return Ok(0);
        };

        if cur_feed_url.as_deref() != Some(params.expected_feed_url) {
            return Ok(0);
        }

        if params.require_active_subscription {
            let active_subs: i64 = tx.query_row(
                "SELECT COUNT(*) FROM subscriptions WHERE source_id = ?1 AND is_paused = 0",
                [params.source_id],
                |r| r.get(0),
            )?;
            if active_subs == 0 {
                return Ok(0);
            }
        }

        let mut commands: Vec<DomainCommand> = Vec::new();
        let cur_kind = SourceKind::parse(&cur_kind_str);
        let next_kind = if cur_kind == SourceKind::WebCapture {
            SourceKind::WebCapture
        } else {
            params.detected_kind.unwrap_or(cur_kind)
        };
        let should_upgrade_title = params
            .discovered_title
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .filter(|_| {
                cur_title.trim().is_empty()
                    || cur_title == params.expected_feed_url
                    || cur_title.starts_with("http://")
                    || cur_title.starts_with("https://")
            });
        let next_title = should_upgrade_title.unwrap_or(cur_title.as_str());
        let next_site_url = cur_site_url
            .clone()
            .or_else(|| params.discovered_site_url.map(ToString::to_string));

        if next_kind != cur_kind || next_title != cur_title || next_site_url != cur_site_url {
            commands.push(DomainCommand::UpsertSource {
                id: params.source_id.to_string(),
                kind: next_kind,
                title: next_title.to_string(),
                site_url: next_site_url,
                feed_url: Some(params.expected_feed_url.to_string()),
            });
        }

        let primary_folder: Option<String> = tx
            .query_row(
                "SELECT folder FROM subscriptions
                 WHERE source_id = ?1
                 ORDER BY sort_order ASC, created_at ASC
                 LIMIT 1",
                [params.source_id],
                |r| r.get(0),
            )
            .optional()?;

        for cand in params.candidates {
            let existing_hash: Option<Option<String>> = tx
                .query_row(
                    "SELECT feed_content_hash FROM documents WHERE id = ?1",
                    [&cand.id],
                    |r| r.get(0),
                )
                .optional()?;

            let is_first_ingest = existing_hash.is_none();
            if let Some(Some(prev_hash)) = existing_hash {
                if prev_hash == cand.feed_content_hash {
                    continue;
                }
            }

            commands.push(DomainCommand::IngestDocument {
                id: cand.id.clone(),
                source_id: Some(params.source_id.to_string()),
                kind: DocumentKind::StreamItem,
                canonical_url: cand.canonical_url.clone(),
                title: cand.title.clone(),
                author: cand.author.clone(),
                summary: cand.summary.clone(),
                content_html: cand.content_html.clone(),
                plain_text: cand.plain_text.clone(),
                published_at: cand.published_at,
                published_at_estimated: if cand.published_at_estimated {
                    Some(true)
                } else {
                    None
                },
                attachments: if cand.attachments.is_empty() {
                    None
                } else {
                    Some(cand.attachments.clone())
                },
                thread_parent_id: cand.thread_parent_id.clone(),
            });

            // Gate 1 H5: Evaluate IF-THEN filter rules ONLY on initial local ingest of a new
            // document so later feed content updates never overwrite user's explicit read state.
            if is_first_ingest && !compiled_rules.is_empty() {
                let rule_cmds = plan_ingest_rule_commands(
                    &compiled_rules,
                    &RuleEvalContext {
                        document_id: &cand.id,
                        source_id: Some(params.source_id),
                        folder: primary_folder.as_deref(),
                        canonical_url: cand.canonical_url.as_deref(),
                        title: &cand.title,
                        summary: &cand.summary,
                        plain_text: &cand.plain_text,
                        author: cand.author.as_deref(),
                    },
                );
                commands.extend(rule_cmds);
            }
        }

        let mut ingested_count = 0usize;
        if !commands.is_empty() {
            let applied = append_commands_in_tx(&tx, params.actor, &commands, false, false)?;
            ingested_count = applied
                .iter()
                .filter(|ev| matches!(ev.command, DomainCommand::IngestDocument { .. }))
                .count();
        }

        let next_poll = compute_next_poll_at(params.now_ms, params.poll_interval_ms);
        tx.execute(
            "INSERT INTO source_fetch_states
                (source_id, fetched_url, effective_url, etag, last_modified, backoff_until,
                 consecutive_failures, last_fetched_at, last_http_status, last_error, next_poll_at)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, 0, ?6, ?7, NULL, ?8)
             ON CONFLICT(source_id) DO UPDATE SET
                fetched_url = excluded.fetched_url,
                effective_url = excluded.effective_url,
                etag = COALESCE(excluded.etag, source_fetch_states.etag),
                last_modified = COALESCE(excluded.last_modified, source_fetch_states.last_modified),
                backoff_until = NULL,
                consecutive_failures = 0,
                last_fetched_at = excluded.last_fetched_at,
                last_http_status = excluded.last_http_status,
                last_error = NULL,
                next_poll_at = excluded.next_poll_at",
            params![
                params.source_id,
                params.expected_feed_url,
                params.effective_url,
                params.etag,
                params.last_modified,
                params.now_ms,
                i64::from(params.http_status),
                next_poll,
            ],
        )?;

        tx.commit()?;
        Ok(ingested_count)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_feed_not_modified(
        &self,
        source_id: &str,
        expected_feed_url: &str,
        effective_url: &str,
        etag: Option<&str>,
        last_modified: Option<&str>,
        now: i64,
        poll_interval_ms: i64,
    ) -> LumiResult<()> {
        let next_poll = compute_next_poll_at(now, poll_interval_ms);
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO source_fetch_states
                (source_id, fetched_url, effective_url, etag, last_modified, backoff_until,
                 consecutive_failures, last_fetched_at, last_http_status, last_error, next_poll_at)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, 0, ?6, 304, NULL, ?7)
             ON CONFLICT(source_id) DO UPDATE SET
                fetched_url = excluded.fetched_url,
                effective_url = excluded.effective_url,
                etag = COALESCE(excluded.etag, source_fetch_states.etag),
                last_modified = COALESCE(excluded.last_modified, source_fetch_states.last_modified),
                backoff_until = NULL,
                consecutive_failures = 0,
                last_fetched_at = excluded.last_fetched_at,
                last_http_status = 304,
                last_error = NULL,
                next_poll_at = excluded.next_poll_at",
            params![
                source_id,
                expected_feed_url,
                effective_url,
                etag,
                last_modified,
                now,
                next_poll,
            ],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_feed_failure(
        &self,
        source_id: &str,
        fetched_url: &str,
        http_status: Option<u16>,
        error_msg: &str,
        is_manual: bool,
        code: ErrorCode,
        retry_after_ms: Option<i64>,
        now: i64,
    ) -> LumiResult<Option<i64>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        let cur_url: Option<Option<String>> = tx
            .query_row(
                "SELECT feed_url FROM sources WHERE id = ?1",
                [source_id],
                |r| r.get(0),
            )
            .optional()?;
        if !cur_url.is_some_and(|u| u.as_deref() == Some(fetched_url)) {
            return Ok(None);
        }

        let prev: Option<(i64, Option<i64>)> = tx
            .query_row(
                "SELECT consecutive_failures, backoff_until
                 FROM source_fetch_states WHERE source_id = ?1",
                [source_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        let (prev_failures, prev_backoff) = prev.unwrap_or((0, None));
        let next_failures = if is_manual && retry_after_ms.is_none() {
            prev_failures.max(1) as u32
        } else {
            (prev_failures.max(0) as u32).saturating_add(1)
        };

        let backoff_until =
            if is_manual && retry_after_ms.is_none() && code != ErrorCode::SsrfBlocked {
                prev_backoff.or_else(|| {
                    Some(compute_backoff_until(
                        now,
                        1,
                        http_status,
                        code,
                        retry_after_ms,
                    ))
                })
            } else {
                Some(compute_backoff_until(
                    now,
                    next_failures,
                    http_status,
                    code,
                    retry_after_ms,
                ))
            };

        let safe_err_msg = if code == ErrorCode::SsrfBlocked {
            PUBLIC_SSRF_BLOCKED_MESSAGE
        } else {
            error_msg
        };
        let truncated_err: String = safe_err_msg.chars().take(500).collect();
        tx.execute(
            "INSERT INTO source_fetch_states
                (source_id, fetched_url, backoff_until, consecutive_failures,
                 last_fetched_at, last_http_status, last_error, next_poll_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?3)
             ON CONFLICT(source_id) DO UPDATE SET
                fetched_url = excluded.fetched_url,
                backoff_until = excluded.backoff_until,
                consecutive_failures = excluded.consecutive_failures,
                last_fetched_at = excluded.last_fetched_at,
                last_http_status = excluded.last_http_status,
                last_error = excluded.last_error,
                next_poll_at = excluded.next_poll_at",
            params![
                source_id,
                fetched_url,
                backoff_until,
                i64::from(next_failures),
                now,
                http_status.map(i64::from),
                truncated_err,
            ],
        )?;

        tx.commit()?;
        Ok(backoff_until)
    }

    pub fn read_sync_peer(&self, peer_key: &str) -> LumiResult<Option<SyncPeerRecord>> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT peer_key, enabled, COALESCE(auth_paused, 0), server_url, remote_user_id,
                    remote_username, remote_store_epoch, last_pulled_remote_seq,
                    last_pushed_local_seq, remote_head_seq, last_synced_at, backoff_until,
                    consecutive_failures, last_error
             FROM sync_peers WHERE peer_key = ?1",
            [peer_key],
            |r| {
                Ok(SyncPeerRecord {
                    peer_key: r.get(0)?,
                    enabled: r.get::<_, i64>(1)? != 0,
                    auth_paused: r.get::<_, i64>(2)? != 0,
                    server_url: r.get(3)?,
                    remote_user_id: r.get(4)?,
                    remote_username: r.get(5)?,
                    remote_store_epoch: r.get(6)?,
                    last_pulled_remote_seq: r.get(7)?,
                    last_pushed_local_seq: r.get(8)?,
                    remote_head_seq: r.get(9)?,
                    last_synced_at: r.get(10)?,
                    backoff_until: r.get(11)?,
                    consecutive_failures: r.get::<_, i64>(12)?.max(0) as u32,
                    last_error: r.get(13)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn save_sync_peer_config(
        &self,
        peer_key: &str,
        server_url: &str,
        remote_user_id: Option<&str>,
        remote_username: Option<&str>,
        enabled: bool,
    ) -> LumiResult<SyncPeerRecord> {
        let existing = self.read_sync_peer(peer_key)?;
        let identity_changed = existing.as_ref().is_none_or(|prev| {
            prev.server_url != server_url
                || (remote_user_id.is_some() && prev.remote_user_id.as_deref() != remote_user_id)
        });

        let conn = self.conn.lock();
        if identity_changed {
            conn.execute(
                "INSERT INTO sync_peers
                    (peer_key, enabled, auth_paused, server_url, remote_user_id, remote_username,
                     remote_store_epoch, last_pulled_remote_seq, last_pushed_local_seq,
                     remote_head_seq, last_synced_at, backoff_until, consecutive_failures, last_error)
                 VALUES (?1, ?2, 0, ?3, ?4, ?5, NULL, 0, 0, NULL, NULL, NULL, 0, NULL)
                 ON CONFLICT(peer_key) DO UPDATE SET
                    enabled = excluded.enabled,
                    auth_paused = 0,
                    server_url = excluded.server_url,
                    remote_user_id = excluded.remote_user_id,
                    remote_username = excluded.remote_username,
                    remote_store_epoch = NULL,
                    last_pulled_remote_seq = 0,
                    last_pushed_local_seq = 0,
                    remote_head_seq = NULL,
                    backoff_until = NULL,
                    consecutive_failures = 0,
                    last_error = NULL",
                params![
                    peer_key,
                    i64::from(enabled),
                    server_url,
                    remote_user_id,
                    remote_username,
                ],
            )?;
        } else {
            conn.execute(
                "UPDATE sync_peers
                 SET enabled = ?2,
                     auth_paused = 0,
                     remote_user_id = COALESCE(?3, remote_user_id),
                     remote_username = COALESCE(?4, remote_username),
                     backoff_until = NULL,
                     consecutive_failures = 0,
                     last_error = NULL
                 WHERE peer_key = ?1",
                params![
                    peer_key,
                    i64::from(enabled),
                    remote_user_id,
                    remote_username
                ],
            )?;
        }
        drop(conn);

        self.read_sync_peer(peer_key)?.ok_or_else(|| {
            LumiError::new(ErrorCode::StorageError, "Failed to persist sync_peers row")
        })
    }

    pub fn reset_sync_cursors_for_epoch(&self, peer_key: &str, new_epoch: &str) -> LumiResult<()> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE sync_peers
             SET remote_store_epoch = ?2,
                 last_pulled_remote_seq = 0,
                 last_pushed_local_seq = 0
             WHERE peer_key = ?1",
            params![peer_key, new_epoch],
        )?;
        Ok(())
    }

    pub fn advance_sync_push_cursor(
        &self,
        peer_key: &str,
        new_pushed_seq: i64,
        remote_head_seq: i64,
        remote_epoch: Option<&str>,
    ) -> LumiResult<()> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE sync_peers
             SET last_pushed_local_seq = ?2,
                 remote_head_seq = ?3,
                 remote_store_epoch = COALESCE(?4, remote_store_epoch)
             WHERE peer_key = ?1",
            params![peer_key, new_pushed_seq, remote_head_seq, remote_epoch],
        )?;
        Ok(())
    }

    /// Atomically applies a pulled remote event batch and advances `last_pulled_remote_seq`
    /// inside a single `BEGIN IMMEDIATE` transaction so crashes mid-catch-up never lose alignment.
    pub fn apply_pulled_batch_and_advance_cursor(
        &self,
        peer_key: &str,
        remote_epoch: &str,
        remote_head_seq: i64,
        incoming: &[DomainEvent],
        new_pulled_seq: i64,
        now: i64,
    ) -> LumiResult<usize> {
        self.apply_pulled_batch_with_raw_and_advance_cursor(
            peer_key,
            remote_epoch,
            remote_head_seq,
            incoming,
            None,
            new_pulled_seq,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_pulled_batch_with_raw_and_advance_cursor(
        &self,
        peer_key: &str,
        remote_epoch: &str,
        remote_head_seq: i64,
        incoming: &[DomainEvent],
        raw_commands: Option<&BTreeMap<String, String>>,
        new_pulled_seq: i64,
        now: i64,
    ) -> LumiResult<usize> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (accepted, rejected) =
            apply_remote_batch_in_tx(&tx, Some(peer_key), incoming, raw_commands)?;
        let rejection_warning = if rejected.is_empty() {
            None
        } else {
            Some(format!(
                "Skipped {} malformed remote event(s): {}",
                rejected.len(),
                rejected[0].message
            ))
        };

        tx.execute(
            "UPDATE sync_peers
             SET remote_store_epoch = CASE WHEN ?2 != '' THEN ?2 ELSE remote_store_epoch END,
                 remote_head_seq = ?3,
                 last_pulled_remote_seq = ?4,
                 last_synced_at = ?5,
                 auth_paused = 0,
                 backoff_until = NULL,
                 consecutive_failures = 0,
                 last_error = ?6
             WHERE peer_key = ?1",
            params![
                peer_key,
                remote_epoch,
                remote_head_seq,
                new_pulled_seq,
                now,
                rejection_warning
            ],
        )?;

        tx.commit()?;
        Ok(accepted)
    }

    pub fn record_sync_failure(
        &self,
        peer_key: &str,
        error_msg: &str,
        is_auth_failure: bool,
        now: i64,
    ) -> LumiResult<Option<i64>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let prev_failures: i64 = tx
            .query_row(
                "SELECT consecutive_failures FROM sync_peers WHERE peer_key = ?1",
                [peer_key],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);

        let next_failures = (prev_failures.max(0) as u32).saturating_add(1);
        let backoff = if is_auth_failure {
            None
        } else {
            let exp = next_failures.saturating_sub(1).min(6);
            let delay_ms = (5_000_i64).saturating_mul(1_i64 << exp).min(300_000);
            Some(now.saturating_add(delay_ms))
        };

        let truncated: String = error_msg.chars().take(400).collect();
        tx.execute(
            "UPDATE sync_peers
             SET auth_paused = ?2,
                 backoff_until = ?3,
                 consecutive_failures = ?4,
                 last_error = ?5
             WHERE peer_key = ?1",
            params![
                peer_key,
                i64::from(is_auth_failure),
                backoff,
                i64::from(next_failures),
                truncated
            ],
        )?;
        tx.commit()?;
        Ok(backoff)
    }
}

fn ensure_column_exists(
    conn: &Connection,
    table: &str,
    column: &str,
    definition: &str,
) -> LumiResult<()> {
    let pragma = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&pragma)?;
    let existing: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    if !existing.iter().any(|c| c == column) {
        let alter = format!("ALTER TABLE {table} ADD COLUMN {column} {definition}");
        conn.execute(&alter, [])?;
    }
    Ok(())
}

fn read_store_epoch_on_conn(conn: &Connection) -> LumiResult<String> {
    let val: Option<String> = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'store_epoch'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(val.unwrap_or_default())
}

pub fn deterministic_ingest_event_id(doc_id: &str, content_hash: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"lumi:ingest:v1:");
    hasher.update(doc_id.as_bytes());
    hasher.update(b":");
    hasher.update(content_hash.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    // Stamp RFC 9562 UUIDv8 version (0b1000) & variant (0b10) bits so `Uuid::parse_str` validates!
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes).to_string()
}

pub(crate) fn normalize_entity_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        if matches!(
            ch,
            '\u{00AD}'
                | '\u{061C}'
                | '\u{200B}'
                | '\u{200C}'
                | '\u{200D}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        ) || (ch.is_control() && !ch.is_whitespace())
        {
            continue;
        }
        let folded = match ch as u32 {
            0xFF01..=0xFF5E => char::from_u32(ch as u32 - 0xFEE0).unwrap_or(ch),
            0x3000 | 0x00A0 => ' ',
            _ => ch,
        };
        if folded.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lc in folded.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

pub(crate) fn deterministic_knowledge_entity_id(
    kind: KnowledgeEntityKind,
    name_norm: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"lumi:ke:v1:");
    hasher.update(kind.as_str().as_bytes());
    hasher.update(b":");
    hasher.update(name_norm.as_bytes());
    let digest = hasher.finalize();
    format!("ke_{}", hex::encode(&digest[..16]))
}

pub(crate) fn canonical_edge_endpoints<'a>(
    relation: KnowledgeRelation,
    from_id: &'a str,
    to_id: &'a str,
) -> (&'a str, &'a str) {
    if relation.is_symmetric() && from_id > to_id {
        (to_id, from_id)
    } else {
        (from_id, to_id)
    }
}

pub(crate) fn canonical_edge_triple_key(
    relation: KnowledgeRelation,
    from_id: &str,
    to_id: &str,
) -> String {
    let (cf, ct) = canonical_edge_endpoints(relation, from_id, to_id);
    format!("{}:{cf}:{ct}", relation.as_str())
}

pub(crate) fn deterministic_knowledge_edge_id(
    relation: KnowledgeRelation,
    from_id: &str,
    to_id: &str,
) -> String {
    let (cf, ct) = canonical_edge_endpoints(relation, from_id, to_id);
    let mut hasher = Sha256::new();
    hasher.update(b"lumi:ked:v1:");
    hasher.update(relation.as_str().as_bytes());
    hasher.update(b":");
    hasher.update(cf.as_bytes());
    hasher.update(b":");
    hasher.update(ct.as_bytes());
    let digest = hasher.finalize();
    format!("ked_{}", hex::encode(&digest[..16]))
}

fn actor_allows(actor: &EventActor, cmd: &DomainCommand) -> bool {
    match actor {
        EventActor::User | EventActor::Sync => true,
        EventActor::Scheduler => matches!(
            cmd,
            DomainCommand::UpsertSource { .. }
                | DomainCommand::UpsertSubscription { .. }
                | DomainCommand::IngestDocument { .. }
                | DomainCommand::AttachExtractedContent { .. }
                | DomainCommand::ImportLibraryDocument { .. }
                | DomainCommand::AttachLibraryChapter { .. }
                | DomainCommand::SetDocumentViewMode { .. }
                | DomainCommand::SetDocumentState {
                    cursor: None,
                    progress_observed_at: None,
                    ..
                }
        ),
        EventActor::Agent => matches!(
            cmd,
            DomainCommand::UpsertKnowledgeEntity { .. } | DomainCommand::UpsertKnowledgeEdge { .. }
        ),
        EventActor::Plugin | EventActor::Unknown(_) => false,
    }
}

fn validate_citation_anchor_shape(anchor: &CitationAnchor) -> LumiResult<()> {
    if anchor.document_id.trim().is_empty() || anchor.char_start > anchor.char_end {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "CitationAnchor requires non-empty document_id and char_start <= char_end",
        ));
    }
    Ok(())
}

fn validate_fsrs_finite(fsrs: &FsrsMemoryState, label: &str) -> LumiResult<()> {
    if !fsrs.stability.is_finite()
        || !fsrs.difficulty.is_finite()
        || !fsrs.elapsed_days.is_finite()
        || !fsrs.scheduled_days.is_finite()
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!("{label} FSRS state must contain finite numbers"),
        ));
    }
    Ok(())
}

/// Tier 1 stateless & version-stable validation. Runs on all local writes AND all incoming
/// remote sync events whose `actor` is known and whose `command` is not `DomainCommand::Unknown`.
pub(crate) fn validate_command_stateless_and_actor(
    actor: &EventActor,
    cmd: &DomainCommand,
    cmd_json_len: usize,
) -> LumiResult<()> {
    if actor.is_unknown() {
        return Err(LumiError::new(
            ErrorCode::Forbidden,
            "Unknown event actor is not permitted",
        ));
    }
    if matches!(cmd, DomainCommand::Unknown) {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Unknown domain command cannot be committed",
        ));
    }
    if !actor_allows(actor, cmd) {
        return Err(LumiError::new(
            ErrorCode::Forbidden,
            format!(
                "Actor '{}' is not permitted to emit this command",
                actor.as_str()
            ),
        ));
    }
    if cmd_json_len > MAX_COMMAND_JSON_BYTES {
        return Err(LumiError::new(
            ErrorCode::QuotaExceeded,
            "Single domain command event exceeds 256 KiB limit",
        ));
    }
    match cmd {
        DomainCommand::UpsertSource { id, title, .. } => {
            if id.trim().is_empty() || title.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Source id and title are required",
                ));
            }
        }
        DomainCommand::UpsertSourceCaptureRule { source_id, .. }
        | DomainCommand::DeleteSourceCaptureRule { source_id } => {
            if source_id.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Capture rule source_id is required",
                ));
            }
        }
        DomainCommand::UpsertSubscription { id, source_id, .. } => {
            if id.trim().is_empty() || source_id.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Subscription id and source_id are required",
                ));
            }
        }
        DomainCommand::RemoveSubscription { id } => {
            if id.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Subscription id is required",
                ));
            }
        }
        DomainCommand::IngestDocument { id, .. } => {
            if id.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Document id is required",
                ));
            }
        }
        DomainCommand::AttachExtractedContent { document_id, .. }
        | DomainCommand::SetDocumentViewMode { document_id, .. }
        | DomainCommand::PromoteToLibrary { document_id } => {
            if document_id.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "document_id is required",
                ));
            }
        }
        DomainCommand::SetDocumentState {
            document_id,
            cursor,
            ..
        } => {
            if document_id.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "SetDocumentState document_id is required",
                ));
            }
            if let Some(c) = cursor {
                if !c.scroll_ratio.is_finite() {
                    return Err(LumiError::new(
                        ErrorCode::ValidationFailed,
                        "ReadingCursor scroll_ratio must be finite",
                    ));
                }
            }
        }
        DomainCommand::UpsertFilterRule { id, .. } | DomainCommand::DeleteFilterRule { id } => {
            if id.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "FilterRule id is required",
                ));
            }
        }
        DomainCommand::SaveAnnotation {
            id, document_id, ..
        } => {
            if id.trim().is_empty() || document_id.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Annotation id and document_id are required",
                ));
            }
        }
        DomainCommand::DeleteAnnotation { id } => {
            if id.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Annotation id is required",
                ));
            }
        }
        DomainCommand::ImportLibraryDocument {
            document_id,
            title,
            total_chapters,
            linear_chapters,
            revision_id,
            ..
        } => {
            if document_id.trim().is_empty()
                || title.trim().is_empty()
                || revision_id.trim().is_empty()
                || *total_chapters == 0
                || *total_chapters > 10_000
                || *linear_chapters == 0
                || *linear_chapters > *total_chapters
            {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Invalid ImportLibraryDocument metadata or chapter bounds",
                ));
            }
        }
        DomainCommand::AttachLibraryChapter {
            document_id,
            revision_id,
            chapter_index,
            part_index,
            total_parts,
            ..
        } => {
            if document_id.trim().is_empty()
                || revision_id.trim().is_empty()
                || *chapter_index >= 10_000
                || *total_parts == 0
                || *total_parts > 1_024
                || *part_index >= *total_parts
            {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Invalid AttachLibraryChapter part or chapter bounds",
                ));
            }
        }
        DomainCommand::UpsertVocabCard { id, word, fsrs, .. } => {
            if id.trim().is_empty() || word.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "VocabCard id and word are required",
                ));
            }
            validate_fsrs_finite(fsrs, "VocabCard")?;
        }
        DomainCommand::DeleteVocabCard { id } => {
            if id.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "VocabCard id is required",
                ));
            }
        }
        DomainCommand::RecordVocabReview {
            review_id,
            card_id,
            next_fsrs,
            ..
        } => {
            if review_id.trim().is_empty() || card_id.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "VocabReview review_id and card_id are required",
                ));
            }
            validate_fsrs_finite(next_fsrs, "VocabReview")?;
        }
        DomainCommand::UpsertKnowledgeEntity {
            id,
            entity_kind,
            canonical_name,
            name_norm,
            ..
        } => {
            if id.trim().is_empty()
                || canonical_name.trim().is_empty()
                || name_norm.trim().is_empty()
            {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "KnowledgeEntity id, canonical_name, and name_norm are required",
                ));
            }
            let expected_id = deterministic_knowledge_entity_id(*entity_kind, name_norm);
            if *id != expected_id {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "KnowledgeEntity id does not match deterministic SHA-256 of (entity_kind, name_norm)",
                ));
            }
        }
        DomainCommand::DeleteKnowledgeEntity { id } => {
            if id.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "KnowledgeEntity id is required",
                ));
            }
        }
        DomainCommand::UpsertKnowledgeEdge {
            id,
            relation,
            from_entity_id,
            to_entity_id,
            strength_milli,
            evidence,
        } => {
            if id.trim().is_empty()
                || from_entity_id.trim().is_empty()
                || to_entity_id.trim().is_empty()
            {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "KnowledgeEdge id, from_entity_id, and to_entity_id are required",
                ));
            }
            if from_entity_id == to_entity_id {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "KnowledgeEdge cannot reference the same entity for both endpoints",
                ));
            }
            if *strength_milli > 1_000 {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "KnowledgeEdge strength_milli must be <= 1000",
                ));
            }
            let (cf, ct) = canonical_edge_endpoints(*relation, from_entity_id, to_entity_id);
            let expected_id = deterministic_knowledge_edge_id(*relation, cf, ct);
            if *id != expected_id {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "KnowledgeEdge id does not match deterministic canonical edge id",
                ));
            }
            for anchor in evidence {
                validate_citation_anchor_shape(anchor)?;
            }
        }
        DomainCommand::DeleteKnowledgeEdge {
            id,
            relation,
            from_entity_id,
            to_entity_id,
        } => {
            if id.trim().is_empty()
                || from_entity_id.trim().is_empty()
                || to_entity_id.trim().is_empty()
            {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "DeleteKnowledgeEdge id, from_entity_id, and to_entity_id are required",
                ));
            }
            if from_entity_id == to_entity_id {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "DeleteKnowledgeEdge cannot reference the same entity for both endpoints",
                ));
            }
            let (cf, ct) = canonical_edge_endpoints(*relation, from_entity_id, to_entity_id);
            let expected_id = deterministic_knowledge_edge_id(*relation, cf, ct);
            if *id != expected_id {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "DeleteKnowledgeEdge id does not match deterministic canonical edge id",
                ));
            }
        }
        DomainCommand::SaveSynthesisNote {
            id, title, anchors, ..
        } => {
            if id.trim().is_empty() || title.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "SynthesisNote id and title are required",
                ));
            }
            for anchor in anchors {
                validate_citation_anchor_shape(anchor)?;
            }
        }
        DomainCommand::DeleteSynthesisNote { id } => {
            if id.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "SynthesisNote id is required",
                ));
            }
        }
        DomainCommand::Unknown => unreachable!("handled above"),
    }
    Ok(())
}

/// Tier 2 local-origination-only validation. Runs ONLY in `commit_events` (NEVER on remote
/// sync / E2EE replay or `rebuild_projections()`).
fn validate_command_local_origin(conn: &Connection, cmd: &DomainCommand) -> LumiResult<()> {
    match cmd {
        DomainCommand::UpsertFilterRule {
            name,
            scope,
            conditions,
            actions,
            ..
        } => {
            validate_filter_rule_input(name, scope, conditions, actions)?;
        }
        DomainCommand::UpsertSourceCaptureRule { rule, .. } => {
            crate::capture::validate_capture_rule(rule)?;
        }
        DomainCommand::SetDocumentState {
            document_id,
            cursor: Some(c),
            ..
        } => {
            if let Some((meta_rev, linear_cap)) = conn
                .query_row(
                    "SELECT revision_id, linear_chapters FROM library_document_meta WHERE document_id = ?1",
                    [document_id.trim()],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)),
                )
                .optional()?
            {
                // Server NEVER auto-populates `cursor.revision_id`. Clients must send it explicitly.
                match c
                    .revision_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    None => {
                        return Err(LumiError::new(
                            ErrorCode::ValidationFailed,
                            "Reading cursor for multi-chapter library document requires explicit revision_id",
                        ));
                    }
                    Some(rev) if rev != meta_rev => {
                        return Err(LumiError::new(
                            ErrorCode::Conflict,
                            format!(
                                "Stale reading cursor revision_id '{rev}' does not match active revision '{meta_rev}'"
                            ),
                        ));
                    }
                    Some(_) => {}
                }
                if c.chapter_index >= linear_cap {
                    return Err(LumiError::new(
                        ErrorCode::ValidationFailed,
                        "Nonlinear footnote or out-of-range chapter cannot overwrite primary reading cursor",
                    ));
                }
            }
        }
        DomainCommand::UpsertKnowledgeEntity {
            canonical_name,
            name_norm,
            ..
        } => {
            let expected_norm = normalize_entity_name(canonical_name);
            if expected_norm.is_empty() || *name_norm != expected_norm {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "UpsertKnowledgeEntity name_norm must equal normalize_entity_name(canonical_name)",
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn append_commands_in_tx(
    tx: &Transaction<'_>,
    actor: EventActor,
    commands: &[DomainCommand],
    use_deterministic_ingest_ids: bool,
    validate_local_origin: bool,
) -> LumiResult<Vec<DomainEvent>> {
    if actor.is_unknown() {
        return Err(LumiError::new(
            ErrorCode::Forbidden,
            "Unknown event actor is not permitted for local writes",
        ));
    }
    let last_hlc: Option<i64> =
        tx.query_row("SELECT MAX(hlc_ts) FROM domain_events", [], |r| r.get(0))?;
    let now = now_ms();
    // Gate 2 M1: clamp far-future peer timestamps ONLY when advancing our local clock, never
    // rewriting stored remote event timestamps so all replicas agree on exact `(hlc_ts, event_id)`.
    let clamped_last = last_hlc
        .unwrap_or(0)
        .min(now.saturating_add(MAX_HLC_FUTURE_DRIFT_MS));
    let mut hlc = now.max(clamped_last);
    let mut applied_events = Vec::with_capacity(commands.len());

    for cmd in commands {
        let cmd_json = serde_json::to_string(cmd)?;
        validate_command_stateless_and_actor(&actor, cmd, cmd_json.len())?;
        if validate_local_origin {
            validate_command_local_origin(tx, cmd)?;
        }

        let event_id = if use_deterministic_ingest_ids {
            match cmd {
                DomainCommand::IngestDocument {
                    id,
                    title,
                    canonical_url,
                    content_html,
                    plain_text,
                    attachments,
                    thread_parent_id,
                    ..
                } => {
                    let chash = crate::feed::compute_feed_content_hash_v2(
                        title,
                        canonical_url.as_deref(),
                        content_html,
                        plain_text,
                        attachments.as_deref().unwrap_or(&[]),
                        thread_parent_id.as_deref(),
                    );
                    deterministic_ingest_event_id(id, &chash)
                }
                _ => Uuid::now_v7().to_string(),
            }
        } else {
            Uuid::now_v7().to_string()
        };

        if use_deterministic_ingest_ids {
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT seq FROM domain_events WHERE event_id = ?1",
                    [&event_id],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_some() {
                continue;
            }
        }

        hlc += 1;
        tx.execute(
            "INSERT INTO domain_events (event_id, hlc_ts, actor, command_json, origin_peer)
             VALUES (?1, ?2, ?3, ?4, NULL)",
            params![event_id, hlc, actor.as_str(), cmd_json],
        )?;
        let seq = tx.last_insert_rowid();
        let event = DomainEvent {
            seq,
            event_id,
            hlc_ts: hlc,
            actor: actor.clone(),
            command: cmd.clone(),
        };
        apply_event(tx, &event)?;
        applied_events.push(event);
    }

    Ok(applied_events)
}

fn apply_remote_batch_in_tx(
    tx: &Transaction<'_>,
    origin_peer: Option<&str>,
    incoming: &[DomainEvent],
    raw_commands: Option<&BTreeMap<String, String>>,
) -> LumiResult<(usize, Vec<SyncRejectedEvent>)> {
    let mut accepted = 0usize;
    let mut rejected = Vec::new();

    for ev in incoming {
        let ev_id = ev.event_id.trim();
        if ev_id.is_empty() || ev_id.len() > 64 {
            rejected.push(SyncRejectedEvent {
                event_id: ev.event_id.clone(),
                code: ErrorCode::ValidationFailed,
                message: "Invalid event_id length".into(),
            });
            continue;
        }

        // Gate 2 M1: preserve the exact `ev.hlc_ts` emitted by the origin peer so LWW `(hlc_ts, event_id)`
        // resolves identically across every device without per-receiver clamp divergence.
        let verbatim_hlc = ev.hlc_ts;

        let exists: Option<i64> = tx
            .query_row(
                "SELECT seq FROM domain_events WHERE event_id = ?1",
                [ev_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            continue;
        }

        // Isolate each incoming event inside a SAVEPOINT so a single validation/FK violation
        // never poisons an entire sync batch.
        tx.execute_batch("SAVEPOINT sp_remote_event;")?;
        let step_res: LumiResult<()> = (|| {
            // Gate 2 M7 & Medium 3: verify any supplied raw JSON command payload parses to the exact
            // same `DomainCommand` as `ev.command` before storing and applying, guaranteeing Invariant 2
            // (100% agreement between live projections and `rebuild_projections()`) while preserving
            // unknown future M3+ ops/fields verbatim.
            let (cmd_json, effective_cmd) = match raw_commands.and_then(|map| map.get(ev_id)) {
                Some(raw) => {
                    if raw.len() > MAX_SYNC_BATCH_BYTES {
                        return Err(LumiError::new(
                            ErrorCode::ValidationFailed,
                            "raw_commands entry exceeds maximum sync batch size",
                        ));
                    }
                    let val: serde_json::Value = serde_json::from_str(raw).map_err(|_| {
                        LumiError::new(
                            ErrorCode::ValidationFailed,
                            "raw_commands entry must be valid JSON",
                        )
                    })?;
                    if !val.is_object() {
                        return Err(LumiError::new(
                            ErrorCode::ValidationFailed,
                            "raw_commands entry must be a JSON object",
                        ));
                    }
                    let parsed_from_raw = serde_json::from_str::<DomainCommand>(raw)
                        .unwrap_or(DomainCommand::Unknown);
                    if serde_json::to_value(&parsed_from_raw)? != serde_json::to_value(&ev.command)?
                    {
                        return Err(LumiError::new(
                            ErrorCode::ValidationFailed,
                            "raw_commands entry does not match event command",
                        ));
                    }
                    (raw.clone(), parsed_from_raw)
                }
                None => (serde_json::to_string(&ev.command)?, ev.command.clone()),
            };
            // Forward-compatible sync (Note E): store unknown actors / unknown commands inertly
            // without escalating to `User`; validate all known-actor, known-command events.
            let stored_actor = ev.actor.normalize_for_remote_storage();
            if !stored_actor.is_unknown() && !matches!(effective_cmd, DomainCommand::Unknown) {
                validate_command_stateless_and_actor(
                    &stored_actor,
                    &effective_cmd,
                    cmd_json.len(),
                )?;
            } else if cmd_json.len() > MAX_COMMAND_JSON_BYTES {
                return Err(LumiError::new(
                    ErrorCode::QuotaExceeded,
                    "Remote domain command event exceeds 256 KiB limit",
                ));
            }
            tx.execute(
                "INSERT INTO domain_events (event_id, hlc_ts, actor, command_json, origin_peer)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    ev_id,
                    verbatim_hlc,
                    stored_actor.as_str(),
                    cmd_json,
                    origin_peer
                ],
            )?;
            let local_seq = tx.last_insert_rowid();
            let stored = DomainEvent {
                seq: local_seq,
                event_id: ev_id.to_string(),
                hlc_ts: verbatim_hlc,
                actor: stored_actor,
                command: effective_cmd,
            };
            apply_event(tx, &stored)?;
            Ok(())
        })();

        match step_res {
            Ok(()) => {
                tx.execute_batch("RELEASE SAVEPOINT sp_remote_event;")?;
                accepted += 1;
            }
            Err(err) => {
                tx.execute_batch(
                    "ROLLBACK TO SAVEPOINT sp_remote_event; RELEASE SAVEPOINT sp_remote_event;",
                )?;
                rejected.push(SyncRejectedEvent {
                    event_id: ev.event_id.clone(),
                    code: err.code(),
                    message: err.to_string(),
                });
            }
        }
    }

    Ok((accepted, rejected))
}

fn is_tombstoned_after(
    tx: &Transaction<'_>,
    entity_kind: &str,
    entity_id: &str,
    event_hlc: i64,
    event_id: &str,
) -> LumiResult<bool> {
    let row: Option<(i64, String)> = tx
        .query_row(
            "SELECT deleted_hlc, COALESCE(deleted_event_id, '')
             FROM deleted_tombstones
             WHERE entity_kind = ?1 AND entity_id = ?2",
            params![entity_kind, entity_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.is_some_and(|(d_hlc, d_eid)| {
        d_hlc > event_hlc || (d_hlc == event_hlc && d_eid.as_str() > event_id)
    }))
}

fn record_tombstone(
    tx: &Transaction<'_>,
    entity_kind: &str,
    entity_id: &str,
    event_hlc: i64,
    event_id: &str,
) -> LumiResult<()> {
    tx.execute(
        "INSERT INTO deleted_tombstones (entity_kind, entity_id, deleted_hlc, deleted_event_id)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
            deleted_hlc = excluded.deleted_hlc,
            deleted_event_id = excluded.deleted_event_id
         WHERE excluded.deleted_hlc > deleted_tombstones.deleted_hlc
            OR (excluded.deleted_hlc = deleted_tombstones.deleted_hlc
                AND excluded.deleted_event_id >= deleted_tombstones.deleted_event_id)",
        params![entity_kind, entity_id, event_hlc, event_id],
    )?;
    Ok(())
}

fn clear_tombstone_if_older_or_equal(
    tx: &Transaction<'_>,
    entity_kind: &str,
    entity_id: &str,
    event_hlc: i64,
    event_id: &str,
) -> LumiResult<()> {
    tx.execute(
        "DELETE FROM deleted_tombstones
         WHERE entity_kind = ?1
           AND entity_id = ?2
           AND (deleted_hlc < ?3 OR (deleted_hlc = ?3 AND deleted_event_id <= ?4))",
        params![entity_kind, entity_id, event_hlc, event_id],
    )?;
    Ok(())
}

fn sanitize_incoming_attachments(raw: Option<&[MediaAttachment]>) -> Vec<MediaAttachment> {
    const MAX_ATTACHMENTS_PER_DOC: usize = 32;
    let Some(items) = raw else {
        return Vec::new();
    };
    let mut clean = Vec::new();
    for item in items.iter().take(MAX_ATTACHMENTS_PER_DOC * 2) {
        if clean.len() >= MAX_ATTACHMENTS_PER_DOC {
            break;
        }
        let Some(url) = crate::feed::sanitize_media_url(&item.url, None) else {
            continue;
        };
        let thumbnail_url = item
            .thumbnail_url
            .as_deref()
            .and_then(|u| crate::feed::sanitize_media_url(u, None));
        let title = item
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(512).collect::<String>());
        let mime_type = item
            .mime_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(128).collect::<String>());
        let byte_length = item.byte_length.map(|b| b.min(9_007_199_254_740_991));
        let width = item.width.map(|w| w.min(16_384));
        let height = item.height.map(|h| h.min(16_384));
        clean.push(MediaAttachment {
            url,
            mime_type,
            kind: item.kind,
            title,
            duration_secs: item.duration_secs,
            byte_length,
            width,
            height,
            thumbnail_url,
        });
    }
    clean
}

fn resolve_thread_root(doc_id: &str, parent_map: &HashMap<String, String>) -> String {
    const MAX_THREAD_DEPTH: usize = 32;
    let mut cur = doc_id;
    let mut visited: Vec<&str> = Vec::with_capacity(8);
    for _ in 0..MAX_THREAD_DEPTH {
        visited.push(cur);
        let Some(parent) = parent_map.get(cur) else {
            break;
        };
        if parent.is_empty() || visited.contains(&parent.as_str()) {
            break;
        }
        cur = parent.as_str();
    }
    cur.to_string()
}

fn resolve_thread_root_on_conn(conn: &Connection, doc_id: &str) -> String {
    const MAX_THREAD_DEPTH: usize = 32;
    let mut cur = doc_id.to_string();
    let mut visited: Vec<String> = Vec::with_capacity(8);
    for _ in 0..MAX_THREAD_DEPTH {
        visited.push(cur.clone());
        let parent: Option<Option<String>> = conn
            .query_row(
                "SELECT thread_parent_id FROM documents WHERE id = ?1",
                [&cur],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        let Some(Some(pid)) = parent else {
            break;
        };
        if pid.is_empty() || visited.iter().any(|v| v == &pid) {
            break;
        }
        cur = pid;
    }
    cur
}

fn read_capture_rules_on_conn(conn: &Connection) -> LumiResult<Vec<SourceCaptureRuleRecord>> {
    let mut stmt = conn.prepare(
        "SELECT source_id, rule_json, catalog_id, updated_at
         FROM source_capture_rules ORDER BY source_id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (source_id, rule_json, catalog_id, updated_at) = row?;
        if let Ok(rule) = serde_json::from_str::<SiteCaptureRule>(&rule_json) {
            out.push(SourceCaptureRuleRecord {
                source_id,
                rule,
                catalog_id,
                updated_at,
            });
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct StoredFilterRulePayload {
    pub scope: crate::models::FilterScope,
    pub match_mode: crate::models::FilterMatchMode,
    pub conditions: Vec<crate::models::FilterCondition>,
    pub actions: crate::models::FilterRuleActions,
}

fn read_filter_rules_on_conn(conn: &Connection) -> LumiResult<Vec<FilterRule>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, enabled, priority, rule_json, validation_state, invalid_reason,
                created_at, updated_at
         FROM filter_rules
         ORDER BY priority DESC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)? != 0,
            r.get::<_, i32>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, i64>(7)?,
            r.get::<_, i64>(8)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (
            id,
            name,
            enabled,
            priority,
            rule_json,
            val_str,
            invalid_reason,
            created_at,
            updated_at,
        ) = row?;
        if let Ok(payload) = serde_json::from_str::<StoredFilterRulePayload>(&rule_json) {
            out.push(FilterRule {
                id,
                name,
                enabled,
                priority,
                scope: payload.scope,
                match_mode: payload.match_mode,
                conditions: payload.conditions,
                actions: payload.actions,
                validation_state: RuleValidationState::parse(&val_str),
                invalid_reason,
                created_at,
                updated_at,
            });
        }
    }
    Ok(out)
}

fn validate_stored_filter_rule_nonfatal(
    name: &str,
    scope: &crate::models::FilterScope,
    conditions: &[crate::models::FilterCondition],
    actions: &crate::models::FilterRuleActions,
) -> (RuleValidationState, Option<String>) {
    match validate_filter_rule_input(name, scope, conditions, actions) {
        Ok(()) => (RuleValidationState::Valid, None),
        Err(err) => (RuleValidationState::Invalid, Some(err.to_string())),
    }
}

fn sanitize_http_url_opt(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    let parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.host_str().is_none()
    {
        return None;
    }
    Some(parsed.to_string())
}

fn apply_stored_extracted_content_if_present(
    tx: &Transaction<'_>,
    document_id: &str,
) -> LumiResult<()> {
    type StoredExtractionRow = (
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        String,
    );
    let stored: Option<StoredExtractionRow> = tx
        .query_row(
            "SELECT title, author, summary, content_html, plain_text
             FROM document_extracted_contents WHERE document_id = ?1",
            [document_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((ext_title, ext_author, ext_summary, ext_html, ext_plain)) = stored else {
        return Ok(());
    };
    let cur: Option<(String, String)> = tx
        .query_row(
            "SELECT title, summary FROM documents WHERE id = ?1",
            [document_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((cur_title, cur_summary)) = cur else {
        return Ok(());
    };
    let next_title = ext_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(cur_title.as_str());
    let next_summary = ext_summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(cur_summary.as_str());
    let simhash_i64 = compute_document_simhash(next_title, &ext_plain) as i64;
    tx.execute(
        "UPDATE documents
         SET title = ?2,
             author = COALESCE(?3, author),
             summary = ?4,
             content_html = ?5,
             plain_text = ?6,
             has_extracted_content = 1,
             simhash = ?7
         WHERE id = ?1",
        params![
            document_id,
            next_title,
            ext_author,
            next_summary,
            ext_html,
            ext_plain,
            simhash_i64
        ],
    )?;
    update_coordinates_and_reanchor_annotations(
        tx,
        document_id,
        next_title,
        next_summary,
        &ext_plain,
    )?;
    Ok(())
}

fn hlc_wins(incoming_ts: i64, incoming_eid: &str, cur_ts: i64, cur_eid: &str) -> bool {
    incoming_ts > cur_ts || (incoming_ts == cur_ts && incoming_eid >= cur_eid)
}

fn apply_event(tx: &Transaction<'_>, ev: &DomainEvent) -> LumiResult<()> {
    if ev.actor.is_unknown() || matches!(ev.command, DomainCommand::Unknown) {
        return Ok(());
    }
    if !actor_allows(&ev.actor, &ev.command) {
        return Ok(());
    }
    let ts = ev.hlc_ts;
    let eid = ev.event_id.as_str();
    match &ev.command {
        DomainCommand::UpsertSource {
            id,
            kind,
            title,
            site_url,
            feed_url,
        } => {
            if id.trim().is_empty() || title.trim().is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Source id and title are required",
                ));
            }
            tx.execute(
                "INSERT INTO sources
                    (id, kind, title, site_url, feed_url, created_at, updated_at, updated_event_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET
                    created_at = MIN(sources.created_at, excluded.created_at),
                    kind = CASE
                        WHEN excluded.updated_at > sources.updated_at
                          OR (excluded.updated_at = sources.updated_at AND excluded.updated_event_id >= sources.updated_event_id)
                        THEN excluded.kind ELSE sources.kind END,
                    title = CASE
                        WHEN excluded.updated_at > sources.updated_at
                          OR (excluded.updated_at = sources.updated_at AND excluded.updated_event_id >= sources.updated_event_id)
                        THEN excluded.title ELSE sources.title END,
                    site_url = CASE
                        WHEN excluded.updated_at > sources.updated_at
                          OR (excluded.updated_at = sources.updated_at AND excluded.updated_event_id >= sources.updated_event_id)
                        THEN COALESCE(excluded.site_url, sources.site_url)
                        ELSE COALESCE(sources.site_url, excluded.site_url) END,
                    feed_url = CASE
                        WHEN excluded.updated_at > sources.updated_at
                          OR (excluded.updated_at = sources.updated_at AND excluded.updated_event_id >= sources.updated_event_id)
                        THEN COALESCE(excluded.feed_url, sources.feed_url)
                        ELSE COALESCE(sources.feed_url, excluded.feed_url) END,
                    updated_event_id = CASE
                        WHEN excluded.updated_at > sources.updated_at
                          OR (excluded.updated_at = sources.updated_at AND excluded.updated_event_id >= sources.updated_event_id)
                        THEN excluded.updated_event_id ELSE sources.updated_event_id END,
                    updated_at = CASE
                        WHEN excluded.updated_at > sources.updated_at
                          OR (excluded.updated_at = sources.updated_at AND excluded.updated_event_id >= sources.updated_event_id)
                        THEN excluded.updated_at ELSE sources.updated_at END",
                params![id, kind.as_str(), title.trim(), site_url, feed_url, ts, eid],
            )?;
        }
        DomainCommand::UpsertSourceCaptureRule {
            source_id,
            rule,
            catalog_id,
        } => {
            let sid = source_id.trim();
            if sid.is_empty() {
                return Ok(());
            }
            if is_tombstoned_after(tx, "source_capture_rule", sid, ts, eid)? {
                return Ok(());
            }
            clear_tombstone_if_older_or_equal(tx, "source_capture_rule", sid, ts, eid)?;
            let rule_json = serde_json::to_string(rule)?;
            tx.execute(
                "INSERT INTO source_capture_rules
                    (source_id, rule_json, catalog_id, updated_at, updated_event_id)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(source_id) DO UPDATE SET
                    rule_json = excluded.rule_json,
                    catalog_id = excluded.catalog_id,
                    updated_at = excluded.updated_at,
                    updated_event_id = excluded.updated_event_id
                 WHERE excluded.updated_at > source_capture_rules.updated_at
                    OR (excluded.updated_at = source_capture_rules.updated_at
                        AND excluded.updated_event_id >= source_capture_rules.updated_event_id)",
                params![sid, rule_json, catalog_id, ts, eid],
            )?;
        }
        DomainCommand::DeleteSourceCaptureRule { source_id } => {
            let sid = source_id.trim();
            if sid.is_empty() {
                return Ok(());
            }
            record_tombstone(tx, "source_capture_rule", sid, ts, eid)?;
            tx.execute(
                "DELETE FROM source_capture_rules
                 WHERE source_id = ?1
                   AND (updated_at < ?2 OR (updated_at = ?2 AND updated_event_id <= ?3))",
                params![sid, ts, eid],
            )?;
        }
        DomainCommand::UpsertSubscription {
            id,
            source_id,
            folder,
            title_override,
            view_mode,
            is_muted,
            is_paused,
            sort_order,
        } => {
            if is_tombstoned_after(tx, "subscription", id, ts, eid)? {
                return Ok(());
            }
            clear_tombstone_if_older_or_equal(tx, "subscription", id, ts, eid)?;
            tx.execute(
                "INSERT INTO subscriptions
                    (id, source_id, folder, title_override, view_mode, is_muted, is_paused, sort_order,
                     created_at, updated_at, updated_event_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET
                    created_at = MIN(subscriptions.created_at, excluded.created_at),
                    folder = CASE
                        WHEN excluded.updated_at > subscriptions.updated_at
                          OR (excluded.updated_at = subscriptions.updated_at AND excluded.updated_event_id >= subscriptions.updated_event_id)
                        THEN excluded.folder ELSE subscriptions.folder END,
                    title_override = CASE
                        WHEN excluded.updated_at > subscriptions.updated_at
                          OR (excluded.updated_at = subscriptions.updated_at AND excluded.updated_event_id >= subscriptions.updated_event_id)
                        THEN excluded.title_override ELSE subscriptions.title_override END,
                    view_mode = CASE
                        WHEN excluded.updated_at > subscriptions.updated_at
                          OR (excluded.updated_at = subscriptions.updated_at AND excluded.updated_event_id >= subscriptions.updated_event_id)
                        THEN excluded.view_mode ELSE subscriptions.view_mode END,
                    is_muted = CASE
                        WHEN excluded.updated_at > subscriptions.updated_at
                          OR (excluded.updated_at = subscriptions.updated_at AND excluded.updated_event_id >= subscriptions.updated_event_id)
                        THEN excluded.is_muted ELSE subscriptions.is_muted END,
                    is_paused = CASE
                        WHEN excluded.updated_at > subscriptions.updated_at
                          OR (excluded.updated_at = subscriptions.updated_at AND excluded.updated_event_id >= subscriptions.updated_event_id)
                        THEN excluded.is_paused ELSE subscriptions.is_paused END,
                    sort_order = CASE
                        WHEN excluded.updated_at > subscriptions.updated_at
                          OR (excluded.updated_at = subscriptions.updated_at AND excluded.updated_event_id >= subscriptions.updated_event_id)
                        THEN excluded.sort_order ELSE subscriptions.sort_order END,
                    updated_event_id = CASE
                        WHEN excluded.updated_at > subscriptions.updated_at
                          OR (excluded.updated_at = subscriptions.updated_at AND excluded.updated_event_id >= subscriptions.updated_event_id)
                        THEN excluded.updated_event_id ELSE subscriptions.updated_event_id END,
                    updated_at = CASE
                        WHEN excluded.updated_at > subscriptions.updated_at
                          OR (excluded.updated_at = subscriptions.updated_at AND excluded.updated_event_id >= subscriptions.updated_event_id)
                        THEN excluded.updated_at ELSE subscriptions.updated_at END",
                params![
                    id,
                    source_id,
                    folder.trim(),
                    title_override,
                    view_mode.as_str(),
                    i64::from(*is_muted),
                    i64::from(*is_paused),
                    sort_order,
                    ts,
                    eid
                ],
            )?;
        }
        DomainCommand::RemoveSubscription { id } => {
            record_tombstone(tx, "subscription", id, ts, eid)?;
            tx.execute(
                "DELETE FROM subscriptions
                 WHERE id = ?1
                   AND (updated_at < ?2 OR (updated_at = ?2 AND updated_event_id <= ?3))",
                params![id, ts, eid],
            )?;
        }
        DomainCommand::IngestDocument {
            id,
            source_id,
            kind,
            canonical_url,
            title,
            author,
            summary,
            content_html,
            plain_text,
            published_at,
            published_at_estimated,
            attachments,
            thread_parent_id,
        } => {
            let clean_canonical = sanitize_http_url_opt(canonical_url.as_deref());
            let clean_atts = sanitize_incoming_attachments(attachments.as_deref());
            let clean_thread_parent = thread_parent_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 128)
                .map(ToString::to_string);
            let computed_hash = crate::feed::compute_feed_content_hash_v2(
                title,
                clean_canonical.as_deref(),
                content_html,
                plain_text,
                &clean_atts,
                clean_thread_parent.as_deref(),
            );
            let atts_json = serde_json::to_string(&clean_atts)?;
            let is_estimated = published_at_estimated.unwrap_or(false);

            let is_promoted: bool = tx
                .query_row(
                    "SELECT 1 FROM document_library_promotions WHERE document_id = ?1",
                    [id],
                    |_| Ok(true),
                )
                .optional()?
                .unwrap_or(false);
            let effective_kind_str = if is_promoted || *kind == DocumentKind::LibraryItem {
                DocumentKind::LibraryItem.as_str()
            } else {
                kind.as_str()
            };

            type ExistingDocRow = (String, i64, i64, String, String, String, i64, i64);
            let existing: Option<ExistingDocRow> = tx
                .query_row(
                    "SELECT kind, has_extracted_content, COALESCE(ingest_hlc, 0),
                            COALESCE(ingest_event_id, ''), summary, plain_text,
                            published_at, COALESCE(published_at_estimated, 0)
                     FROM documents WHERE id = ?1",
                    [id],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                        ))
                    },
                )
                .optional()?;

            let (effective_pub, effective_estimated) =
                if let Some((_, _, _, _, _, _, prev_pub, prev_est)) = &existing {
                    let prev_is_est = *prev_est != 0;
                    match (prev_is_est, is_estimated) {
                        (true, true) => ((*prev_pub).min(*published_at), true),
                        (true, false) => (*published_at, false),
                        (false, true) => (*prev_pub, false),
                        (false, false) => {
                            if existing
                                .as_ref()
                                .is_some_and(|(_, _, cur_hlc, cur_eid, ..)| {
                                    hlc_wins(ts, eid, *cur_hlc, cur_eid)
                                })
                            {
                                (*published_at, false)
                            } else {
                                (*prev_pub, false)
                            }
                        }
                    }
                } else {
                    (*published_at, is_estimated)
                };

            if let Some((ref cur_k, _, cur_hlc, ref cur_eid, ..)) = existing {
                if !hlc_wins(ts, eid, cur_hlc, cur_eid) {
                    let merged_kind =
                        if cur_k == "library_item" || effective_kind_str == "library_item" {
                            "library_item"
                        } else {
                            cur_k.as_str()
                        };
                    tx.execute(
                        "UPDATE documents
                         SET created_at = MIN(created_at, ?2),
                             kind = ?3,
                             published_at = ?4,
                             published_at_estimated = ?5,
                             author = COALESCE(author, ?6),
                             canonical_url = COALESCE(canonical_url, ?7),
                             thread_parent_id = COALESCE(thread_parent_id, ?8)
                         WHERE id = ?1",
                        params![
                            id,
                            ts,
                            merged_kind,
                            effective_pub,
                            i64::from(effective_estimated),
                            author,
                            clean_canonical,
                            clean_thread_parent,
                        ],
                    )?;
                    apply_stored_extracted_content_if_present(tx, id)?;
                    return Ok(());
                }
            }

            // Preserve Readability-extracted full-text or promoted library content from being
            // overwritten back to a short feed summary on subsequent feed polls.
            let preserve_body = existing
                .as_ref()
                .is_some_and(|(cur_k, has_ext, ..)| *has_ext != 0 || cur_k == "library_item");

            if let Some((_, _, _, _, _, cur_plain, _, _)) = existing.filter(|_| preserve_body) {
                tx.execute(
                    "UPDATE documents
                     SET created_at = MIN(created_at, ?7),
                         kind = ?10,
                         title = ?2,
                         author = COALESCE(?3, author),
                         summary = ?13,
                         canonical_url = COALESCE(?4, canonical_url),
                         published_at = ?5,
                         published_at_estimated = ?11,
                         feed_content_hash = ?6,
                         ingest_hlc = ?7,
                         ingest_event_id = ?12,
                         attachments_json = CASE WHEN ?8 != '[]' THEN ?8 ELSE attachments_json END,
                         thread_parent_id = COALESCE(?9, thread_parent_id)
                     WHERE id = ?1",
                    params![
                        id,
                        title,
                        author,
                        clean_canonical,
                        effective_pub,
                        computed_hash,
                        ts,
                        atts_json,
                        clean_thread_parent,
                        effective_kind_str,
                        i64::from(effective_estimated),
                        eid,
                        summary,
                    ],
                )?;
                tx.execute("DELETE FROM documents_fts WHERE document_id = ?1", [id])?;
                tx.execute(
                    "INSERT INTO documents_fts (document_id, title, summary, plain_text)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![id, title, summary, cur_plain],
                )?;
                apply_stored_extracted_content_if_present(tx, id)?;
            } else {
                let simhash_i64 = compute_document_simhash(title, plain_text) as i64;
                tx.execute(
                    "INSERT INTO documents
                        (id, source_id, kind, canonical_url, title, author, summary, content_html, plain_text,
                         feed_content_hash, ingest_hlc, ingest_event_id, published_at, published_at_estimated,
                         attachments_json, thread_parent_id, simhash, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?17, ?12, ?13, ?14, ?15, ?16, ?11)
                     ON CONFLICT(id) DO UPDATE SET
                        created_at = MIN(documents.created_at, excluded.created_at),
                        kind = CASE WHEN documents.kind = 'library_item' THEN 'library_item' ELSE excluded.kind END,
                        title = excluded.title,
                        author = excluded.author,
                        summary = excluded.summary,
                        content_html = excluded.content_html,
                        plain_text = excluded.plain_text,
                        feed_content_hash = excluded.feed_content_hash,
                        ingest_hlc = excluded.ingest_hlc,
                        ingest_event_id = excluded.ingest_event_id,
                        published_at = excluded.published_at,
                        published_at_estimated = excluded.published_at_estimated,
                        attachments_json = excluded.attachments_json,
                        thread_parent_id = COALESCE(excluded.thread_parent_id, documents.thread_parent_id),
                        simhash = excluded.simhash
                     WHERE excluded.ingest_hlc > COALESCE(documents.ingest_hlc, 0)
                        OR (excluded.ingest_hlc = COALESCE(documents.ingest_hlc, 0)
                            AND excluded.ingest_event_id >= COALESCE(documents.ingest_event_id, ''))",
                    params![
                        id,
                        source_id,
                        effective_kind_str,
                        clean_canonical,
                        title,
                        author,
                        summary,
                        content_html,
                        plain_text,
                        computed_hash,
                        ts,
                        effective_pub,
                        i64::from(effective_estimated),
                        atts_json,
                        clean_thread_parent,
                        simhash_i64,
                        eid,
                    ],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO document_states (document_id, is_read, is_starred)
                     VALUES (?1, 0, 0)",
                    [id],
                )?;

                update_coordinates_and_reanchor_annotations(tx, id, title, summary, plain_text)?;
                apply_stored_extracted_content_if_present(tx, id)?;
            }
        }
        DomainCommand::AttachExtractedContent {
            document_id,
            title,
            author,
            summary,
            content_html,
            plain_text,
            ..
        } => {
            let doc_id = document_id.trim();
            if doc_id.is_empty() {
                return Ok(());
            }
            tx.execute(
                "INSERT INTO document_extracted_contents
                    (document_id, title, author, summary, content_html, plain_text, updated_hlc, updated_event_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(document_id) DO UPDATE SET
                    title = excluded.title,
                    author = excluded.author,
                    summary = excluded.summary,
                    content_html = excluded.content_html,
                    plain_text = excluded.plain_text,
                    updated_hlc = excluded.updated_hlc,
                    updated_event_id = excluded.updated_event_id
                 WHERE excluded.updated_hlc > document_extracted_contents.updated_hlc
                    OR (excluded.updated_hlc = document_extracted_contents.updated_hlc
                        AND excluded.updated_event_id >= document_extracted_contents.updated_event_id)",
                params![doc_id, title, author, summary, content_html, plain_text, ts, eid],
            )?;
            apply_stored_extracted_content_if_present(tx, doc_id)?;
        }
        DomainCommand::SetDocumentState {
            document_id,
            is_read,
            is_starred,
            read_later,
            progress_observed_at,
            cursor,
            ..
        } => {
            type RawDocStateRow = (
                i64,
                i64,
                Option<i64>,
                Option<i64>,
                Option<String>,
                i64,
                String,
                i64,
                String,
                i64,
                String,
                i64,
                String,
                Option<i64>,
                Option<i64>,
                Option<i64>,
                i64,
                String,
                Option<f64>,
            );
            let current: Option<RawDocStateRow> = tx
                .query_row(
                    "SELECT is_read, is_starred, read_later_at, progress_observed_at, cursor_json,
                            read_hlc, COALESCE(read_event_id, ''),
                            starred_hlc, COALESCE(starred_event_id, ''),
                            later_hlc, COALESCE(later_event_id, ''),
                            cursor_hlc, COALESCE(cursor_event_id, ''),
                            text_obs, media_obs, media_position_ms,
                            COALESCE(media_hlc, 0), COALESCE(media_event_id, ''),
                            media_scroll_ratio
                     FROM document_states WHERE document_id = ?1",
                    [document_id],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                            r.get(8)?,
                            r.get(9)?,
                            r.get(10)?,
                            r.get(11)?,
                            r.get(12)?,
                            r.get(13)?,
                            r.get(14)?,
                            r.get(15)?,
                            r.get(16)?,
                            r.get(17)?,
                            r.get(18)?,
                        ))
                    },
                )
                .optional()?;

            let (
                cur_read,
                cur_star,
                cur_later,
                cur_obs,
                cur_cursor_json,
                cur_read_hlc,
                cur_read_eid,
                cur_star_hlc,
                cur_star_eid,
                cur_later_hlc,
                cur_later_eid,
                cur_cursor_hlc,
                cur_cursor_eid,
                cur_text_obs,
                cur_media_obs,
                cur_media_pos,
                cur_media_hlc,
                cur_media_eid,
                cur_media_ratio,
            ) = current.unwrap_or((
                0,
                0,
                None,
                None,
                None,
                0,
                String::new(),
                0,
                String::new(),
                0,
                String::new(),
                0,
                String::new(),
                None,
                None,
                None,
                0,
                String::new(),
                None,
            ));

            let (next_read, next_read_hlc, next_read_eid) = match is_read {
                Some(val) if hlc_wins(ts, eid, cur_read_hlc, &cur_read_eid) => {
                    (i64::from(*val), ts, eid.to_string())
                }
                _ => (cur_read, cur_read_hlc, cur_read_eid),
            };
            let (next_star, next_star_hlc, next_star_eid) = match is_starred {
                Some(val) if hlc_wins(ts, eid, cur_star_hlc, &cur_star_eid) => {
                    (i64::from(*val), ts, eid.to_string())
                }
                _ => (cur_star, cur_star_hlc, cur_star_eid),
            };
            let (next_later, next_later_hlc, next_later_eid) = match read_later {
                Some(true) if hlc_wins(ts, eid, cur_later_hlc, &cur_later_eid) => {
                    (Some(ts), ts, eid.to_string())
                }
                Some(false) if hlc_wins(ts, eid, cur_later_hlc, &cur_later_eid) => {
                    (None, ts, eid.to_string())
                }
                _ => (cur_later, cur_later_hlc, cur_later_eid),
            };

            // Gate 2 M4 & Medium 1: state-independent commutative LWW product `(L_text × L_media)`.
            // Classification (`is_media_only`) depends ONLY on the incoming event payload and never
            // on stored DB state, guaranteeing identical convergence across all arrival orders.
            let prev_parsed_cursor: Option<ReadingCursor> = cur_cursor_json
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok());
            let eff_cur_text_obs = if cur_text_obs.is_some() {
                cur_text_obs
            } else if cur_media_obs.is_none() {
                cur_obs
            } else {
                None
            };
            let mut next_text_obs = eff_cur_text_obs;
            let mut next_cursor_hlc = cur_cursor_hlc;
            let mut next_cursor_eid = cur_cursor_eid;
            let mut next_media_obs = cur_media_obs;
            let mut next_media_pos: Option<u64> =
                cur_media_pos.map(|v| v.max(0) as u64).or_else(|| {
                    prev_parsed_cursor
                        .as_ref()
                        .and_then(|c| c.media_position_ms)
                });
            let mut next_media_hlc = cur_media_hlc;
            let mut next_media_eid = cur_media_eid;
            let mut next_media_ratio = cur_media_ratio;
            let mut next_text_cursor = if eff_cur_text_obs.is_some() {
                prev_parsed_cursor
            } else {
                None
            };

            if let (Some(incoming_obs), Some(incoming_cursor)) = (progress_observed_at, cursor) {
                let clamped_obs = (*incoming_obs).min(ts.saturating_add(MAX_HLC_FUTURE_DRIFT_MS));
                let is_media_only = incoming_cursor.media_position_ms.is_some()
                    && incoming_cursor.chapter_index == 0
                    && incoming_cursor.block_index == 0
                    && incoming_cursor.sentence_index == 0;

                if let Some(pos) = incoming_cursor.media_position_ms {
                    let media_wins = match next_media_obs {
                        None => true,
                        Some(prev) => {
                            clamped_obs > prev
                                || (clamped_obs == prev
                                    && hlc_wins(ts, eid, next_media_hlc, &next_media_eid))
                        }
                    };
                    if media_wins {
                        next_media_obs = Some(clamped_obs);
                        next_media_pos = Some(pos);
                        next_media_ratio = Some(incoming_cursor.scroll_ratio);
                        next_media_hlc = ts;
                        next_media_eid = eid.to_string();
                    }
                }

                if !is_media_only {
                    let text_wins = match next_text_obs {
                        None => true,
                        Some(prev) => {
                            clamped_obs > prev
                                || (clamped_obs == prev
                                    && hlc_wins(ts, eid, next_cursor_hlc, &next_cursor_eid))
                        }
                    };
                    if text_wins {
                        next_text_obs = Some(clamped_obs);
                        next_text_cursor = Some(incoming_cursor.clone());
                        next_cursor_hlc = ts;
                        next_cursor_eid = eid.to_string();
                    }
                }
            }

            let synthesized_cursor = if let Some(mut c) = next_text_cursor {
                c.media_position_ms = next_media_pos;
                Some(c)
            } else {
                next_media_pos.map(|pos| ReadingCursor {
                    chapter_index: 0,
                    block_index: 0,
                    sentence_index: 0,
                    scroll_ratio: next_media_ratio.unwrap_or(0.0),
                    media_position_ms: Some(pos),
                    revision_id: None,
                })
            };

            let next_obs = match (next_text_obs, next_media_obs) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => cur_obs,
            };
            let next_cursor_json = match synthesized_cursor {
                Some(ref c) => Some(serde_json::to_string(c)?),
                None => cur_cursor_json,
            };

            tx.execute(
                "INSERT INTO document_states
                    (document_id, is_read, is_starred, read_later_at, progress_observed_at, cursor_json,
                     read_hlc, read_event_id, starred_hlc, starred_event_id,
                     later_hlc, later_event_id, cursor_hlc, cursor_event_id,
                     text_obs, media_obs, media_position_ms, media_hlc, media_event_id, media_scroll_ratio)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)
                 ON CONFLICT(document_id) DO UPDATE SET
                    is_read = excluded.is_read,
                    is_starred = excluded.is_starred,
                    read_later_at = excluded.read_later_at,
                    progress_observed_at = excluded.progress_observed_at,
                    cursor_json = excluded.cursor_json,
                    read_hlc = excluded.read_hlc,
                    read_event_id = excluded.read_event_id,
                    starred_hlc = excluded.starred_hlc,
                    starred_event_id = excluded.starred_event_id,
                    later_hlc = excluded.later_hlc,
                    later_event_id = excluded.later_event_id,
                    cursor_hlc = excluded.cursor_hlc,
                    cursor_event_id = excluded.cursor_event_id,
                    text_obs = excluded.text_obs,
                    media_obs = excluded.media_obs,
                    media_position_ms = excluded.media_position_ms,
                    media_hlc = excluded.media_hlc,
                    media_event_id = excluded.media_event_id,
                    media_scroll_ratio = excluded.media_scroll_ratio",
                params![
                    document_id,
                    next_read,
                    next_star,
                    next_later,
                    next_obs,
                    next_cursor_json,
                    next_read_hlc,
                    next_read_eid,
                    next_star_hlc,
                    next_star_eid,
                    next_later_hlc,
                    next_later_eid,
                    next_cursor_hlc,
                    next_cursor_eid,
                    next_text_obs,
                    next_media_obs,
                    next_media_pos.map(|v| v.min(i64::MAX as u64) as i64),
                    next_media_hlc,
                    next_media_eid,
                    next_media_ratio,
                ],
            )?;
        }
        DomainCommand::SetDocumentViewMode {
            document_id,
            view_mode_override,
            ..
        } => {
            let doc_id = document_id.trim();
            if doc_id.is_empty() {
                return Ok(());
            }
            let vm_str = view_mode_override.map(|v| v.as_str().to_string());
            tx.execute(
                "INSERT INTO document_view_overrides
                    (document_id, view_mode, updated_hlc, updated_event_id)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(document_id) DO UPDATE SET
                    view_mode = excluded.view_mode,
                    updated_hlc = excluded.updated_hlc,
                    updated_event_id = excluded.updated_event_id
                 WHERE excluded.updated_hlc > document_view_overrides.updated_hlc
                    OR (excluded.updated_hlc = document_view_overrides.updated_hlc
                        AND excluded.updated_event_id >= document_view_overrides.updated_event_id)",
                params![doc_id, vm_str, ts, eid],
            )?;
        }
        DomainCommand::UpsertFilterRule {
            id,
            name,
            enabled,
            priority,
            scope,
            match_mode,
            conditions,
            actions,
        } => {
            let rule_id = id.trim();
            if rule_id.is_empty() {
                return Ok(());
            }
            if is_tombstoned_after(tx, "filter_rule", rule_id, ts, eid)? {
                return Ok(());
            }
            clear_tombstone_if_older_or_equal(tx, "filter_rule", rule_id, ts, eid)?;
            let (val_state, invalid_reason) =
                validate_stored_filter_rule_nonfatal(name, scope, conditions, actions);
            let payload_json = serde_json::to_string(&StoredFilterRulePayload {
                scope: scope.clone(),
                match_mode: *match_mode,
                conditions: conditions.clone(),
                actions: actions.clone(),
            })?;
            let clean_name: String = name.trim().chars().take(128).collect();
            let effective_name = if clean_name.is_empty() {
                rule_id
            } else {
                clean_name.as_str()
            };
            tx.execute(
                "INSERT INTO filter_rules
                    (id, name, enabled, priority, rule_json, validation_state, invalid_reason,
                     created_at, updated_at, updated_event_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9)
                 ON CONFLICT(id) DO UPDATE SET
                    created_at = MIN(filter_rules.created_at, excluded.created_at),
                    name = CASE
                        WHEN excluded.updated_at > filter_rules.updated_at
                          OR (excluded.updated_at = filter_rules.updated_at AND excluded.updated_event_id >= filter_rules.updated_event_id)
                        THEN excluded.name ELSE filter_rules.name END,
                    enabled = CASE
                        WHEN excluded.updated_at > filter_rules.updated_at
                          OR (excluded.updated_at = filter_rules.updated_at AND excluded.updated_event_id >= filter_rules.updated_event_id)
                        THEN excluded.enabled ELSE filter_rules.enabled END,
                    priority = CASE
                        WHEN excluded.updated_at > filter_rules.updated_at
                          OR (excluded.updated_at = filter_rules.updated_at AND excluded.updated_event_id >= filter_rules.updated_event_id)
                        THEN excluded.priority ELSE filter_rules.priority END,
                    rule_json = CASE
                        WHEN excluded.updated_at > filter_rules.updated_at
                          OR (excluded.updated_at = filter_rules.updated_at AND excluded.updated_event_id >= filter_rules.updated_event_id)
                        THEN excluded.rule_json ELSE filter_rules.rule_json END,
                    validation_state = CASE
                        WHEN excluded.updated_at > filter_rules.updated_at
                          OR (excluded.updated_at = filter_rules.updated_at AND excluded.updated_event_id >= filter_rules.updated_event_id)
                        THEN excluded.validation_state ELSE filter_rules.validation_state END,
                    invalid_reason = CASE
                        WHEN excluded.updated_at > filter_rules.updated_at
                          OR (excluded.updated_at = filter_rules.updated_at AND excluded.updated_event_id >= filter_rules.updated_event_id)
                        THEN excluded.invalid_reason ELSE filter_rules.invalid_reason END,
                    updated_event_id = CASE
                        WHEN excluded.updated_at > filter_rules.updated_at
                          OR (excluded.updated_at = filter_rules.updated_at AND excluded.updated_event_id >= filter_rules.updated_event_id)
                        THEN excluded.updated_event_id ELSE filter_rules.updated_event_id END,
                    updated_at = CASE
                        WHEN excluded.updated_at > filter_rules.updated_at
                          OR (excluded.updated_at = filter_rules.updated_at AND excluded.updated_event_id >= filter_rules.updated_event_id)
                        THEN excluded.updated_at ELSE filter_rules.updated_at END",
                params![
                    rule_id,
                    effective_name,
                    i64::from(*enabled),
                    priority,
                    payload_json,
                    val_state.as_str(),
                    invalid_reason,
                    ts,
                    eid
                ],
            )?;
        }
        DomainCommand::DeleteFilterRule { id } => {
            let rule_id = id.trim();
            if rule_id.is_empty() {
                return Ok(());
            }
            record_tombstone(tx, "filter_rule", rule_id, ts, eid)?;
            tx.execute(
                "DELETE FROM filter_rules
                 WHERE id = ?1
                   AND (updated_at < ?2 OR (updated_at = ?2 AND updated_event_id <= ?3))",
                params![rule_id, ts, eid],
            )?;
        }
        DomainCommand::PromoteToLibrary { document_id } => {
            let doc_id = document_id.trim();
            if doc_id.is_empty() {
                return Ok(());
            }
            tx.execute(
                "INSERT INTO document_library_promotions (document_id, promoted_hlc, promoted_event_id)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(document_id) DO UPDATE SET
                    promoted_hlc = excluded.promoted_hlc,
                    promoted_event_id = excluded.promoted_event_id
                 WHERE excluded.promoted_hlc > document_library_promotions.promoted_hlc
                    OR (excluded.promoted_hlc = document_library_promotions.promoted_hlc
                        AND excluded.promoted_event_id >= document_library_promotions.promoted_event_id)",
                params![doc_id, ts, eid],
            )?;
            tx.execute(
                "UPDATE documents SET kind = 'library_item' WHERE id = ?1",
                [doc_id],
            )?;
        }
        DomainCommand::SaveAnnotation {
            id,
            document_id,
            chapter_index,
            start_block,
            start_sentence,
            end_block,
            end_sentence,
            quote_text,
            note_text,
            color,
            revision_id,
        } => {
            if is_tombstoned_after(tx, "annotation", id, ts, eid)? {
                return Ok(());
            }
            clear_tombstone_if_older_or_equal(tx, "annotation", id, ts, eid)?;

            let clean_origin_rev = revision_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            tx.execute(
                "INSERT INTO annotations
                    (id, document_id, chapter_index,
                     start_block, start_sentence, end_block, end_sentence,
                     quote_text, note_text, color,
                     revision_id, origin_revision_id,
                     origin_start_block, origin_start_sentence, origin_end_block, origin_end_sentence,
                     created_at, updated_at, updated_event_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, ?4, ?5, ?6, ?7, ?12, ?12, ?13)
                 ON CONFLICT(id) DO UPDATE SET
                    created_at = MIN(annotations.created_at, excluded.created_at),
                    document_id = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.document_id ELSE annotations.document_id END,
                    chapter_index = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.chapter_index ELSE annotations.chapter_index END,
                    start_block = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.start_block ELSE annotations.start_block END,
                    start_sentence = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.start_sentence ELSE annotations.start_sentence END,
                    end_block = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.end_block ELSE annotations.end_block END,
                    end_sentence = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.end_sentence ELSE annotations.end_sentence END,
                    revision_id = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.revision_id ELSE annotations.revision_id END,
                    origin_revision_id = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.origin_revision_id ELSE annotations.origin_revision_id END,
                    origin_start_block = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.origin_start_block ELSE annotations.origin_start_block END,
                    origin_start_sentence = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.origin_start_sentence ELSE annotations.origin_start_sentence END,
                    origin_end_block = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.origin_end_block ELSE annotations.origin_end_block END,
                    origin_end_sentence = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.origin_end_sentence ELSE annotations.origin_end_sentence END,
                    quote_text = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.quote_text ELSE annotations.quote_text END,
                    note_text = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.note_text ELSE annotations.note_text END,
                    color = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.color ELSE annotations.color END,
                    updated_event_id = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.updated_event_id ELSE annotations.updated_event_id END,
                    updated_at = CASE
                        WHEN excluded.updated_at > annotations.updated_at
                          OR (excluded.updated_at = annotations.updated_at AND excluded.updated_event_id >= annotations.updated_event_id)
                        THEN excluded.updated_at ELSE annotations.updated_at END",
                params![
                    id,
                    document_id,
                    chapter_index,
                    start_block,
                    start_sentence,
                    end_block,
                    end_sentence,
                    quote_text,
                    note_text,
                    color,
                    clean_origin_rev,
                    ts,
                    eid
                ],
            )?;
            let (win_doc_id, win_ch_idx): (String, u32) = tx.query_row(
                "SELECT document_id, chapter_index FROM annotations WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            reproject_document_chapter_annotations(tx, &win_doc_id, win_ch_idx)?;
        }
        DomainCommand::DeleteAnnotation { id } => {
            record_tombstone(tx, "annotation", id, ts, eid)?;
            tx.execute(
                "DELETE FROM annotations
                 WHERE id = ?1
                   AND (updated_at < ?2 OR (updated_at = ?2 AND updated_event_id <= ?3))",
                params![id, ts, eid],
            )?;
        }
        DomainCommand::ImportLibraryDocument {
            document_id,
            source_id,
            format,
            title,
            author,
            summary,
            published_at,
            blob_sha256,
            blob_mime,
            blob_bytes,
            total_chapters,
            linear_chapters,
            toc,
            language,
            isbn,
            publisher,
            revision_id,
        } => {
            let doc_id = document_id.trim();
            let rev_id = revision_id.trim();
            let clean_title = title.trim();
            if doc_id.is_empty()
                || rev_id.is_empty()
                || clean_title.is_empty()
                || *total_chapters == 0
                || *total_chapters > 10_000
                || *linear_chapters == 0
                || *linear_chapters > *total_chapters
            {
                return Ok(());
            }
            if is_tombstoned_after(tx, "library_document", doc_id, ts, eid)? {
                return Ok(());
            }
            clear_tombstone_if_older_or_equal(tx, "library_document", doc_id, ts, eid)?;

            let clean_blob_sha = blob_sha256
                .as_deref()
                .map(str::trim)
                .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
                .map(|s| s.to_ascii_lowercase());
            let toc_json = serde_json::to_string(toc).unwrap_or_else(|_| "[]".to_string());
            let simhash_i64 = compute_document_simhash(clean_title, summary) as i64;
            let feed_hash = crate::feed::compute_feed_content_hash_v2(
                clean_title,
                None,
                "",
                summary,
                &[],
                None,
            );

            tx.execute(
                "INSERT INTO documents
                    (id, source_id, kind, canonical_url, title, author, summary, content_html, plain_text,
                     feed_content_hash, has_extracted_content, ingest_hlc, ingest_event_id,
                     published_at, published_at_estimated, attachments_json, thread_parent_id, simhash, created_at)
                 VALUES (?1, ?2, 'library_item', NULL, ?3, ?4, ?5, '', ?5, ?6, 1, ?7, ?8, ?9, 0, '[]', NULL, ?10, ?7)
                 ON CONFLICT(id) DO UPDATE SET
                    created_at = MIN(documents.created_at, excluded.created_at),
                    kind = 'library_item',
                    has_extracted_content = 1,
                    source_id = CASE
                        WHEN excluded.ingest_hlc > COALESCE(documents.ingest_hlc, 0)
                          OR (excluded.ingest_hlc = COALESCE(documents.ingest_hlc, 0) AND excluded.ingest_event_id >= COALESCE(documents.ingest_event_id, ''))
                        THEN COALESCE(excluded.source_id, documents.source_id)
                        ELSE COALESCE(documents.source_id, excluded.source_id) END,
                    title = CASE
                        WHEN excluded.ingest_hlc > COALESCE(documents.ingest_hlc, 0)
                          OR (excluded.ingest_hlc = COALESCE(documents.ingest_hlc, 0) AND excluded.ingest_event_id >= COALESCE(documents.ingest_event_id, ''))
                        THEN excluded.title ELSE documents.title END,
                    author = CASE
                        WHEN excluded.ingest_hlc > COALESCE(documents.ingest_hlc, 0)
                          OR (excluded.ingest_hlc = COALESCE(documents.ingest_hlc, 0) AND excluded.ingest_event_id >= COALESCE(documents.ingest_event_id, ''))
                        THEN excluded.author ELSE documents.author END,
                    summary = CASE
                        WHEN excluded.ingest_hlc > COALESCE(documents.ingest_hlc, 0)
                          OR (excluded.ingest_hlc = COALESCE(documents.ingest_hlc, 0) AND excluded.ingest_event_id >= COALESCE(documents.ingest_event_id, ''))
                        THEN excluded.summary ELSE documents.summary END,
                    published_at = CASE
                        WHEN excluded.ingest_hlc > COALESCE(documents.ingest_hlc, 0)
                          OR (excluded.ingest_hlc = COALESCE(documents.ingest_hlc, 0) AND excluded.ingest_event_id >= COALESCE(documents.ingest_event_id, ''))
                        THEN excluded.published_at ELSE documents.published_at END,
                    ingest_event_id = CASE
                        WHEN excluded.ingest_hlc > COALESCE(documents.ingest_hlc, 0)
                          OR (excluded.ingest_hlc = COALESCE(documents.ingest_hlc, 0) AND excluded.ingest_event_id >= COALESCE(documents.ingest_event_id, ''))
                        THEN excluded.ingest_event_id ELSE documents.ingest_event_id END,
                    ingest_hlc = CASE
                        WHEN excluded.ingest_hlc > COALESCE(documents.ingest_hlc, 0)
                          OR (excluded.ingest_hlc = COALESCE(documents.ingest_hlc, 0) AND excluded.ingest_event_id >= COALESCE(documents.ingest_event_id, ''))
                        THEN excluded.ingest_hlc ELSE documents.ingest_hlc END",
                params![
                    doc_id,
                    source_id,
                    clean_title,
                    author,
                    summary,
                    feed_hash,
                    ts,
                    eid,
                    published_at,
                    simhash_i64,
                ],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO document_states (document_id, is_read, is_starred)
                 VALUES (?1, 0, 0)",
                [doc_id],
            )?;

            tx.execute(
                "INSERT INTO library_document_meta
                    (document_id, format, blob_sha256, blob_mime, blob_bytes,
                     total_chapters, linear_chapters, toc_json, language, isbn, publisher,
                     revision_id, updated_hlc, updated_event_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                 ON CONFLICT(document_id) DO UPDATE SET
                    format = excluded.format,
                    blob_sha256 = excluded.blob_sha256,
                    blob_mime = excluded.blob_mime,
                    blob_bytes = excluded.blob_bytes,
                    total_chapters = excluded.total_chapters,
                    linear_chapters = excluded.linear_chapters,
                    toc_json = excluded.toc_json,
                    language = excluded.language,
                    isbn = excluded.isbn,
                    publisher = excluded.publisher,
                    revision_id = excluded.revision_id,
                    updated_hlc = excluded.updated_hlc,
                    updated_event_id = excluded.updated_event_id
                 WHERE excluded.updated_hlc > library_document_meta.updated_hlc
                    OR (excluded.updated_hlc = library_document_meta.updated_hlc
                        AND excluded.updated_event_id >= library_document_meta.updated_event_id)",
                params![
                    doc_id,
                    format.as_str(),
                    clean_blob_sha,
                    blob_mime,
                    blob_bytes.map(|b| b.min(i64::MAX as u64) as i64),
                    total_chapters,
                    linear_chapters,
                    toc_json,
                    language,
                    isbn,
                    publisher,
                    rev_id,
                    ts,
                    eid,
                ],
            )?;

            let winning_meta: Option<(String, u32)> = tx
                .query_row(
                    "SELECT revision_id, total_chapters FROM library_document_meta WHERE document_id = ?1",
                    [doc_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((win_rev, win_total)) = winning_meta {
                tx.execute(
                    "DELETE FROM document_chapters
                     WHERE document_id = ?1 AND (revision_id != ?2 OR chapter_index >= ?3)",
                    params![doc_id, win_rev, win_total],
                )?;
                tx.execute(
                    "DELETE FROM document_coordinates
                     WHERE document_id = ?1
                       AND (chapter_index >= ?2
                            OR chapter_index NOT IN (
                                SELECT chapter_index
                                FROM document_chapters
                                WHERE document_id = ?1 AND revision_id = ?3
                            ))",
                    params![doc_id, win_total, win_rev],
                )?;

                let buffered_chapters: Vec<u32> = {
                    let mut stmt = tx.prepare(
                        "SELECT DISTINCT chapter_index
                         FROM document_chapter_parts
                         WHERE document_id = ?1 AND revision_id = ?2 AND chapter_index < ?3
                         ORDER BY chapter_index ASC",
                    )?;
                    let rows = stmt
                        .query_map(params![doc_id, win_rev, win_total], |r| r.get::<_, u32>(0))?;
                    rows.collect::<Result<Vec<_>, _>>()?
                };
                for ch_idx in buffered_chapters {
                    try_materialize_library_chapter(tx, doc_id, &win_rev, ch_idx, false)?;
                }

                let annotated_chapters: Vec<u32> = {
                    let mut stmt = tx.prepare(
                        "SELECT DISTINCT chapter_index
                         FROM annotations
                         WHERE document_id = ?1
                         ORDER BY chapter_index ASC",
                    )?;
                    let rows = stmt.query_map([doc_id], |r| r.get::<_, u32>(0))?;
                    rows.collect::<Result<Vec<_>, _>>()?
                };
                for ch_idx in annotated_chapters {
                    reproject_document_chapter_annotations(tx, doc_id, ch_idx)?;
                }

                refresh_library_document_fts_if_ready(tx, doc_id, true)?;
            }
        }
        DomainCommand::AttachLibraryChapter {
            document_id,
            revision_id,
            chapter_index,
            part_index,
            total_parts,
            title,
            content_html_part,
            plain_text_part,
            is_nonlinear,
            source_href,
            chapter_key,
            expected_chapter_sha256,
            expected_char_count,
        } => {
            let doc_id = document_id.trim();
            let rev_id = revision_id.trim();
            if doc_id.is_empty()
                || rev_id.is_empty()
                || *chapter_index >= 10_000
                || *total_parts == 0
                || *total_parts > 1_024
                || *part_index >= *total_parts
            {
                return Ok(());
            }

            tx.execute(
                "INSERT INTO document_chapter_parts
                    (document_id, revision_id, chapter_index, part_index, total_parts,
                     title, content_html_part, plain_text_part, is_nonlinear, source_href,
                     chapter_key, expected_chapter_sha256, expected_char_count,
                     updated_hlc, updated_event_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                 ON CONFLICT(document_id, revision_id, chapter_index, part_index) DO UPDATE SET
                    total_parts = excluded.total_parts,
                    title = excluded.title,
                    content_html_part = excluded.content_html_part,
                    plain_text_part = excluded.plain_text_part,
                    is_nonlinear = excluded.is_nonlinear,
                    source_href = excluded.source_href,
                    chapter_key = excluded.chapter_key,
                    expected_chapter_sha256 = excluded.expected_chapter_sha256,
                    expected_char_count = excluded.expected_char_count,
                    updated_hlc = excluded.updated_hlc,
                    updated_event_id = excluded.updated_event_id
                 WHERE excluded.updated_hlc > document_chapter_parts.updated_hlc
                    OR (excluded.updated_hlc = document_chapter_parts.updated_hlc
                        AND excluded.updated_event_id >= document_chapter_parts.updated_event_id)",
                params![
                    doc_id,
                    rev_id,
                    chapter_index,
                    part_index,
                    total_parts,
                    title,
                    content_html_part,
                    plain_text_part,
                    i64::from(*is_nonlinear),
                    source_href,
                    chapter_key,
                    expected_chapter_sha256,
                    expected_char_count,
                    ts,
                    eid,
                ],
            )?;

            try_materialize_library_chapter(tx, doc_id, rev_id, *chapter_index, true)?;
        }
        DomainCommand::UpsertVocabCard {
            id,
            word,
            normalized_lemma,
            phonetic,
            definition,
            translation,
            document_id,
            chapter_index,
            block_index,
            sentence_index,
            context_sentence,
            source_title,
            fsrs,
        } => {
            let card_id = id.trim();
            let clean_word = word.trim();
            if card_id.is_empty()
                || clean_word.is_empty()
                || !fsrs.stability.is_finite()
                || !fsrs.difficulty.is_finite()
                || !fsrs.elapsed_days.is_finite()
                || !fsrs.scheduled_days.is_finite()
            {
                return Ok(());
            }
            if is_tombstoned_after(tx, "vocab_card", card_id, ts, eid)? {
                return Ok(());
            }
            clear_tombstone_if_older_or_equal(tx, "vocab_card", card_id, ts, eid)?;

            let clean_lemma = if normalized_lemma.trim().is_empty() {
                clean_word.to_ascii_lowercase()
            } else {
                normalized_lemma.trim().to_ascii_lowercase()
            };

            tx.execute(
                "INSERT INTO vocab_cards
                    (id, word, normalized_lemma, phonetic, definition, translation,
                     document_id, chapter_index, block_index, sentence_index, context_sentence, source_title,
                     stability, difficulty, elapsed_days, scheduled_days, reps, lapses, card_state, due_at, last_reviewed_at,
                     created_at, meta_hlc, meta_event_id, fsrs_hlc, fsrs_event_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                         ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21,
                         ?22, ?22, ?23, ?22, ?23)
                 ON CONFLICT(id) DO UPDATE SET
                    created_at = MIN(vocab_cards.created_at, excluded.created_at),
                    word = CASE
                        WHEN excluded.meta_hlc > vocab_cards.meta_hlc
                          OR (excluded.meta_hlc = vocab_cards.meta_hlc AND excluded.meta_event_id >= vocab_cards.meta_event_id)
                        THEN excluded.word ELSE vocab_cards.word END,
                    normalized_lemma = CASE
                        WHEN excluded.meta_hlc > vocab_cards.meta_hlc
                          OR (excluded.meta_hlc = vocab_cards.meta_hlc AND excluded.meta_event_id >= vocab_cards.meta_event_id)
                        THEN excluded.normalized_lemma ELSE vocab_cards.normalized_lemma END,
                    phonetic = CASE
                        WHEN excluded.meta_hlc > vocab_cards.meta_hlc
                          OR (excluded.meta_hlc = vocab_cards.meta_hlc AND excluded.meta_event_id >= vocab_cards.meta_event_id)
                        THEN excluded.phonetic ELSE vocab_cards.phonetic END,
                    definition = CASE
                        WHEN excluded.meta_hlc > vocab_cards.meta_hlc
                          OR (excluded.meta_hlc = vocab_cards.meta_hlc AND excluded.meta_event_id >= vocab_cards.meta_event_id)
                        THEN excluded.definition ELSE vocab_cards.definition END,
                    translation = CASE
                        WHEN excluded.meta_hlc > vocab_cards.meta_hlc
                          OR (excluded.meta_hlc = vocab_cards.meta_hlc AND excluded.meta_event_id >= vocab_cards.meta_event_id)
                        THEN excluded.translation ELSE vocab_cards.translation END,
                    document_id = CASE
                        WHEN excluded.meta_hlc > vocab_cards.meta_hlc
                          OR (excluded.meta_hlc = vocab_cards.meta_hlc AND excluded.meta_event_id >= vocab_cards.meta_event_id)
                        THEN excluded.document_id ELSE vocab_cards.document_id END,
                    chapter_index = CASE
                        WHEN excluded.meta_hlc > vocab_cards.meta_hlc
                          OR (excluded.meta_hlc = vocab_cards.meta_hlc AND excluded.meta_event_id >= vocab_cards.meta_event_id)
                        THEN excluded.chapter_index ELSE vocab_cards.chapter_index END,
                    block_index = CASE
                        WHEN excluded.meta_hlc > vocab_cards.meta_hlc
                          OR (excluded.meta_hlc = vocab_cards.meta_hlc AND excluded.meta_event_id >= vocab_cards.meta_event_id)
                        THEN excluded.block_index ELSE vocab_cards.block_index END,
                    sentence_index = CASE
                        WHEN excluded.meta_hlc > vocab_cards.meta_hlc
                          OR (excluded.meta_hlc = vocab_cards.meta_hlc AND excluded.meta_event_id >= vocab_cards.meta_event_id)
                        THEN excluded.sentence_index ELSE vocab_cards.sentence_index END,
                    context_sentence = CASE
                        WHEN excluded.meta_hlc > vocab_cards.meta_hlc
                          OR (excluded.meta_hlc = vocab_cards.meta_hlc AND excluded.meta_event_id >= vocab_cards.meta_event_id)
                        THEN excluded.context_sentence ELSE vocab_cards.context_sentence END,
                    source_title = CASE
                        WHEN excluded.meta_hlc > vocab_cards.meta_hlc
                          OR (excluded.meta_hlc = vocab_cards.meta_hlc AND excluded.meta_event_id >= vocab_cards.meta_event_id)
                        THEN excluded.source_title ELSE vocab_cards.source_title END,
                    meta_event_id = CASE
                        WHEN excluded.meta_hlc > vocab_cards.meta_hlc
                          OR (excluded.meta_hlc = vocab_cards.meta_hlc AND excluded.meta_event_id >= vocab_cards.meta_event_id)
                        THEN excluded.meta_event_id ELSE vocab_cards.meta_event_id END,
                    meta_hlc = CASE
                        WHEN excluded.meta_hlc > vocab_cards.meta_hlc
                          OR (excluded.meta_hlc = vocab_cards.meta_hlc AND excluded.meta_event_id >= vocab_cards.meta_event_id)
                        THEN excluded.meta_hlc ELSE vocab_cards.meta_hlc END,
                    stability = CASE
                        WHEN excluded.fsrs_hlc > vocab_cards.fsrs_hlc
                          OR (excluded.fsrs_hlc = vocab_cards.fsrs_hlc AND excluded.fsrs_event_id >= vocab_cards.fsrs_event_id)
                        THEN excluded.stability ELSE vocab_cards.stability END,
                    difficulty = CASE
                        WHEN excluded.fsrs_hlc > vocab_cards.fsrs_hlc
                          OR (excluded.fsrs_hlc = vocab_cards.fsrs_hlc AND excluded.fsrs_event_id >= vocab_cards.fsrs_event_id)
                        THEN excluded.difficulty ELSE vocab_cards.difficulty END,
                    elapsed_days = CASE
                        WHEN excluded.fsrs_hlc > vocab_cards.fsrs_hlc
                          OR (excluded.fsrs_hlc = vocab_cards.fsrs_hlc AND excluded.fsrs_event_id >= vocab_cards.fsrs_event_id)
                        THEN excluded.elapsed_days ELSE vocab_cards.elapsed_days END,
                    scheduled_days = CASE
                        WHEN excluded.fsrs_hlc > vocab_cards.fsrs_hlc
                          OR (excluded.fsrs_hlc = vocab_cards.fsrs_hlc AND excluded.fsrs_event_id >= vocab_cards.fsrs_event_id)
                        THEN excluded.scheduled_days ELSE vocab_cards.scheduled_days END,
                    reps = CASE
                        WHEN excluded.fsrs_hlc > vocab_cards.fsrs_hlc
                          OR (excluded.fsrs_hlc = vocab_cards.fsrs_hlc AND excluded.fsrs_event_id >= vocab_cards.fsrs_event_id)
                        THEN excluded.reps ELSE vocab_cards.reps END,
                    lapses = CASE
                        WHEN excluded.fsrs_hlc > vocab_cards.fsrs_hlc
                          OR (excluded.fsrs_hlc = vocab_cards.fsrs_hlc AND excluded.fsrs_event_id >= vocab_cards.fsrs_event_id)
                        THEN excluded.lapses ELSE vocab_cards.lapses END,
                    card_state = CASE
                        WHEN excluded.fsrs_hlc > vocab_cards.fsrs_hlc
                          OR (excluded.fsrs_hlc = vocab_cards.fsrs_hlc AND excluded.fsrs_event_id >= vocab_cards.fsrs_event_id)
                        THEN excluded.card_state ELSE vocab_cards.card_state END,
                    due_at = CASE
                        WHEN excluded.fsrs_hlc > vocab_cards.fsrs_hlc
                          OR (excluded.fsrs_hlc = vocab_cards.fsrs_hlc AND excluded.fsrs_event_id >= vocab_cards.fsrs_event_id)
                        THEN excluded.due_at ELSE vocab_cards.due_at END,
                    last_reviewed_at = CASE
                        WHEN excluded.fsrs_hlc > vocab_cards.fsrs_hlc
                          OR (excluded.fsrs_hlc = vocab_cards.fsrs_hlc AND excluded.fsrs_event_id >= vocab_cards.fsrs_event_id)
                        THEN excluded.last_reviewed_at ELSE vocab_cards.last_reviewed_at END,
                    fsrs_event_id = CASE
                        WHEN excluded.fsrs_hlc > vocab_cards.fsrs_hlc
                          OR (excluded.fsrs_hlc = vocab_cards.fsrs_hlc AND excluded.fsrs_event_id >= vocab_cards.fsrs_event_id)
                        THEN excluded.fsrs_event_id ELSE vocab_cards.fsrs_event_id END,
                    fsrs_hlc = CASE
                        WHEN excluded.fsrs_hlc > vocab_cards.fsrs_hlc
                          OR (excluded.fsrs_hlc = vocab_cards.fsrs_hlc AND excluded.fsrs_event_id >= vocab_cards.fsrs_event_id)
                        THEN excluded.fsrs_hlc ELSE vocab_cards.fsrs_hlc END",
                params![
                    card_id,
                    clean_word,
                    clean_lemma,
                    phonetic,
                    definition,
                    translation,
                    document_id,
                    chapter_index,
                    block_index,
                    sentence_index,
                    context_sentence,
                    source_title,
                    fsrs.stability,
                    fsrs.difficulty,
                    fsrs.elapsed_days,
                    fsrs.scheduled_days,
                    fsrs.reps,
                    fsrs.lapses,
                    fsrs.state.as_str(),
                    fsrs.due_at,
                    fsrs.last_reviewed_at,
                    ts,
                    eid,
                ],
            )?;

            // Out-of-order convergence: if a newer `RecordVocabReview` arrived BEFORE `UpsertVocabCard`,
            // promote the card's FSRS memory snapshot to that winning review deterministically!
            sync_card_fsrs_with_winning_review(tx, card_id)?;
        }
        DomainCommand::DeleteVocabCard { id } => {
            let card_id = id.trim();
            if card_id.is_empty() {
                return Ok(());
            }
            record_tombstone(tx, "vocab_card", card_id, ts, eid)?;
            tx.execute(
                "DELETE FROM vocab_cards
                 WHERE id = ?1
                   AND (meta_hlc < ?2 OR (meta_hlc = ?2 AND meta_event_id <= ?3))
                   AND (fsrs_hlc < ?2 OR (fsrs_hlc = ?2 AND fsrs_event_id <= ?3))",
                params![card_id, ts, eid],
            )?;
            tx.execute(
                "DELETE FROM vocab_reviews
                 WHERE card_id = ?1
                   AND (event_hlc < ?2 OR (event_hlc == ?2 AND event_id <= ?3))",
                params![card_id, ts, eid],
            )?;
        }
        DomainCommand::RecordVocabReview {
            review_id,
            card_id,
            rating,
            reviewed_at,
            next_fsrs,
        } => {
            let rev_id = review_id.trim();
            let cid = card_id.trim();
            if rev_id.is_empty()
                || cid.is_empty()
                || !next_fsrs.stability.is_finite()
                || !next_fsrs.difficulty.is_finite()
                || !next_fsrs.elapsed_days.is_finite()
                || !next_fsrs.scheduled_days.is_finite()
            {
                return Ok(());
            }
            if is_tombstoned_after(tx, "vocab_card", cid, ts, eid)? {
                return Ok(());
            }

            tx.execute(
                "INSERT OR IGNORE INTO vocab_reviews
                    (id, card_id, rating, reviewed_at, scheduled_days, elapsed_days,
                     reps, lapses, card_state, next_due_at, stability, difficulty,
                     event_hlc, event_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    rev_id,
                    cid,
                    rating.as_str(),
                    reviewed_at,
                    next_fsrs.scheduled_days,
                    next_fsrs.elapsed_days,
                    next_fsrs.reps,
                    next_fsrs.lapses,
                    next_fsrs.state.as_str(),
                    next_fsrs.due_at,
                    next_fsrs.stability,
                    next_fsrs.difficulty,
                    ts,
                    eid,
                ],
            )?;

            sync_card_fsrs_with_winning_review(tx, cid)?;
        }
        DomainCommand::UpsertKnowledgeEntity {
            id,
            entity_kind,
            canonical_name,
            name_norm,
            aliases,
            description,
        } => {
            let ent_id = id.trim();
            let clean_name = canonical_name.trim();
            if ent_id.is_empty()
                || clean_name.is_empty()
                || name_norm.trim().is_empty()
                || ent_id != deterministic_knowledge_entity_id(*entity_kind, name_norm)
            {
                return Ok(());
            }
            if is_tombstoned_after(tx, "knowledge_entity", ent_id, ts, eid)? {
                return Ok(());
            }
            clear_tombstone_if_older_or_equal(tx, "knowledge_entity", ent_id, ts, eid)?;

            let mut incoming_aliases: BTreeSet<String> = aliases
                .iter()
                .map(|a| a.trim())
                .filter(|a| !a.is_empty())
                .map(ToString::to_string)
                .collect();
            let clean_desc = description.trim();

            type ExistingEntityRow = (
                String,
                String,
                String,
                String,
                String,
                i64,
                String,
                i64,
                String,
            );
            let existing: Option<ExistingEntityRow> = tx
                .query_row(
                    "SELECT entity_kind, canonical_name, name_norm, aliases_json, description,
                            updated_hlc, COALESCE(updated_event_id, ''),
                            COALESCE(user_hlc, 0), COALESCE(user_event_id, '')
                     FROM knowledge_entities WHERE id = ?1",
                    [ent_id],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                            r.get(8)?,
                        ))
                    },
                )
                .optional()?;

            match existing {
                None => {
                    let alias_vec: Vec<String> = incoming_aliases.into_iter().collect();
                    let aliases_json = serde_json::to_string(&alias_vec)?;
                    let (u_hlc, u_eid) = if ev.actor == EventActor::Agent {
                        (0, "")
                    } else {
                        (ts, eid)
                    };
                    tx.execute(
                        "INSERT INTO knowledge_entities
                            (id, entity_kind, canonical_name, name_norm, aliases_json, description,
                             updated_hlc, updated_event_id, user_hlc, user_event_id)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                        params![
                            ent_id,
                            entity_kind.as_str(),
                            clean_name,
                            name_norm,
                            aliases_json,
                            clean_desc,
                            ts,
                            eid,
                            u_hlc,
                            u_eid,
                        ],
                    )?;
                }
                Some((
                    _,
                    cur_name,
                    _,
                    cur_aliases_json,
                    cur_desc,
                    cur_hlc,
                    cur_eid,
                    cur_user_hlc,
                    cur_user_eid,
                )) => {
                    if ev.actor == EventActor::Agent {
                        // Note H: Agent upserts merge aliases (sorted & deduplicated) and ONLY set
                        // description when the existing description is empty (never clobbering user curation).
                        let cur_aliases: Vec<String> =
                            serde_json::from_str(&cur_aliases_json).unwrap_or_default();
                        for a in cur_aliases {
                            let t = a.trim();
                            if !t.is_empty() {
                                incoming_aliases.insert(t.to_string());
                            }
                        }
                        let merged_aliases: Vec<String> = incoming_aliases.into_iter().collect();
                        let aliases_json = serde_json::to_string(&merged_aliases)?;
                        let next_desc = if cur_desc.trim().is_empty() && !clean_desc.is_empty() {
                            clean_desc
                        } else {
                            cur_desc.as_str()
                        };
                        let next_name = if cur_name.trim().is_empty() {
                            clean_name
                        } else {
                            cur_name.as_str()
                        };
                        let (next_hlc, next_eid) = if hlc_wins(ts, eid, cur_hlc, &cur_eid) {
                            (ts, eid)
                        } else {
                            (cur_hlc, cur_eid.as_str())
                        };
                        tx.execute(
                            "UPDATE knowledge_entities
                             SET canonical_name = ?2,
                                 aliases_json = ?3,
                                 description = ?4,
                                 updated_hlc = ?5,
                                 updated_event_id = ?6
                             WHERE id = ?1",
                            params![
                                ent_id,
                                next_name,
                                aliases_json,
                                next_desc,
                                next_hlc,
                                next_eid,
                            ],
                        )?;
                    } else if hlc_wins(ts, eid, cur_user_hlc, &cur_user_eid) {
                        // If a newer Agent event already landed out-of-order, preserve its merged aliases
                        // while applying the user's curated canonical_name and description.
                        let user_beats_all = hlc_wins(ts, eid, cur_hlc, &cur_eid);
                        if !user_beats_all {
                            let cur_aliases: Vec<String> =
                                serde_json::from_str(&cur_aliases_json).unwrap_or_default();
                            for a in cur_aliases {
                                let t = a.trim();
                                if !t.is_empty() {
                                    incoming_aliases.insert(t.to_string());
                                }
                            }
                        }
                        let alias_vec: Vec<String> = incoming_aliases.into_iter().collect();
                        let aliases_json = serde_json::to_string(&alias_vec)?;
                        let (next_hlc, next_eid) = if user_beats_all {
                            (ts, eid)
                        } else {
                            (cur_hlc, cur_eid.as_str())
                        };
                        tx.execute(
                            "UPDATE knowledge_entities
                             SET entity_kind = ?2,
                                 canonical_name = ?3,
                                 name_norm = ?4,
                                 aliases_json = ?5,
                                 description = ?6,
                                 updated_hlc = ?7,
                                 updated_event_id = ?8,
                                 user_hlc = ?9,
                                 user_event_id = ?10
                             WHERE id = ?1",
                            params![
                                ent_id,
                                entity_kind.as_str(),
                                clean_name,
                                name_norm,
                                aliases_json,
                                clean_desc,
                                next_hlc,
                                next_eid,
                                ts,
                                eid,
                            ],
                        )?;
                    }
                }
            }
        }
        DomainCommand::DeleteKnowledgeEntity { id } => {
            let ent_id = id.trim();
            if ent_id.is_empty() {
                return Ok(());
            }
            record_tombstone(tx, "knowledge_entity", ent_id, ts, eid)?;
            tx.execute(
                "DELETE FROM knowledge_entities
                 WHERE id = ?1
                   AND (updated_hlc < ?2 OR (updated_hlc = ?2 AND updated_event_id <= ?3))",
                params![ent_id, ts, eid],
            )?;
        }
        DomainCommand::UpsertKnowledgeEdge {
            id,
            relation,
            from_entity_id,
            to_entity_id,
            strength_milli,
            evidence,
        } => {
            let edge_id = id.trim();
            if edge_id.is_empty()
                || from_entity_id.trim().is_empty()
                || to_entity_id.trim().is_empty()
                || from_entity_id == to_entity_id
                || *strength_milli > 1_000
            {
                return Ok(());
            }
            let (cf, ct) = canonical_edge_endpoints(*relation, from_entity_id, to_entity_id);
            if edge_id != deterministic_knowledge_edge_id(*relation, cf, ct) {
                return Ok(());
            }
            let triple_key = canonical_edge_triple_key(*relation, cf, ct);
            if is_tombstoned_after(tx, "knowledge_edge", &triple_key, ts, eid)? {
                return Ok(());
            }
            clear_tombstone_if_older_or_equal(tx, "knowledge_edge", &triple_key, ts, eid)?;

            let mut sorted_evidence = evidence.clone();
            sorted_evidence.sort();
            sorted_evidence.dedup();

            let existing: Option<(u32, String, i64, String)> = tx
                .query_row(
                    "SELECT strength_milli, evidence_json, updated_hlc, COALESCE(updated_event_id, '')
                     FROM knowledge_edges WHERE triple_key = ?1",
                    [&triple_key],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;

            match existing {
                None => {
                    let ev_json = serde_json::to_string(&sorted_evidence)?;
                    tx.execute(
                        "INSERT INTO knowledge_edges
                            (id, triple_key, relation, from_entity_id, to_entity_id,
                             strength_milli, evidence_json, updated_hlc, updated_event_id)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        params![
                            edge_id,
                            triple_key,
                            relation.as_str(),
                            cf,
                            ct,
                            strength_milli,
                            ev_json,
                            ts,
                            eid,
                        ],
                    )?;
                }
                Some((cur_strength, cur_ev_json, cur_hlc, cur_eid)) => {
                    if ev.actor == EventActor::Agent {
                        let mut merged_ev: Vec<CitationAnchor> =
                            serde_json::from_str(&cur_ev_json).unwrap_or_default();
                        merged_ev.extend(sorted_evidence);
                        merged_ev.sort();
                        merged_ev.dedup();
                        let ev_json = serde_json::to_string(&merged_ev)?;
                        let next_strength = if cur_strength == 0 {
                            *strength_milli
                        } else {
                            cur_strength
                        };
                        let (next_hlc, next_eid) = if hlc_wins(ts, eid, cur_hlc, &cur_eid) {
                            (ts, eid)
                        } else {
                            (cur_hlc, cur_eid.as_str())
                        };
                        tx.execute(
                            "UPDATE knowledge_edges
                             SET strength_milli = ?2,
                                 evidence_json = ?3,
                                 updated_hlc = ?4,
                                 updated_event_id = ?5
                             WHERE triple_key = ?1",
                            params![triple_key, next_strength, ev_json, next_hlc, next_eid],
                        )?;
                    } else if hlc_wins(ts, eid, cur_hlc, &cur_eid) {
                        let ev_json = serde_json::to_string(&sorted_evidence)?;
                        tx.execute(
                            "UPDATE knowledge_edges
                             SET id = ?2,
                                 relation = ?3,
                                 from_entity_id = ?4,
                                 to_entity_id = ?5,
                                 strength_milli = ?6,
                                 evidence_json = ?7,
                                 updated_hlc = ?8,
                                 updated_event_id = ?9
                             WHERE triple_key = ?1",
                            params![
                                triple_key,
                                edge_id,
                                relation.as_str(),
                                cf,
                                ct,
                                strength_milli,
                                ev_json,
                                ts,
                                eid,
                            ],
                        )?;
                    }
                }
            }
        }
        DomainCommand::DeleteKnowledgeEdge {
            id,
            relation,
            from_entity_id,
            to_entity_id,
        } => {
            let edge_id = id.trim();
            if edge_id.is_empty()
                || from_entity_id.trim().is_empty()
                || to_entity_id.trim().is_empty()
            {
                return Ok(());
            }
            let (cf, ct) = canonical_edge_endpoints(*relation, from_entity_id, to_entity_id);
            let triple_key = canonical_edge_triple_key(*relation, cf, ct);
            record_tombstone(tx, "knowledge_edge", &triple_key, ts, eid)?;
            tx.execute(
                "DELETE FROM knowledge_edges
                 WHERE (triple_key = ?1 OR id = ?2)
                   AND (updated_hlc < ?3 OR (updated_hlc = ?3 AND updated_event_id <= ?4))",
                params![triple_key, edge_id, ts, eid],
            )?;
        }
        DomainCommand::SaveSynthesisNote {
            id,
            title,
            note_kind,
            markdown,
            entity_ids,
            anchors,
            provenance,
        } => {
            let note_id = id.trim();
            let clean_title = title.trim();
            if note_id.is_empty() || clean_title.is_empty() {
                return Ok(());
            }
            if is_tombstoned_after(tx, "synthesis_note", note_id, ts, eid)? {
                return Ok(());
            }
            clear_tombstone_if_older_or_equal(tx, "synthesis_note", note_id, ts, eid)?;

            let existing: Option<(i64, String)> = tx
                .query_row(
                    "SELECT updated_hlc, COALESCE(updated_event_id, '')
                     FROM synthesis_notes WHERE id = ?1",
                    [note_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((cur_hlc, cur_eid)) = existing {
                if !hlc_wins(ts, eid, cur_hlc, &cur_eid) {
                    return Ok(());
                }
            }

            let entity_id_set: BTreeSet<String> = entity_ids
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();
            let entity_ids_vec: Vec<String> = entity_id_set.into_iter().collect();
            let entity_ids_json = serde_json::to_string(&entity_ids_vec)?;
            let provenance_json = provenance.as_ref().map(serde_json::to_string).transpose()?;

            tx.execute(
                "INSERT INTO synthesis_notes
                    (id, title, note_kind, markdown, entity_ids_json, provenance_json,
                     updated_hlc, updated_event_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(id) DO UPDATE SET
                    title = excluded.title,
                    note_kind = excluded.note_kind,
                    markdown = excluded.markdown,
                    entity_ids_json = excluded.entity_ids_json,
                    provenance_json = excluded.provenance_json,
                    updated_hlc = excluded.updated_hlc,
                    updated_event_id = excluded.updated_event_id",
                params![
                    note_id,
                    clean_title,
                    note_kind.as_str(),
                    markdown,
                    entity_ids_json,
                    provenance_json,
                    ts,
                    eid,
                ],
            )?;

            tx.execute(
                "DELETE FROM synthesis_note_anchors WHERE note_id = ?1",
                [note_id],
            )?;
            let mut sorted_anchors = anchors.clone();
            sorted_anchors.sort();
            sorted_anchors.dedup();
            for (ordinal, anchor) in sorted_anchors.iter().enumerate() {
                tx.execute(
                    "INSERT INTO synthesis_note_anchors
                        (note_id, ordinal, document_id, revision_id, chapter_index, block_index,
                         sentence_index, char_start, char_end, quote_sha256, quote_prefix)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        note_id,
                        ordinal as i64,
                        anchor.document_id,
                        anchor.revision_id,
                        anchor.chapter_index,
                        anchor.block_index,
                        anchor.sentence_index,
                        anchor.char_start,
                        anchor.char_end,
                        anchor.quote_sha256,
                        anchor.quote_prefix,
                    ],
                )?;
            }
        }
        DomainCommand::DeleteSynthesisNote { id } => {
            let note_id = id.trim();
            if note_id.is_empty() {
                return Ok(());
            }
            record_tombstone(tx, "synthesis_note", note_id, ts, eid)?;
            let deleted = tx.execute(
                "DELETE FROM synthesis_notes
                 WHERE id = ?1
                   AND (updated_hlc < ?2 OR (updated_hlc = ?2 AND updated_event_id <= ?3))",
                params![note_id, ts, eid],
            )?;
            if deleted > 0 {
                tx.execute(
                    "DELETE FROM synthesis_note_anchors WHERE note_id = ?1",
                    [note_id],
                )?;
            }
        }
        DomainCommand::Unknown => {}
    }
    Ok(())
}

/// Purely functional, order-independent re-projection of all annotations on
/// `(document_id, chapter_index)` from their immutable LWW `(origin_*, quote_text)` fields
/// against the currently materialized chapter text & coordinates.
///
/// When `library_document_meta` exists for `document_id`, chapter 0 NEVER falls back to
/// `documents.plain_text` (preventing unmaterialized multi-chapter books from matching `summary`).
/// Whenever a chapter is unmaterialized, truncated past `total_chapters`, or `quote_text` is not
/// found, the projected `(start_block, ..., revision_id)` resets to `(origin_start_block, ..., origin_revision_id)`.
fn reproject_document_chapter_annotations(
    tx: &Transaction<'_>,
    document_id: &str,
    chapter_index: u32,
) -> LumiResult<()> {
    let lib_meta: Option<(String, u32)> = tx
        .query_row(
            "SELECT revision_id, total_chapters
             FROM library_document_meta
             WHERE document_id = ?1",
            [document_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let active_target: Option<(String, DocumentCoordinates, Option<String>)> = match lib_meta {
        Some((win_rev, win_total)) => {
            if chapter_index >= win_total {
                None
            } else {
                let ch_plain: Option<String> = tx
                    .query_row(
                        "SELECT plain_text
                         FROM document_chapters
                         WHERE document_id = ?1 AND chapter_index = ?2 AND revision_id = ?3",
                        params![document_id, chapter_index, win_rev],
                        |r| r.get(0),
                    )
                    .optional()?;
                match ch_plain {
                    Some(pt) => {
                        let coords = read_coords_on_conn(tx, document_id, chapter_index)?
                            .unwrap_or_else(|| build_coordinates(chapter_index, &pt));
                        Some((pt, coords, Some(win_rev)))
                    }
                    None => None,
                }
            }
        }
        None => {
            let ch_row: Option<(String, String)> = tx
                .query_row(
                    "SELECT plain_text, revision_id
                     FROM document_chapters
                     WHERE document_id = ?1 AND chapter_index = ?2",
                    params![document_id, chapter_index],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((pt, rev)) = ch_row {
                let coords = read_coords_on_conn(tx, document_id, chapter_index)?
                    .unwrap_or_else(|| build_coordinates(chapter_index, &pt));
                Some((pt, coords, Some(rev)))
            } else if chapter_index == 0 {
                let doc_plain: Option<String> = tx
                    .query_row(
                        "SELECT plain_text FROM documents WHERE id = ?1",
                        [document_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                match (doc_plain, read_coords_on_conn(tx, document_id, 0)?) {
                    (Some(pt), Some(coords)) => Some((pt, coords, None)),
                    _ => None,
                }
            } else {
                None
            }
        }
    };

    type AnnOriginRow = (String, String, Option<String>, u32, u32, u32, u32);
    let existing_anns: Vec<AnnOriginRow> = {
        let mut stmt = tx.prepare(
            "SELECT id, quote_text, origin_revision_id,
                    COALESCE(origin_start_block, start_block),
                    COALESCE(origin_start_sentence, start_sentence),
                    COALESCE(origin_end_block, end_block),
                    COALESCE(origin_end_sentence, end_sentence)
             FROM annotations
             WHERE document_id = ?1 AND chapter_index = ?2
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![document_id, chapter_index], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, u32>(3)?,
                r.get::<_, u32>(4)?,
                r.get::<_, u32>(5)?,
                r.get::<_, u32>(6)?,
            ))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    for (ann_id, quote, origin_rev, origin_sb, origin_ss, origin_eb, origin_es) in existing_anns {
        let (proj_sb, proj_ss, proj_eb, proj_es, proj_rev) =
            if let Some((ref plain, ref coords, ref active_rev)) = active_target {
                if let Some((sb, ss, eb, es, _, _)) =
                    reanchor_quote_nearest_exclusive(plain, coords, &quote, origin_sb, origin_ss)
                {
                    let next_rev = active_rev.clone().or_else(|| origin_rev.clone());
                    (sb, ss, eb, es, next_rev)
                } else {
                    (origin_sb, origin_ss, origin_eb, origin_es, origin_rev)
                }
            } else {
                (origin_sb, origin_ss, origin_eb, origin_es, origin_rev)
            };

        tx.execute(
            "UPDATE annotations
             SET start_block = ?2,
                 start_sentence = ?3,
                 end_block = ?4,
                 end_sentence = ?5,
                 revision_id = ?6
             WHERE id = ?1",
            params![ann_id, proj_sb, proj_ss, proj_eb, proj_es, proj_rev],
        )?;
    }

    Ok(())
}

fn update_coordinates_and_reanchor_annotations(
    tx: &Transaction<'_>,
    document_id: &str,
    title: &str,
    summary: &str,
    plain_text: &str,
) -> LumiResult<()> {
    let has_library_meta: bool = tx
        .query_row(
            "SELECT 1 FROM library_document_meta WHERE document_id = ?1 LIMIT 1",
            [document_id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .is_some();

    if has_library_meta {
        reproject_document_chapter_annotations(tx, document_id, 0)?;
        return Ok(());
    }

    let coords = build_coordinates(0, plain_text);
    tx.execute(
        "INSERT INTO document_coordinates (document_id, chapter_index, block_offsets_json, sentence_offsets_json)
         VALUES (?1, 0, ?2, ?3)
         ON CONFLICT(document_id, chapter_index) DO UPDATE SET
            block_offsets_json = excluded.block_offsets_json,
            sentence_offsets_json = excluded.sentence_offsets_json",
        params![
            document_id,
            serde_json::to_string(&coords.block_offsets)?,
            serde_json::to_string(&coords.sentence_offsets)?
        ],
    )?;

    reproject_document_chapter_annotations(tx, document_id, 0)?;

    tx.execute(
        "DELETE FROM documents_fts WHERE document_id = ?1",
        [document_id],
    )?;
    tx.execute(
        "INSERT INTO documents_fts (document_id, title, summary, plain_text)
         VALUES (?1, ?2, ?3, ?4)",
        params![document_id, title, summary, plain_text],
    )?;
    Ok(())
}

fn read_coords_on_conn(
    conn: &Connection,
    document_id: &str,
    chapter_index: u32,
) -> LumiResult<Option<DocumentCoordinates>> {
    conn.query_row(
        "SELECT block_offsets_json, sentence_offsets_json
         FROM document_coordinates
         WHERE document_id = ?1 AND chapter_index = ?2",
        params![document_id, chapter_index],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    )
    .optional()?
    .map(|(b_json, s_json)| -> LumiResult<DocumentCoordinates> {
        Ok(DocumentCoordinates {
            chapter_index,
            block_offsets: serde_json::from_str(&b_json)?,
            sentence_offsets: serde_json::from_str(&s_json)?,
        })
    })
    .transpose()
}

fn parse_library_meta_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<LibraryDocumentMeta> {
    let fmt_raw: String = r.get(1)?;
    let blob_bytes_i64: Option<i64> = r.get(4)?;
    let toc_raw: String = r.get(7)?;
    let toc: Vec<TocEntry> = serde_json::from_str(&toc_raw).unwrap_or_default();
    Ok(LibraryDocumentMeta {
        document_id: r.get(0)?,
        format: LibraryFormat::parse(&fmt_raw),
        blob_sha256: r.get(2)?,
        blob_mime: r.get(3)?,
        blob_bytes: blob_bytes_i64.map(|b| b.max(0) as u64),
        total_chapters: r.get(5)?,
        linear_chapters: r.get(6)?,
        toc,
        language: r.get(8)?,
        isbn: r.get(9)?,
        publisher: r.get(10)?,
        revision_id: r.get(11)?,
        updated_at: r.get(12)?,
    })
}

fn read_library_meta_for_doc_on_conn(
    conn: &Connection,
    document_id: &str,
) -> LumiResult<Option<LibraryDocumentMeta>> {
    conn.query_row(
        "SELECT document_id, format, blob_sha256, blob_mime, blob_bytes,
                total_chapters, linear_chapters, toc_json, language, isbn, publisher,
                revision_id, updated_hlc
         FROM library_document_meta
         WHERE document_id = ?1",
        [document_id],
        parse_library_meta_row,
    )
    .optional()
    .map_err(Into::into)
}

fn read_all_library_metas_on_conn(conn: &Connection) -> LumiResult<Vec<LibraryDocumentMeta>> {
    let mut stmt = conn.prepare(
        "SELECT document_id, format, blob_sha256, blob_mime, blob_bytes,
                total_chapters, linear_chapters, toc_json, language, isbn, publisher,
                revision_id, updated_hlc
         FROM library_document_meta
         ORDER BY updated_hlc DESC, document_id ASC",
    )?;
    let rows = stmt.query_map([], parse_library_meta_row)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

fn read_all_library_metas_map_on_conn(
    conn: &Connection,
) -> LumiResult<HashMap<String, LibraryDocumentMeta>> {
    let list = read_all_library_metas_on_conn(conn)?;
    Ok(list
        .into_iter()
        .map(|m| (m.document_id.clone(), m))
        .collect())
}

fn read_chapter_summaries_for_doc_on_conn(
    conn: &Connection,
    document_id: &str,
) -> LumiResult<Vec<DocumentChapterSummary>> {
    let mut stmt = conn.prepare(
        "SELECT chapter_index, title, is_nonlinear, char_count, block_count, sentence_count, content_sha256
         FROM document_chapters
         WHERE document_id = ?1
         ORDER BY chapter_index ASC",
    )?;
    let rows = stmt.query_map([document_id], |r| {
        Ok(DocumentChapterSummary {
            chapter_index: r.get(0)?,
            title: r.get(1)?,
            is_nonlinear: r.get::<_, i64>(2)? != 0,
            char_count: r.get(3)?,
            block_count: r.get(4)?,
            sentence_count: r.get(5)?,
            content_sha256: r.get(6)?,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

fn read_all_chapter_summaries_map_on_conn(
    conn: &Connection,
) -> LumiResult<HashMap<String, Vec<DocumentChapterSummary>>> {
    let mut stmt = conn.prepare(
        "SELECT document_id, chapter_index, title, is_nonlinear, char_count, block_count, sentence_count, content_sha256
         FROM document_chapters
         ORDER BY document_id ASC, chapter_index ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            DocumentChapterSummary {
                chapter_index: r.get(1)?,
                title: r.get(2)?,
                is_nonlinear: r.get::<_, i64>(3)? != 0,
                char_count: r.get(4)?,
                block_count: r.get(5)?,
                sentence_count: r.get(6)?,
                content_sha256: r.get(7)?,
            },
        ))
    })?;
    let mut map: HashMap<String, Vec<DocumentChapterSummary>> = HashMap::new();
    for row in rows {
        let (doc_id, summary) = row?;
        map.entry(doc_id).or_default().push(summary);
    }
    Ok(map)
}

fn read_vocab_cards_on_conn(conn: &Connection) -> LumiResult<Vec<VocabCard>> {
    let mut stmt = conn.prepare(
        "SELECT id, word, normalized_lemma, phonetic, definition, translation,
                document_id, chapter_index, block_index, sentence_index, context_sentence, source_title,
                stability, difficulty, elapsed_days, scheduled_days, reps, lapses, card_state, due_at, last_reviewed_at,
                created_at, MAX(meta_hlc, fsrs_hlc)
         FROM vocab_cards
         ORDER BY due_at ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        let state_str: String = r.get(18)?;
        Ok(VocabCard {
            id: r.get(0)?,
            word: r.get(1)?,
            normalized_lemma: r.get(2)?,
            phonetic: r.get(3)?,
            definition: r.get(4)?,
            translation: r.get(5)?,
            document_id: r.get(6)?,
            chapter_index: r.get(7)?,
            block_index: r.get(8)?,
            sentence_index: r.get(9)?,
            context_sentence: r.get(10)?,
            source_title: r.get(11)?,
            fsrs: FsrsMemoryState {
                stability: r.get(12)?,
                difficulty: r.get(13)?,
                elapsed_days: r.get(14)?,
                scheduled_days: r.get(15)?,
                reps: r.get(16)?,
                lapses: r.get(17)?,
                state: VocabCardState::parse(&state_str),
                due_at: r.get(19)?,
                last_reviewed_at: r.get(20)?,
            },
            created_at: r.get(21)?,
            updated_at: r.get(22)?,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

pub(crate) fn read_knowledge_entities_on_conn(
    conn: &Connection,
) -> LumiResult<Vec<KnowledgeEntity>> {
    let mut stmt = conn.prepare(
        "SELECT id, entity_kind, canonical_name, name_norm, aliases_json, description, updated_hlc
         FROM knowledge_entities
         ORDER BY entity_kind ASC, name_norm ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        let kind_str: String = r.get(1)?;
        let aliases_raw: String = r.get(4)?;
        let aliases: Vec<String> = serde_json::from_str(&aliases_raw).unwrap_or_default();
        Ok(KnowledgeEntity {
            id: r.get(0)?,
            entity_kind: KnowledgeEntityKind::parse(&kind_str),
            canonical_name: r.get(2)?,
            name_norm: r.get(3)?,
            aliases,
            description: r.get(5)?,
            updated_hlc: r.get(6)?,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

pub(crate) fn read_knowledge_edges_on_conn(conn: &Connection) -> LumiResult<Vec<KnowledgeEdge>> {
    let mut stmt = conn.prepare(
        "SELECT id, relation, from_entity_id, to_entity_id, strength_milli, evidence_json, updated_hlc
         FROM knowledge_edges
         WHERE from_entity_id IN (SELECT id FROM knowledge_entities)
           AND to_entity_id IN (SELECT id FROM knowledge_entities)
         ORDER BY relation ASC, from_entity_id ASC, to_entity_id ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        let rel_str: String = r.get(1)?;
        let ev_raw: String = r.get(5)?;
        let evidence: Vec<CitationAnchor> = serde_json::from_str(&ev_raw).unwrap_or_default();
        Ok(KnowledgeEdge {
            id: r.get(0)?,
            relation: KnowledgeRelation::parse(&rel_str),
            from_entity_id: r.get(2)?,
            to_entity_id: r.get(3)?,
            strength_milli: r.get(4)?,
            evidence,
            updated_hlc: r.get(6)?,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

pub(crate) fn read_synthesis_notes_on_conn(conn: &Connection) -> LumiResult<Vec<SynthesisNote>> {
    let mut anchors_by_note: HashMap<String, Vec<CitationAnchor>> = HashMap::new();
    {
        let mut a_stmt = conn.prepare(
            "SELECT note_id, document_id, revision_id, chapter_index, block_index, sentence_index,
                    char_start, char_end, quote_sha256, quote_prefix
             FROM synthesis_note_anchors
             ORDER BY note_id ASC, ordinal ASC",
        )?;
        let a_rows = a_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                CitationAnchor {
                    document_id: r.get(1)?,
                    revision_id: r.get(2)?,
                    chapter_index: r.get(3)?,
                    block_index: r.get(4)?,
                    sentence_index: r.get(5)?,
                    char_start: r.get(6)?,
                    char_end: r.get(7)?,
                    quote_sha256: r.get(8)?,
                    quote_prefix: r.get(9)?,
                },
            ))
        })?;
        for row in a_rows {
            let (note_id, anchor) = row?;
            anchors_by_note.entry(note_id).or_default().push(anchor);
        }
    }

    let mut stmt = conn.prepare(
        "SELECT id, title, note_kind, markdown, entity_ids_json, provenance_json, updated_hlc
         FROM synthesis_notes
         ORDER BY updated_hlc DESC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        let id: String = r.get(0)?;
        let kind_str: String = r.get(2)?;
        let eids_raw: String = r.get(4)?;
        let entity_ids: Vec<String> = serde_json::from_str(&eids_raw).unwrap_or_default();
        let prov_raw: Option<String> = r.get(5)?;
        let provenance: Option<AgentProvenance> =
            prov_raw.and_then(|raw| serde_json::from_str(&raw).ok());
        Ok((
            id,
            r.get::<_, String>(1)?,
            SynthesisNoteKind::parse(&kind_str),
            r.get::<_, String>(3)?,
            entity_ids,
            provenance,
            r.get::<_, i64>(6)?,
        ))
    })?;
    let mut notes = Vec::new();
    for row in rows {
        let (id, title, note_kind, markdown, entity_ids, provenance, updated_hlc) = row?;
        let anchors = anchors_by_note.remove(&id).unwrap_or_default();
        notes.push(SynthesisNote {
            id,
            title,
            note_kind,
            markdown,
            entity_ids,
            anchors,
            provenance,
            updated_hlc,
        });
    }
    Ok(notes)
}

fn sync_card_fsrs_with_winning_review(tx: &Transaction<'_>, card_id: &str) -> LumiResult<()> {
    let cur_card: Option<(i64, String)> = tx
        .query_row(
            "SELECT fsrs_hlc, COALESCE(fsrs_event_id, '') FROM vocab_cards WHERE id = ?1",
            [card_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((cur_fsrs_hlc, cur_fsrs_eid)) = cur_card else {
        return Ok(());
    };

    type WinningRevRow = (f64, f64, f64, f64, u32, u32, String, i64, i64, i64, String);
    let best_rev: Option<WinningRevRow> = tx
        .query_row(
            "SELECT stability, difficulty, elapsed_days, scheduled_days, reps, lapses,
                    card_state, next_due_at, reviewed_at, event_hlc, COALESCE(event_id, '')
             FROM vocab_reviews
             WHERE card_id = ?1
             ORDER BY event_hlc DESC, event_id DESC
             LIMIT 1",
            [card_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                ))
            },
        )
        .optional()?;

    if let Some((
        stab,
        diff,
        elapsed,
        sched,
        reps,
        lapses,
        state_str,
        due_at,
        reviewed_at,
        rev_hlc,
        rev_eid,
    )) = best_rev
    {
        if hlc_wins(rev_hlc, &rev_eid, cur_fsrs_hlc, &cur_fsrs_eid) {
            tx.execute(
                "UPDATE vocab_cards
                 SET stability = ?2,
                     difficulty = ?3,
                     elapsed_days = ?4,
                     scheduled_days = ?5,
                     reps = ?6,
                     lapses = ?7,
                     card_state = ?8,
                     due_at = ?9,
                     last_reviewed_at = ?10,
                     fsrs_hlc = ?11,
                     fsrs_event_id = ?12
                 WHERE id = ?1",
                params![
                    card_id,
                    stab,
                    diff,
                    elapsed,
                    sched,
                    reps,
                    lapses,
                    state_str,
                    due_at,
                    reviewed_at,
                    rev_hlc,
                    rev_eid,
                ],
            )?;
        }
    }
    Ok(())
}

fn try_materialize_library_chapter(
    tx: &Transaction<'_>,
    document_id: &str,
    revision_id: &str,
    chapter_index: u32,
    refresh_fts: bool,
) -> LumiResult<()> {
    // Gate 1 H1 & H2: Materialize ONLY when both `documents` row AND `library_document_meta` row exist
    // and `meta.revision_id == revision_id` with `chapter_index < meta.total_chapters`.
    let doc_exists: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM documents WHERE id = ?1",
            [document_id],
            |r| r.get(0),
        )
        .optional()?;
    if doc_exists.is_none() {
        return Ok(());
    }

    let meta_row: Option<(String, u32)> = tx
        .query_row(
            "SELECT revision_id, total_chapters FROM library_document_meta WHERE document_id = ?1",
            [document_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((active_rev, total_chapters)) = meta_row else {
        return Ok(());
    };
    if active_rev != revision_id || chapter_index >= total_chapters {
        return Ok(());
    }

    struct RawChapterPart {
        part_index: u32,
        total_parts: u32,
        title: String,
        html: String,
        plain: String,
        is_nonlinear: bool,
        source_href: Option<String>,
        chapter_key: Option<String>,
        expected_sha256: Option<String>,
        expected_chars: Option<u32>,
        updated_hlc: i64,
        updated_eid: String,
    }

    let parts: Vec<RawChapterPart> = {
        let mut stmt = tx.prepare(
            "SELECT part_index, total_parts, title, content_html_part, plain_text_part,
                    is_nonlinear, source_href, chapter_key, expected_chapter_sha256,
                    expected_char_count, updated_hlc, COALESCE(updated_event_id, '')
             FROM document_chapter_parts
             WHERE document_id = ?1 AND revision_id = ?2 AND chapter_index = ?3
             ORDER BY part_index ASC",
        )?;
        let rows = stmt.query_map(params![document_id, revision_id, chapter_index], |r| {
            Ok(RawChapterPart {
                part_index: r.get(0)?,
                total_parts: r.get(1)?,
                title: r.get(2)?,
                html: r.get(3)?,
                plain: r.get(4)?,
                is_nonlinear: r.get::<_, i64>(5)? != 0,
                source_href: r.get(6)?,
                chapter_key: r.get(7)?,
                expected_sha256: r.get(8)?,
                expected_chars: r.get(9)?,
                updated_hlc: r.get(10)?,
                updated_eid: r.get(11)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let Some(first) = parts.first() else {
        return Ok(());
    };
    let expected_total = first.total_parts as usize;
    if expected_total == 0 || parts.len() != expected_total {
        return Ok(());
    }
    for (idx, part) in parts.iter().enumerate() {
        if part.part_index as usize != idx || part.total_parts as usize != expected_total {
            return Ok(());
        }
    }

    // Gate 1 H3: Parts are exact UTF-8 char-boundary slices of the normalized canonical string,
    // joined strictly with `""` (never inserting extra `\n\n` or re-normalizing).
    let mut full_html = String::with_capacity(parts.iter().map(|p| p.html.len()).sum());
    let mut full_plain = String::with_capacity(parts.iter().map(|p| p.plain.len()).sum());
    let mut max_hlc = first.updated_hlc;
    let mut max_eid = first.updated_eid.as_str();
    for part in &parts {
        full_html.push_str(&part.html);
        full_plain.push_str(&part.plain);
        if hlc_wins(part.updated_hlc, &part.updated_eid, max_hlc, max_eid) {
            max_hlc = part.updated_hlc;
            max_eid = part.updated_eid.as_str();
        }
    }

    let actual_sha = chapter_content_sha256(&full_plain);
    let char_count = full_plain.chars().count() as u32;
    if let Some(ref exp_sha) = first.expected_sha256 {
        if !exp_sha.trim().is_empty() && !exp_sha.eq_ignore_ascii_case(&actual_sha) {
            return Ok(());
        }
    }
    if let Some(exp_chars) = first.expected_chars {
        if exp_chars != char_count {
            return Ok(());
        }
    }

    let coords = build_coordinates(chapter_index, &full_plain);
    let block_count = coords.block_offsets.len() as u32;
    let sentence_count = coords.sentence_offsets.len() as u32;
    let max_eid_owned = max_eid.to_string();

    tx.execute(
        "INSERT INTO document_chapters
            (document_id, chapter_index, revision_id, title, content_html, plain_text,
             content_sha256, is_nonlinear, source_href, chapter_key,
             char_count, block_count, sentence_count, updated_hlc, updated_event_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
         ON CONFLICT(document_id, chapter_index) DO UPDATE SET
            revision_id = excluded.revision_id,
            title = excluded.title,
            content_html = excluded.content_html,
            plain_text = excluded.plain_text,
            content_sha256 = excluded.content_sha256,
            is_nonlinear = excluded.is_nonlinear,
            source_href = excluded.source_href,
            chapter_key = excluded.chapter_key,
            char_count = excluded.char_count,
            block_count = excluded.block_count,
            sentence_count = excluded.sentence_count,
            updated_hlc = excluded.updated_hlc,
            updated_event_id = excluded.updated_event_id",
        params![
            document_id,
            chapter_index,
            revision_id,
            first.title,
            full_html,
            full_plain,
            actual_sha,
            i64::from(first.is_nonlinear),
            first.source_href,
            first.chapter_key,
            char_count,
            block_count,
            sentence_count,
            max_hlc,
            max_eid_owned,
        ],
    )?;

    tx.execute(
        "INSERT INTO document_coordinates (document_id, chapter_index, block_offsets_json, sentence_offsets_json)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(document_id, chapter_index) DO UPDATE SET
            block_offsets_json = excluded.block_offsets_json,
            sentence_offsets_json = excluded.sentence_offsets_json",
        params![
            document_id,
            chapter_index,
            serde_json::to_string(&coords.block_offsets)?,
            serde_json::to_string(&coords.sentence_offsets)?,
        ],
    )?;

    reproject_document_chapter_annotations(tx, document_id, chapter_index)?;

    if chapter_index == 0 {
        let doc_title: String = tx
            .query_row(
                "SELECT title FROM documents WHERE id = ?1",
                [document_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_else(|| first.title.clone());
        let simhash_i64 = compute_document_simhash(&doc_title, &full_plain) as i64;
        tx.execute(
            "UPDATE documents
             SET content_html = ?2,
                 plain_text = ?3,
                 has_extracted_content = 1,
                 simhash = ?4
             WHERE id = ?1",
            params![document_id, full_html, full_plain, simhash_i64],
        )?;
    }

    if refresh_fts {
        refresh_library_document_fts_if_ready(tx, document_id, false)?;
    }
    Ok(())
}

/// Refreshes `documents_fts` in O(N) once all linear chapters of the active revision are
/// materialized (or immediately when `force_partial` is true during `ImportLibraryDocument`).
fn refresh_library_document_fts_if_ready(
    tx: &Transaction<'_>,
    document_id: &str,
    force_partial: bool,
) -> LumiResult<()> {
    let meta: Option<(String, u32, u32)> = tx
        .query_row(
            "SELECT revision_id, total_chapters, linear_chapters
             FROM library_document_meta WHERE document_id = ?1",
            [document_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((rev_id, total_chapters, linear_chapters)) = meta else {
        return Ok(());
    };

    let (ready_total, ready_linear): (i64, i64) = tx.query_row(
        "SELECT COUNT(*), COALESCE(SUM(CASE WHEN is_nonlinear = 0 THEN 1 ELSE 0 END), 0)
         FROM document_chapters
         WHERE document_id = ?1 AND revision_id = ?2",
        params![document_id, rev_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;

    let all_linear_ready = ready_linear >= i64::from(linear_chapters);
    let all_total_ready = ready_total >= i64::from(total_chapters);
    if !force_partial && !all_linear_ready && !all_total_ready {
        return Ok(());
    }

    let Some((doc_title, doc_summary, fallback_plain)): Option<(String, String, String)> = tx
        .query_row(
            "SELECT title, summary, plain_text FROM documents WHERE id = ?1",
            [document_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
    else {
        return Ok(());
    };

    const MAX_BOOK_FTS_CHARS: usize = 1_500_000;
    let mut combined = String::new();
    {
        let mut stmt = tx.prepare(
            "SELECT title, plain_text FROM document_chapters
             WHERE document_id = ?1 AND revision_id = ?2
             ORDER BY is_nonlinear ASC, chapter_index ASC",
        )?;
        let rows = stmt.query_map(params![document_id, rev_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (ch_title, ch_plain) = row?;
            if combined.len() >= MAX_BOOK_FTS_CHARS {
                break;
            }
            if !combined.is_empty() {
                combined.push_str("\n\n");
            }
            if !ch_title.trim().is_empty() {
                combined.push_str(ch_title.trim());
                combined.push('\n');
            }
            combined.push_str(&ch_plain);
        }
    }
    if combined.is_empty() {
        combined = fallback_plain;
    }

    tx.execute(
        "DELETE FROM documents_fts WHERE document_id = ?1",
        [document_id],
    )?;
    tx.execute(
        "INSERT INTO documents_fts (document_id, title, summary, plain_text)
         VALUES (?1, ?2, ?3, ?4)",
        params![document_id, doc_title, doc_summary, combined],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn commit_rebuild_fts_and_sync_roundtrip() {
        let dir = tempdir().unwrap();
        let store_a = UserStore::open_empty(dir.path().join("user_a.sqlite")).unwrap();

        let cmds = vec![
            DomainCommand::UpsertSource {
                id: "src_1".into(),
                kind: SourceKind::Rss,
                title: "Rust Blog".into(),
                site_url: Some("https://blog.rust-lang.org".into()),
                feed_url: Some("https://blog.rust-lang.org/feed.xml".into()),
            },
            DomainCommand::UpsertSubscription {
                id: "sub_1".into(),
                source_id: "src_1".into(),
                folder: "Engineering".into(),
                title_override: None,
                view_mode: ViewMode::Article,
                is_muted: false,
                is_paused: false,
                sort_order: 1,
            },
            DomainCommand::IngestDocument {
                id: "doc_1".into(),
                source_id: Some("src_1".into()),
                kind: DocumentKind::StreamItem,
                canonical_url: Some("https://blog.rust-lang.org/2026/async".into()),
                title: "异步流式解析与双栖同步架构".into(),
                author: Some("Ferris".into()),
                summary: "Exploring SQLite WAL event sourcing and trigram search.".into(),
                content_html: "<p>第一段内容。第二句测试。</p>".into(),
                plain_text: "第一段内容。第二句测试。Exploring SQLite WAL event sourcing.".into(),
                published_at: 1_700_000_000_000,
                published_at_estimated: None,
                attachments: None,
                thread_parent_id: None,
            },
            DomainCommand::SetDocumentState {
                document_id: "doc_1".into(),
                is_read: Some(true),
                is_starred: Some(true),
                read_later: Some(true),
                progress_observed_at: Some(2_000),
                cursor: Some(ReadingCursor {
                    chapter_index: 0,
                    block_index: 0,
                    sentence_index: 1,
                    scroll_ratio: 0.5,
                    media_position_ms: None,
                    revision_id: None,
                }),
                rule_id: None,
            },
            // Older observed timestamp must NOT overwrite newer reading cursor
            DomainCommand::SetDocumentState {
                document_id: "doc_1".into(),
                is_read: None,
                is_starred: None,
                read_later: None,
                progress_observed_at: Some(1_500),
                cursor: Some(ReadingCursor {
                    chapter_index: 0,
                    block_index: 0,
                    sentence_index: 0,
                    scroll_ratio: 0.1,
                    media_position_ms: None,
                    revision_id: None,
                }),
                rule_id: None,
            },
            DomainCommand::SaveAnnotation {
                id: "ann_1".into(),
                document_id: "doc_1".into(),
                chapter_index: 0,
                start_block: 0,
                start_sentence: 1,
                end_block: 0,
                end_sentence: 1,
                quote_text: "第二句测试。".into(),
                note_text: "关键坐标锚点".into(),
                color: "amber".into(),
                revision_id: None,
            },
        ];

        let committed = store_a.commit_events(EventActor::User, &cmds).unwrap();
        assert_eq!(committed.head_seq, 6);

        // Record operational ETag & verify rebuild_projections preserves it without cascade wipe!
        store_a
            .record_feed_not_modified(
                "src_1",
                "https://blog.rust-lang.org/feed.xml",
                "https://blog.rust-lang.org/feed.xml",
                Some("W/\"etag-123\""),
                None,
                1_700_000_005_000,
                900_000,
            )
            .unwrap();

        assert_eq!(store_a.search("双栖同步", 10).unwrap().len(), 1);
        assert_eq!(store_a.search("event sourcing", 10).unwrap().len(), 1);
        assert_eq!(store_a.search("异步", 10).unwrap().len(), 1);

        let snap_before = store_a.snapshot().unwrap();
        assert_eq!(
            snap_before.sources[0].etag.as_deref(),
            Some("W/\"etag-123\"")
        );
        assert_eq!(
            snap_before.documents[0]
                .state
                .cursor
                .as_ref()
                .unwrap()
                .sentence_index,
            1
        );

        let report = store_a.rebuild_projections().unwrap();
        assert_eq!(report.replayed_events, 6);
        assert_eq!(report.documents_count, 1);
        assert_eq!(report.annotations_count, 1);

        let snap_after = store_a.snapshot().unwrap();
        assert_eq!(
            snap_after.sources[0].etag.as_deref(),
            Some("W/\"etag-123\""),
            "rebuild_projections must preserve operational source_fetch_states ETag"
        );
        assert!(snap_after.documents[0].state.is_read);
        assert!(snap_after.documents[0].state.is_starred);
        assert_eq!(
            snap_after.documents[0].state.cursor,
            snap_before.documents[0].state.cursor
        );

        // Readability upgrade (`AttachExtractedContent`) must re-anchor annotation & survive subsequent feed polls!
        store_a
            .commit_events(
                EventActor::User,
                &[DomainCommand::AttachExtractedContent {
                    document_id: "doc_1".into(),
                    title: None,
                    author: None,
                    summary: Some("Full extracted summary".into()),
                    content_html:
                        "<p>导语新增段落。</p><p>第一段内容。第二句测试。完整正文段落。</p>".into(),
                    plain_text: "导语新增段落。\n\n第一段内容。第二句测试。完整正文段落。".into(),
                    extractor_version: 1,
                }],
            )
            .unwrap();
        let snap_ext = store_a.snapshot().unwrap();
        assert!(snap_ext.documents[0].has_extracted_content);
        assert_eq!(snap_ext.annotations[0].start_block, 1);
        assert_eq!(snap_ext.annotations[0].start_sentence, 2);

        // Sync pull from store_a -> idempotent push into store_b + LWW out-of-order convergence check
        let pulled = store_a.pull_events(0, 100).unwrap();
        assert!(!pulled.store_epoch.is_empty());
        let store_b = UserStore::open_empty(dir.path().join("user_b.sqlite")).unwrap();
        let push1 = store_b.apply_remote_events(&pulled.events).unwrap();
        assert_eq!(push1.accepted, 7);
        let push2 = store_b.apply_remote_events(&pulled.events).unwrap();
        assert_eq!(push2.accepted, 0);
        assert_eq!(store_b.snapshot().unwrap().annotations.len(), 1);
    }

    #[test]
    fn m3_out_of_order_multichapter_and_vocab_fsrs_convergence_preserves_operational_tables() {
        use crate::coordinates::normalize_plain_text;
        use crate::models::VocabReviewRating;

        let dir = tempdir().unwrap();
        let store_origin = UserStore::open_empty(dir.path().join("origin.sqlite")).unwrap();

        let ch0_plain =
            normalize_plain_text("第一章第一段。第一章第二句！\n\nChapter one block two.");
        let ch0_sha = chapter_content_sha256(&ch0_plain);
        let ch1_plain = normalize_plain_text("第二章量子密码学导论。非破坏式双语对齐验证！");
        let ch1_sha = chapter_content_sha256(&ch1_plain);
        let split_at = ch1_plain
            .char_indices()
            .nth(8)
            .map(|(b, _)| b)
            .unwrap_or(ch1_plain.len());

        let cmds = vec![
            DomainCommand::ImportLibraryDocument {
                document_id: "book_1".into(),
                source_id: None,
                format: LibraryFormat::Epub,
                title: "Lumi M3 Architecture Monograph".into(),
                author: Some("Zephyr".into()),
                summary: "Unified coordinate bookshelf & E2EE protocol.".into(),
                published_at: 1_700_100_000_000,
                blob_sha256: Some("a".repeat(64)),
                blob_mime: Some("application/epub+zip".into()),
                blob_bytes: Some(12_345),
                total_chapters: 3,
                linear_chapters: 2,
                toc: vec![
                    TocEntry {
                        title: "Chapter 1".into(),
                        chapter_index: 0,
                        block_index: None,
                        level: 1,
                        href: Some("ch1.xhtml".into()),
                    },
                    TocEntry {
                        title: "Chapter 2".into(),
                        chapter_index: 1,
                        block_index: None,
                        level: 1,
                        href: Some("ch2.xhtml".into()),
                    },
                ],
                language: Some("zh-CN".into()),
                isbn: None,
                publisher: None,
                revision_id: "rev_v1".into(),
            },
            DomainCommand::AttachLibraryChapter {
                document_id: "book_1".into(),
                revision_id: "rev_v1".into(),
                chapter_index: 0,
                part_index: 0,
                total_parts: 1,
                title: "Chapter 1".into(),
                content_html_part:
                    "<p>第一章第一段。第一章第二句！</p><p>Chapter one block two.</p>".into(),
                plain_text_part: ch0_plain.clone(),
                is_nonlinear: false,
                source_href: Some("ch1.xhtml".into()),
                chapter_key: Some("ch1.xhtml".into()),
                expected_chapter_sha256: Some(ch0_sha.clone()),
                expected_char_count: Some(ch0_plain.chars().count() as u32),
            },
            DomainCommand::AttachLibraryChapter {
                document_id: "book_1".into(),
                revision_id: "rev_v1".into(),
                chapter_index: 1,
                part_index: 0,
                total_parts: 2,
                title: "Chapter 2".into(),
                content_html_part: "<p>第二章量子密码学导论。".into(),
                plain_text_part: ch1_plain[..split_at].to_string(),
                is_nonlinear: false,
                source_href: Some("ch2.xhtml".into()),
                chapter_key: Some("ch2.xhtml".into()),
                expected_chapter_sha256: Some(ch1_sha.clone()),
                expected_char_count: Some(ch1_plain.chars().count() as u32),
            },
            DomainCommand::AttachLibraryChapter {
                document_id: "book_1".into(),
                revision_id: "rev_v1".into(),
                chapter_index: 1,
                part_index: 1,
                total_parts: 2,
                title: "Chapter 2".into(),
                content_html_part: "非破坏式双语对齐验证！</p>".into(),
                plain_text_part: ch1_plain[split_at..].to_string(),
                is_nonlinear: false,
                source_href: Some("ch2.xhtml".into()),
                chapter_key: Some("ch2.xhtml".into()),
                expected_chapter_sha256: Some(ch1_sha.clone()),
                expected_char_count: Some(ch1_plain.chars().count() as u32),
            },
            DomainCommand::AttachLibraryChapter {
                document_id: "book_1".into(),
                revision_id: "rev_v1".into(),
                chapter_index: 2,
                part_index: 0,
                total_parts: 1,
                title: "Footnotes".into(),
                content_html_part: "<aside id=\"fn1\">Footnote body.</aside>".into(),
                plain_text_part: "Footnote body.".into(),
                is_nonlinear: true,
                source_href: Some("notes.xhtml".into()),
                chapter_key: Some("notes.xhtml".into()),
                expected_chapter_sha256: None,
                expected_char_count: None,
            },
            DomainCommand::UpsertVocabCard {
                id: "vc_idempotent".into(),
                word: "idempotent".into(),
                normalized_lemma: "idempotent".into(),
                phonetic: Some("/ˌaɪdɛmˈpoʊtənt/".into()),
                definition:
                    "Denoting an operation that leaves state unchanged when applied repeatedly."
                        .into(),
                translation: Some("幂等的".into()),
                document_id: Some("book_1".into()),
                chapter_index: 1,
                block_index: 0,
                sentence_index: 0,
                context_sentence: "第二章量子密码学导论。".into(),
                source_title: Some("Lumi M3 Architecture Monograph".into()),
                fsrs: FsrsMemoryState {
                    stability: 0.4,
                    difficulty: 5.0,
                    elapsed_days: 0.0,
                    scheduled_days: 0.0,
                    reps: 0,
                    lapses: 0,
                    state: VocabCardState::New,
                    due_at: 1_700_100_000_000,
                    last_reviewed_at: None,
                },
            },
            DomainCommand::RecordVocabReview {
                review_id: "rev_1".into(),
                card_id: "vc_idempotent".into(),
                rating: VocabReviewRating::Good,
                reviewed_at: 1_700_100_060_000,
                next_fsrs: FsrsMemoryState {
                    stability: 3.17,
                    difficulty: 4.85,
                    elapsed_days: 0.0,
                    scheduled_days: 3.0,
                    reps: 1,
                    lapses: 0,
                    state: VocabCardState::Review,
                    due_at: 1_700_359_260_000,
                    last_reviewed_at: Some(1_700_100_060_000),
                },
            },
        ];

        let committed = store_origin.commit_events(EventActor::User, &cmds).unwrap();
        assert_eq!(committed.head_seq, 7);
        assert!(store_origin.is_blob_referenced(&"a".repeat(64)).unwrap());
        assert!(!store_origin.is_blob_referenced(&"b".repeat(64)).unwrap());

        // Nonlinear footnote chapter (index 2 >= linear_chapters 2) MUST reject cursor overwrite!
        let bad_cursor = store_origin.commit_events(
            EventActor::User,
            &[DomainCommand::SetDocumentState {
                document_id: "book_1".into(),
                is_read: None,
                is_starred: None,
                read_later: None,
                progress_observed_at: Some(5_000),
                cursor: Some(ReadingCursor {
                    chapter_index: 2,
                    block_index: 0,
                    sentence_index: 0,
                    scroll_ratio: 0.0,
                    media_position_ms: None,
                    revision_id: None,
                }),
                rule_id: None,
            }],
        );
        assert_eq!(bad_cursor.unwrap_err().code(), ErrorCode::ValidationFailed);

        // Apply events in COMPLETELY REVERSED order on `store_rev` (RecordVocabReview before UpsertVocabCard,
        // AttachLibraryChapter parts before ImportLibraryDocument) and verify 100% identical convergence!
        let mut reversed_events = store_origin.pull_events(0, 100).unwrap().events;
        reversed_events.reverse();
        let store_rev = UserStore::open_empty(dir.path().join("reversed.sqlite")).unwrap();
        let applied = store_rev.apply_remote_events(&reversed_events).unwrap();
        assert_eq!(applied.accepted, 7);

        let ch1_a = store_origin
            .get_document_chapter("book_1", 1)
            .unwrap()
            .unwrap();
        let ch1_b = store_rev
            .get_document_chapter("book_1", 1)
            .unwrap()
            .unwrap();
        assert_eq!(ch1_a.plain_text, ch1_plain);
        assert_eq!(ch1_a, ch1_b);
        assert_eq!(store_rev.search("量子密码学", 10).unwrap().len(), 1);

        let snap_a = store_origin.snapshot().unwrap();
        let snap_b = store_rev.snapshot().unwrap();
        assert_eq!(snap_a.vocab_cards, snap_b.vocab_cards);
        assert_eq!(snap_b.vocab_cards.as_ref().unwrap()[0].fsrs.reps, 1);

        // Seed operational tables in `store_rev` and verify `rebuild_projections()` preserves all of them!
        store_rev
            .with_immediate_tx(|tx| {
                tx.execute(
                    "INSERT INTO blob_objects (sha256, byte_length, mime, state, received_bytes, updated_at)
                     VALUES (?1, 12345, 'application/epub+zip', 'ready', 12345, 1000)",
                    ["a".repeat(64)],
                )?;
                tx.execute(
                    "INSERT INTO translation_blocks (content_sha256, chapter_index, block_index, target_lang, provider_id, block_sha256, translated_text, created_at)
                     VALUES (?1, 1, 0, 'en', 'local_neural', 'bsha1', 'Chapter 2 intro', 1000)",
                    [&ch1_sha],
                )?;
                tx.execute(
                    "INSERT INTO e2ee_peers (peer_hmac_hex, peer_id_hex, last_pack_seq, last_seen_at)
                     VALUES ('peerhmac1', 'peer1', 5, 1000)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        store_rev.rebuild_projections().unwrap();
        assert_eq!(
            store_rev.snapshot().unwrap().vocab_cards,
            snap_a.vocab_cards
        );
        assert_eq!(
            store_rev
                .get_document_chapter("book_1", 1)
                .unwrap()
                .unwrap(),
            ch1_a
        );
        let preserved_counts: (i64, i64, i64) = store_rev
            .with_connection(|conn| {
                let b: i64 =
                    conn.query_row("SELECT COUNT(*) FROM blob_objects", [], |r| r.get(0))?;
                let t: i64 =
                    conn.query_row("SELECT COUNT(*) FROM translation_blocks", [], |r| r.get(0))?;
                let e: i64 = conn.query_row("SELECT COUNT(*) FROM e2ee_peers", [], |r| r.get(0))?;
                Ok((b, t, e))
            })
            .unwrap();
        assert_eq!(preserved_counts, (1, 1, 1));
    }
}
