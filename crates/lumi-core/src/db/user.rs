use std::collections::HashMap;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::coordinates::{build_coordinates, reanchor_quote_coordinates};
use crate::db::{ensure_schema_kind, now_ms, open_wal_connection};
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::fetcher::{compute_backoff_until, compute_next_poll_at};
use crate::models::{
    Annotation, CommitBatchResponse, DocumentCoordinates, DocumentKind, DocumentState,
    DocumentView, DomainCommand, DomainEvent, EventActor, ReadingCursor, RebuildReport, SearchHit,
    Source, SourceFetchStatus, SourceKind, Subscription, SyncPullResponse, SyncPushResponse,
    SyncRejectedEvent, ViewMode, WorkspaceSnapshot,
};

const MAX_HLC_FUTURE_DRIFT_MS: i64 = 5 * 60 * 1_000;
const MAX_SYNC_BATCH_BYTES: usize = 960 * 1024;
const MAX_CLOCK_JUMP_CLAMP_MS: i64 = 48 * 60 * 60 * 1_000;

#[derive(Debug, Clone)]
pub struct ScheduledFeedTarget {
    pub source_id: String,
    pub kind: SourceKind,
    pub title: String,
    pub site_url: Option<String>,
    pub feed_url: String,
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
        ensure_schema_kind(&conn, "user")?;
        Self::migrate(&conn)?;
        let store = Self {
            path: path_buf,
            conn: Mutex::new(conn),
        };
        store.ensure_seed_onboarding()?;
        Ok(store)
    }

    pub fn open_empty(path: impl AsRef<Path>) -> LumiResult<Self> {
        let path_buf = path.as_ref().to_path_buf();
        let conn = open_wal_connection(&path_buf)?;
        ensure_schema_kind(&conn, "user")?;
        Self::migrate(&conn)?;
        Ok(Self {
            path: path_buf,
            conn: Mutex::new(conn),
        })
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
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_annotations_document_id ON annotations(document_id);

            CREATE TABLE IF NOT EXISTS deleted_tombstones (
                entity_kind TEXT NOT NULL,
                entity_id TEXT NOT NULL,
                deleted_hlc INTEGER NOT NULL,
                PRIMARY KEY (entity_kind, entity_id)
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
        let applied_events = append_commands_in_tx(&tx, actor, commands, false)?;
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
                let Ok(command) = serde_json::from_str::<DomainCommand>(&cmd_json) else {
                    continue;
                };
                used_bytes = used_bytes.saturating_add(approx_len);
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
            head_seq: head,
            events,
        })
    }

    pub fn pull_local_events_for_push(
        &self,
        peer_key: &str,
        after_local_seq: i64,
        limit: usize,
        max_bytes: usize,
    ) -> LumiResult<(Vec<DomainEvent>, i64)> {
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
            events.push(DomainEvent {
                seq,
                event_id,
                hlc_ts,
                actor: EventActor::parse(&actor_str),
                command,
            });
        }

        Ok((events, max_scanned_seq))
    }

    pub fn apply_remote_events(&self, incoming: &[DomainEvent]) -> LumiResult<SyncPushResponse> {
        self.apply_remote_events_from_peer(Some("remote"), incoming)
    }

    pub fn apply_remote_events_from_peer(
        &self,
        origin_peer: Option<&str>,
        incoming: &[DomainEvent],
    ) -> LumiResult<SyncPushResponse> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = now_ms();
        let (accepted, rejected) = apply_remote_batch_in_tx(&tx, origin_peer, incoming, now)?;
        let store_epoch = read_store_epoch_on_conn(&tx)?;
        let head_seq: Option<i64> =
            tx.query_row("SELECT MAX(seq) FROM domain_events", [], |r| r.get(0))?;
        tx.commit()?;

        Ok(SyncPushResponse {
            store_epoch,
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
                let Ok(command) = serde_json::from_str::<DomainCommand>(&cmd_json) else {
                    continue;
                };
                let ev = DomainEvent {
                    seq,
                    event_id,
                    hlc_ts,
                    actor: EventActor::parse(&actor_str),
                    command,
                };
                apply_event(&tx, &ev)?;
                replayed += 1;
            }
        }

        // Prune orphaned fetch-state rows whose source no longer exists in domain projections.
        tx.execute(
            "DELETE FROM source_fetch_states
             WHERE source_id NOT IN (SELECT id FROM sources)",
            [],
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
             ORDER BY s.title ASC",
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
             FROM subscriptions ORDER BY sort_order ASC, created_at ASC",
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
                    s.read_later_at, s.progress_observed_at, s.cursor_json
             FROM documents d
             LEFT JOIN document_states s ON s.document_id = d.id
             ORDER BY d.published_at DESC, d.created_at DESC",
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
            ))
        })?;

        let mut documents = Vec::new();
        for row in doc_rows {
            let (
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
            ) = row?;
            let cursor: Option<ReadingCursor> = match cursor_json {
                Some(raw) => Some(serde_json::from_str(&raw)?),
                None => None,
            };
            let coordinates = coords_map.remove(&id);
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
            });
        }

        let mut ann_stmt = conn.prepare(
            "SELECT id, document_id, chapter_index, start_block, start_sentence,
                    end_block, end_sentence, quote_text, note_text, color, created_at, updated_at
             FROM annotations ORDER BY created_at DESC",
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
                    created_at: r.get(10)?,
                    updated_at: r.get(11)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(WorkspaceSnapshot {
            head_seq: head_seq.unwrap_or(0),
            sources,
            subscriptions,
            documents,
            annotations,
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
                        s.read_later_at, s.progress_observed_at, s.cursor_json
                 FROM documents d
                 LEFT JOIN document_states s ON s.document_id = d.id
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
        )) = row
        else {
            return Ok(None);
        };

        let cursor: Option<ReadingCursor> = match cursor_json {
            Some(raw) => Some(serde_json::from_str(&raw)?),
            None => None,
        };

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
             FROM documents
             WHERE title LIKE ?1 ESCAPE '\\'
                OR summary LIKE ?1 ESCAPE '\\'
                OR plain_text LIKE ?1 ESCAPE '\\'
             ORDER BY published_at DESC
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
                    COALESCE(f.consecutive_failures, 0)
             FROM sources s
             LEFT JOIN source_fetch_states f ON f.source_id = s.id
             WHERE s.feed_url IS NOT NULL
               AND TRIM(s.feed_url) != ''
               AND s.kind IN ('rss', 'atom', 'json_feed')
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
            let same_url = fetched_url.as_deref() == Some(feed_url.as_str());
            Ok(ScheduledFeedTarget {
                source_id: r.get(0)?,
                kind: SourceKind::parse(&kind_str),
                title: r.get(2)?,
                site_url: r.get(3)?,
                feed_url,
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
                    )
             FROM sources s
             LEFT JOIN source_fetch_states f ON f.source_id = s.id
             WHERE s.feed_url IS NOT NULL
               AND TRIM(s.feed_url) != ''
               AND s.kind IN ('rss', 'atom', 'json_feed')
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
            ) = row?;

            if let Some(ref wanted) = explicit_set {
                if !wanted.contains(source_id.as_str()) {
                    continue;
                }
            } else if !has_active_sub {
                continue;
            }

            let same_url = !force && fetched_url.as_deref() == Some(feed_url.as_str());
            targets.push(ScheduledFeedTarget {
                source_id,
                kind: SourceKind::parse(&kind_str),
                title,
                site_url,
                feed_url,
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
        let next_kind = params.detected_kind.unwrap_or(cur_kind);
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

        for cand in params.candidates {
            let existing_hash: Option<Option<String>> = tx
                .query_row(
                    "SELECT feed_content_hash FROM documents WHERE id = ?1",
                    [&cand.id],
                    |r| r.get(0),
                )
                .optional()?;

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
            });
        }

        let mut ingested_count = 0usize;
        if !commands.is_empty() {
            let applied = append_commands_in_tx(&tx, params.actor, &commands, false)?;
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

        let truncated_err: String = error_msg.chars().take(500).collect();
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
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (accepted, rejected) = apply_remote_batch_in_tx(&tx, Some(peer_key), incoming, now)?;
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

fn append_commands_in_tx(
    tx: &Transaction<'_>,
    actor: EventActor,
    commands: &[DomainCommand],
    use_deterministic_ingest_ids: bool,
) -> LumiResult<Vec<DomainEvent>> {
    let last_hlc: Option<i64> =
        tx.query_row("SELECT MAX(hlc_ts) FROM domain_events", [], |r| r.get(0))?;
    let mut hlc = now_ms().max(last_hlc.unwrap_or(0));
    let mut applied_events = Vec::with_capacity(commands.len());

    for cmd in commands {
        let event_id = if use_deterministic_ingest_ids {
            match cmd {
                DomainCommand::IngestDocument {
                    id,
                    title,
                    canonical_url,
                    content_html,
                    plain_text,
                    ..
                } => {
                    let mut h = Sha256::new();
                    h.update(title.as_bytes());
                    h.update(b"\0");
                    h.update(canonical_url.as_deref().unwrap_or("").as_bytes());
                    h.update(b"\0");
                    h.update(content_html.as_bytes());
                    h.update(b"\0");
                    h.update(plain_text.as_bytes());
                    let chash = hex::encode(h.finalize());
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
        let cmd_json = serde_json::to_string(cmd)?;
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
            actor,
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
    now: i64,
) -> LumiResult<(usize, Vec<SyncRejectedEvent>)> {
    let mut accepted = 0usize;
    let mut rejected = Vec::new();
    let max_allowed_hlc = now.saturating_add(MAX_HLC_FUTURE_DRIFT_MS);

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

        // Clamp excessive future HLC clock skew rather than dropping user events: this prevents
        // a fast peer clock (e.g. 2099) from poisoning local monotonic HLC while ensuring zero
        // user annotations, subscriptions, or read states are ever silently lost on clock drift.
        let effective_hlc = ev.hlc_ts.min(max_allowed_hlc);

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
            let cmd_json = serde_json::to_string(&ev.command)?;
            tx.execute(
                "INSERT INTO domain_events (event_id, hlc_ts, actor, command_json, origin_peer)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    ev_id,
                    effective_hlc,
                    ev.actor.as_str(),
                    cmd_json,
                    origin_peer
                ],
            )?;
            let local_seq = tx.last_insert_rowid();
            let stored = DomainEvent {
                seq: local_seq,
                event_id: ev_id.to_string(),
                hlc_ts: effective_hlc,
                actor: ev.actor,
                command: ev.command.clone(),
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
) -> LumiResult<bool> {
    let deleted_hlc: Option<i64> = tx
        .query_row(
            "SELECT deleted_hlc FROM deleted_tombstones
             WHERE entity_kind = ?1 AND entity_id = ?2",
            params![entity_kind, entity_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(deleted_hlc.is_some_and(|d_hlc| d_hlc > event_hlc))
}

fn record_tombstone(
    tx: &Transaction<'_>,
    entity_kind: &str,
    entity_id: &str,
    event_hlc: i64,
) -> LumiResult<()> {
    tx.execute(
        "INSERT INTO deleted_tombstones (entity_kind, entity_id, deleted_hlc)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
            deleted_hlc = MAX(deleted_tombstones.deleted_hlc, excluded.deleted_hlc)",
        params![entity_kind, entity_id, event_hlc],
    )?;
    Ok(())
}

fn clear_tombstone_if_older_or_equal(
    tx: &Transaction<'_>,
    entity_kind: &str,
    entity_id: &str,
    event_hlc: i64,
) -> LumiResult<()> {
    tx.execute(
        "DELETE FROM deleted_tombstones
         WHERE entity_kind = ?1 AND entity_id = ?2 AND deleted_hlc <= ?3",
        params![entity_kind, entity_id, event_hlc],
    )?;
    Ok(())
}

fn apply_event(tx: &Transaction<'_>, ev: &DomainEvent) -> LumiResult<()> {
    let ts = ev.hlc_ts;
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
                "INSERT INTO sources (id, kind, title, site_url, feed_url, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
                 ON CONFLICT(id) DO UPDATE SET
                    kind = excluded.kind,
                    title = excluded.title,
                    site_url = COALESCE(excluded.site_url, sources.site_url),
                    feed_url = COALESCE(excluded.feed_url, sources.feed_url),
                    updated_at = excluded.updated_at
                 WHERE excluded.updated_at >= sources.updated_at",
                params![id, kind.as_str(), title.trim(), site_url, feed_url, ts],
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
            if is_tombstoned_after(tx, "subscription", id, ts)? {
                return Ok(());
            }
            clear_tombstone_if_older_or_equal(tx, "subscription", id, ts)?;
            tx.execute(
                "INSERT INTO subscriptions
                    (id, source_id, folder, title_override, view_mode, is_muted, is_paused, sort_order, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)
                 ON CONFLICT(id) DO UPDATE SET
                    folder = excluded.folder,
                    title_override = excluded.title_override,
                    view_mode = excluded.view_mode,
                    is_muted = excluded.is_muted,
                    is_paused = excluded.is_paused,
                    sort_order = excluded.sort_order,
                    updated_at = excluded.updated_at
                 WHERE excluded.updated_at >= subscriptions.updated_at",
                params![
                    id,
                    source_id,
                    folder.trim(),
                    title_override,
                    view_mode.as_str(),
                    i64::from(*is_muted),
                    i64::from(*is_paused),
                    sort_order,
                    ts
                ],
            )?;
        }
        DomainCommand::RemoveSubscription { id } => {
            record_tombstone(tx, "subscription", id, ts)?;
            tx.execute(
                "DELETE FROM subscriptions WHERE id = ?1 AND updated_at <= ?2",
                params![id, ts],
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
        } => {
            let computed_hash = crate::feed::compute_feed_content_hash(
                title,
                canonical_url.as_deref(),
                content_html,
                plain_text,
            );
            let existing: Option<(String, i64, i64, String, String)> = tx
                .query_row(
                    "SELECT kind, has_extracted_content, COALESCE(ingest_hlc, 0), summary, plain_text
                     FROM documents WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;

            if existing
                .as_ref()
                .is_some_and(|(_, _, cur_hlc, _, _)| *cur_hlc > ts)
            {
                return Ok(());
            }

            // Preserve Readability-extracted full-text or promoted library content from being
            // overwritten back to a short feed summary on subsequent feed polls.
            let preserve_body = existing
                .as_ref()
                .is_some_and(|(cur_k, has_ext, _, _, _)| *has_ext != 0 || cur_k == "library_item");

            if let Some((_, _, _, cur_summary, cur_plain)) = existing.filter(|_| preserve_body) {
                tx.execute(
                    "UPDATE documents
                     SET title = ?2,
                         author = COALESCE(?3, author),
                         canonical_url = COALESCE(?4, canonical_url),
                         published_at = ?5,
                         feed_content_hash = ?6,
                         ingest_hlc = ?7
                     WHERE id = ?1",
                    params![
                        id,
                        title,
                        author,
                        canonical_url,
                        published_at,
                        computed_hash,
                        ts
                    ],
                )?;
                tx.execute("DELETE FROM documents_fts WHERE document_id = ?1", [id])?;
                tx.execute(
                    "INSERT INTO documents_fts (document_id, title, summary, plain_text)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![id, title, cur_summary, cur_plain],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO documents
                        (id, source_id, kind, canonical_url, title, author, summary, content_html, plain_text, feed_content_hash, ingest_hlc, published_at, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?11)
                     ON CONFLICT(id) DO UPDATE SET
                        title = excluded.title,
                        author = excluded.author,
                        summary = excluded.summary,
                        content_html = excluded.content_html,
                        plain_text = excluded.plain_text,
                        feed_content_hash = excluded.feed_content_hash,
                        ingest_hlc = excluded.ingest_hlc,
                        published_at = excluded.published_at
                     WHERE excluded.ingest_hlc >= COALESCE(documents.ingest_hlc, 0)",
                    params![
                        id,
                        source_id,
                        kind.as_str(),
                        canonical_url,
                        title,
                        author,
                        summary,
                        content_html,
                        plain_text,
                        computed_hash,
                        ts,
                        published_at,
                    ],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO document_states (document_id, is_read, is_starred)
                     VALUES (?1, 0, 0)",
                    [id],
                )?;

                update_coordinates_and_reanchor_annotations(tx, id, title, summary, plain_text)?;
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

            let next_title = title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(cur_title.as_str());
            let next_summary = summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(cur_summary.as_str());

            tx.execute(
                "UPDATE documents
                 SET title = ?2,
                     author = COALESCE(?3, author),
                     summary = ?4,
                     content_html = ?5,
                     plain_text = ?6,
                     has_extracted_content = 1
                 WHERE id = ?1",
                params![
                    document_id,
                    next_title,
                    author,
                    next_summary,
                    content_html,
                    plain_text
                ],
            )?;

            update_coordinates_and_reanchor_annotations(
                tx,
                document_id,
                next_title,
                next_summary,
                plain_text,
            )?;
        }
        DomainCommand::SetDocumentState {
            document_id,
            is_read,
            is_starred,
            read_later,
            progress_observed_at,
            cursor,
        } => {
            type RawDocStateRow = (
                i64,
                i64,
                Option<i64>,
                Option<i64>,
                Option<String>,
                i64,
                i64,
                i64,
                i64,
            );
            let current: Option<RawDocStateRow> = tx
                .query_row(
                    "SELECT is_read, is_starred, read_later_at, progress_observed_at, cursor_json,
                            read_hlc, starred_hlc, later_hlc, cursor_hlc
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
                cur_star_hlc,
                cur_later_hlc,
                cur_cursor_hlc,
            ) = current.unwrap_or((0, 0, None, None, None, 0, 0, 0, 0));

            let (next_read, next_read_hlc) = match is_read {
                Some(val) if ts >= cur_read_hlc => (i64::from(*val), ts),
                _ => (cur_read, cur_read_hlc),
            };
            let (next_star, next_star_hlc) = match is_starred {
                Some(val) if ts >= cur_star_hlc => (i64::from(*val), ts),
                _ => (cur_star, cur_star_hlc),
            };
            let (next_later, next_later_hlc) = match read_later {
                Some(true) if ts >= cur_later_hlc => (Some(cur_later.unwrap_or(ts)), ts),
                Some(false) if ts >= cur_later_hlc => (None, ts),
                _ => (cur_later, cur_later_hlc),
            };

            // Reading position merges by last-observed clock (`progress_observed_at`, clamped
            // against future clock skew relative to HLC), supporting both forward reading and
            // intentional backward page turns cleanly.
            let (next_obs, next_cursor_json, next_cursor_hlc) = match (progress_observed_at, cursor)
            {
                (Some(incoming_obs), Some(incoming_cursor)) => {
                    let clamped_obs =
                        (*incoming_obs).min(ts.saturating_add(MAX_HLC_FUTURE_DRIFT_MS));
                    let wins = match cur_obs {
                        None => true,
                        Some(prev) => {
                            clamped_obs > prev || (clamped_obs == prev && ts >= cur_cursor_hlc)
                        }
                    };
                    if wins {
                        (
                            Some(clamped_obs),
                            Some(serde_json::to_string(incoming_cursor)?),
                            ts,
                        )
                    } else {
                        (cur_obs, cur_cursor_json, cur_cursor_hlc)
                    }
                }
                _ => (cur_obs, cur_cursor_json, cur_cursor_hlc),
            };

            tx.execute(
                "INSERT INTO document_states
                    (document_id, is_read, is_starred, read_later_at, progress_observed_at, cursor_json,
                     read_hlc, starred_hlc, later_hlc, cursor_hlc)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(document_id) DO UPDATE SET
                    is_read = excluded.is_read,
                    is_starred = excluded.is_starred,
                    read_later_at = excluded.read_later_at,
                    progress_observed_at = excluded.progress_observed_at,
                    cursor_json = excluded.cursor_json,
                    read_hlc = excluded.read_hlc,
                    starred_hlc = excluded.starred_hlc,
                    later_hlc = excluded.later_hlc,
                    cursor_hlc = excluded.cursor_hlc",
                params![
                    document_id,
                    next_read,
                    next_star,
                    next_later,
                    next_obs,
                    next_cursor_json,
                    next_read_hlc,
                    next_star_hlc,
                    next_later_hlc,
                    next_cursor_hlc,
                ],
            )?;
        }
        DomainCommand::PromoteToLibrary { document_id } => {
            tx.execute(
                "UPDATE documents SET kind = 'library_item' WHERE id = ?1",
                [document_id],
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
        } => {
            if is_tombstoned_after(tx, "annotation", id, ts)? {
                return Ok(());
            }
            clear_tombstone_if_older_or_equal(tx, "annotation", id, ts)?;

            let mut eff_sb = *start_block;
            let mut eff_ss = *start_sentence;
            let mut eff_eb = *end_block;
            let mut eff_es = *end_sentence;
            if *chapter_index == 0 {
                let doc_plain: Option<String> = tx
                    .query_row(
                        "SELECT plain_text FROM documents WHERE id = ?1",
                        [document_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let doc_coords: Option<(String, String)> = tx
                    .query_row(
                        "SELECT block_offsets_json, sentence_offsets_json
                         FROM document_coordinates
                         WHERE document_id = ?1 AND chapter_index = 0",
                        [document_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let (Some(pt), Some((b_json, s_json))) = (doc_plain, doc_coords) {
                    if let (Ok(b_off), Ok(s_off)) = (
                        serde_json::from_str::<Vec<u32>>(&b_json),
                        serde_json::from_str::<Vec<u32>>(&s_json),
                    ) {
                        let coords = DocumentCoordinates {
                            chapter_index: 0,
                            block_offsets: b_off,
                            sentence_offsets: s_off,
                        };
                        if let Some((sb, ss, eb, es)) =
                            reanchor_quote_coordinates(&pt, &coords, quote_text)
                        {
                            eff_sb = sb;
                            eff_ss = ss;
                            eff_eb = eb;
                            eff_es = es;
                        }
                    }
                }
            }

            tx.execute(
                "INSERT INTO annotations
                    (id, document_id, chapter_index, start_block, start_sentence,
                     end_block, end_sentence, quote_text, note_text, color, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)
                 ON CONFLICT(id) DO UPDATE SET
                    start_block = excluded.start_block,
                    start_sentence = excluded.start_sentence,
                    end_block = excluded.end_block,
                    end_sentence = excluded.end_sentence,
                    note_text = excluded.note_text,
                    color = excluded.color,
                    updated_at = excluded.updated_at
                 WHERE excluded.updated_at >= annotations.updated_at",
                params![
                    id,
                    document_id,
                    chapter_index,
                    eff_sb,
                    eff_ss,
                    eff_eb,
                    eff_es,
                    quote_text,
                    note_text,
                    color,
                    ts
                ],
            )?;
        }
        DomainCommand::DeleteAnnotation { id } => {
            record_tombstone(tx, "annotation", id, ts)?;
            tx.execute(
                "DELETE FROM annotations WHERE id = ?1 AND updated_at <= ?2",
                params![id, ts],
            )?;
        }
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

    // Deterministically re-anchor any existing chapter-0 annotations on this document by quote text
    let existing_anns: Vec<(String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT id, quote_text FROM annotations
             WHERE document_id = ?1 AND chapter_index = 0",
        )?;
        let rows = stmt.query_map([document_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    for (ann_id, quote) in existing_anns {
        if let Some((sb, ss, eb, es)) = reanchor_quote_coordinates(plain_text, &coords, &quote) {
            tx.execute(
                "UPDATE annotations
                 SET start_block = ?2, start_sentence = ?3, end_block = ?4, end_sentence = ?5
                 WHERE id = ?1",
                params![ann_id, sb, ss, eb, es],
            )?;
        }
    }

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
                }),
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
                }),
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
}
