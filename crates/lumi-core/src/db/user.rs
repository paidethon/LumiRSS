use std::collections::HashMap;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use uuid::Uuid;

use crate::coordinates::build_coordinates;
use crate::db::{ensure_schema_kind, now_ms, open_wal_connection};
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    Annotation, CommitBatchResponse, DocumentCoordinates, DocumentKind, DocumentState,
    DocumentView, DomainCommand, DomainEvent, EventActor, ReadingCursor, RebuildReport, SearchHit,
    Source, SourceKind, Subscription, SyncPullResponse, SyncPushResponse, ViewMode,
    WorkspaceSnapshot,
};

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
                command_json TEXT NOT NULL
            );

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
                published_at INTEGER NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_documents_published_at ON documents(published_at DESC);
            CREATE INDEX IF NOT EXISTS idx_documents_kind ON documents(kind);

            CREATE TABLE IF NOT EXISTS document_states (
                document_id TEXT PRIMARY KEY NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
                is_read INTEGER NOT NULL DEFAULT 0,
                is_starred INTEGER NOT NULL DEFAULT 0,
                read_later_at INTEGER,
                progress_observed_at INTEGER,
                cursor_json TEXT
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

            CREATE VIRTUAL TABLE IF NOT EXISTS documents_fts USING fts5(
                document_id UNINDEXED,
                title,
                summary,
                plain_text,
                tokenize = 'trigram'
            );",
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
                kind: SourceKind::Rss,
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
        let last_hlc: Option<i64> =
            tx.query_row("SELECT MAX(hlc_ts) FROM domain_events", [], |r| r.get(0))?;
        let mut hlc = now_ms().max(last_hlc.unwrap_or(0));
        let mut applied_events = Vec::with_capacity(commands.len());

        for cmd in commands {
            hlc += 1;
            let event_id = Uuid::now_v7().to_string();
            let cmd_json = serde_json::to_string(cmd)?;
            tx.execute(
                "INSERT INTO domain_events (event_id, hlc_ts, actor, command_json)
                 VALUES (?1, ?2, ?3, ?4)",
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
            apply_event(&tx, &event)?;
            applied_events.push(event);
        }

        let head_seq: Option<i64> =
            tx.query_row("SELECT MAX(seq) FROM domain_events", [], |r| r.get(0))?;
        tx.commit()?;

        Ok(CommitBatchResponse {
            head_seq: head_seq.unwrap_or(0),
            applied_events,
        })
    }

    pub fn pull_events(&self, after_seq: i64, limit: usize) -> LumiResult<SyncPullResponse> {
        let bounded = limit.clamp(1, 500) as i64;
        let conn = self.conn.lock();
        let head_seq: Option<i64> =
            conn.query_row("SELECT MAX(seq) FROM domain_events", [], |r| r.get(0))?;

        let mut stmt = conn.prepare(
            "SELECT seq, event_id, hlc_ts, actor, command_json
             FROM domain_events
             WHERE seq > ?1
             ORDER BY seq ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![after_seq, bounded], |r| {
            let seq: i64 = r.get(0)?;
            let event_id: String = r.get(1)?;
            let hlc_ts: i64 = r.get(2)?;
            let actor_str: String = r.get(3)?;
            let cmd_json: String = r.get(4)?;
            Ok((seq, event_id, hlc_ts, actor_str, cmd_json))
        })?;

        let mut events = Vec::new();
        for row in rows {
            let (seq, event_id, hlc_ts, actor_str, cmd_json) = row?;
            let command: DomainCommand = serde_json::from_str(&cmd_json)?;
            events.push(DomainEvent {
                seq,
                event_id,
                hlc_ts,
                actor: EventActor::parse(&actor_str),
                command,
            });
        }

        Ok(SyncPullResponse {
            head_seq: head_seq.unwrap_or(0),
            events,
        })
    }

    pub fn apply_remote_events(&self, incoming: &[DomainEvent]) -> LumiResult<SyncPushResponse> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut accepted = 0usize;

        for ev in incoming {
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT seq FROM domain_events WHERE event_id = ?1",
                    [&ev.event_id],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_some() {
                continue;
            }
            let cmd_json = serde_json::to_string(&ev.command)?;
            tx.execute(
                "INSERT INTO domain_events (event_id, hlc_ts, actor, command_json)
                 VALUES (?1, ?2, ?3, ?4)",
                params![ev.event_id, ev.hlc_ts, EventActor::Sync.as_str(), cmd_json],
            )?;
            let local_seq = tx.last_insert_rowid();
            let stored = DomainEvent {
                seq: local_seq,
                event_id: ev.event_id.clone(),
                hlc_ts: ev.hlc_ts,
                actor: EventActor::Sync,
                command: ev.command.clone(),
            };
            apply_event(&tx, &stored)?;
            accepted += 1;
        }

        let head_seq: Option<i64> =
            tx.query_row("SELECT MAX(seq) FROM domain_events", [], |r| r.get(0))?;
        tx.commit()?;

        Ok(SyncPushResponse {
            head_seq: head_seq.unwrap_or(0),
            accepted,
        })
    }

    /// Deterministically wipes all derived projection tables + FTS index and replays
    /// `domain_events` from `seq = 1`. Used by maintenance verification and schema upgrades.
    pub fn rebuild_projections(&self) -> LumiResult<RebuildReport> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        tx.execute_batch(
            "DELETE FROM documents_fts;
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
                let command: DomainCommand = serde_json::from_str(&cmd_json)?;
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
            "SELECT id, kind, title, site_url, feed_url, etag, last_modified, backoff_until, created_at, updated_at
             FROM sources ORDER BY title ASC",
        )?;
        let sources = src_stmt
            .query_map([], |r| {
                let kind_str: String = r.get(1)?;
                Ok(Source {
                    id: r.get(0)?,
                    kind: SourceKind::parse(&kind_str),
                    title: r.get(2)?,
                    site_url: r.get(3)?,
                    feed_url: r.get(4)?,
                    etag: r.get(5)?,
                    last_modified: r.get(6)?,
                    backoff_until: r.get(7)?,
                    created_at: r.get(8)?,
                    updated_at: r.get(9)?,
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
                    d.summary, d.content_html, d.plain_text, d.published_at, d.created_at,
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
                r.get::<_, i64>(9)?,
                r.get::<_, i64>(10)?,
                r.get::<_, i64>(11)? != 0,
                r.get::<_, i64>(12)? != 0,
                r.get::<_, Option<i64>>(13)?,
                r.get::<_, Option<i64>>(14)?,
                r.get::<_, Option<String>>(15)?,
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
                    site_url = excluded.site_url,
                    feed_url = excluded.feed_url,
                    updated_at = excluded.updated_at",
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
                    updated_at = excluded.updated_at",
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
            tx.execute("DELETE FROM subscriptions WHERE id = ?1", [id])?;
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
            tx.execute(
                "INSERT INTO documents
                    (id, source_id, kind, canonical_url, title, author, summary, content_html, plain_text, published_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(id) DO UPDATE SET
                    title = excluded.title,
                    author = excluded.author,
                    summary = excluded.summary,
                    content_html = excluded.content_html,
                    plain_text = excluded.plain_text,
                    published_at = excluded.published_at",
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
                    published_at,
                    ts
                ],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO document_states (document_id, is_read, is_starred)
                 VALUES (?1, 0, 0)",
                [id],
            )?;

            let coords = build_coordinates(0, plain_text);
            tx.execute(
                "INSERT INTO document_coordinates (document_id, chapter_index, block_offsets_json, sentence_offsets_json)
                 VALUES (?1, 0, ?2, ?3)
                 ON CONFLICT(document_id, chapter_index) DO UPDATE SET
                    block_offsets_json = excluded.block_offsets_json,
                    sentence_offsets_json = excluded.sentence_offsets_json",
                params![
                    id,
                    serde_json::to_string(&coords.block_offsets)?,
                    serde_json::to_string(&coords.sentence_offsets)?
                ],
            )?;

            tx.execute("DELETE FROM documents_fts WHERE document_id = ?1", [id])?;
            tx.execute(
                "INSERT INTO documents_fts (document_id, title, summary, plain_text)
                 VALUES (?1, ?2, ?3, ?4)",
                params![id, title, summary, plain_text],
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
            type RawDocStateRow = (i64, i64, Option<i64>, Option<i64>, Option<String>);
            let current: Option<RawDocStateRow> = tx
                .query_row(
                    "SELECT is_read, is_starred, read_later_at, progress_observed_at, cursor_json
                     FROM document_states WHERE document_id = ?1",
                    [document_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;

            let (cur_read, cur_star, cur_later, cur_obs, cur_cursor_json) =
                current.unwrap_or((0, 0, None, None, None));

            let next_read = is_read.map(i64::from).unwrap_or(cur_read);
            let next_star = is_starred.map(i64::from).unwrap_or(cur_star);
            let next_later = match read_later {
                Some(true) => Some(cur_later.unwrap_or(ts)),
                Some(false) => None,
                None => cur_later,
            };

            // Reading position merges by last-observed clock (`progress.observedAt`),
            // supporting both forward and intentional backward page turns cleanly.
            let (next_obs, next_cursor_json) = match (progress_observed_at, cursor) {
                (Some(incoming_obs), Some(incoming_cursor)) => {
                    if cur_obs.is_none_or(|prev| *incoming_obs >= prev) {
                        (
                            Some(*incoming_obs),
                            Some(serde_json::to_string(incoming_cursor)?),
                        )
                    } else {
                        (cur_obs, cur_cursor_json)
                    }
                }
                _ => (cur_obs, cur_cursor_json),
            };

            tx.execute(
                "INSERT INTO document_states
                    (document_id, is_read, is_starred, read_later_at, progress_observed_at, cursor_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(document_id) DO UPDATE SET
                    is_read = excluded.is_read,
                    is_starred = excluded.is_starred,
                    read_later_at = excluded.read_later_at,
                    progress_observed_at = excluded.progress_observed_at,
                    cursor_json = excluded.cursor_json",
                params![
                    document_id,
                    next_read,
                    next_star,
                    next_later,
                    next_obs,
                    next_cursor_json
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
            tx.execute(
                "INSERT INTO annotations
                    (id, document_id, chapter_index, start_block, start_sentence,
                     end_block, end_sentence, quote_text, note_text, color, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)
                 ON CONFLICT(id) DO UPDATE SET
                    note_text = excluded.note_text,
                    color = excluded.color,
                    updated_at = excluded.updated_at",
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
                    ts
                ],
            )?;
        }
        DomainCommand::DeleteAnnotation { id } => {
            tx.execute("DELETE FROM annotations WHERE id = ?1", [id])?;
        }
    }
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

        // Trigram FTS5 search (Chinese >= 3 chars & English) + short CJK LIKE fallback (2 chars)
        assert_eq!(store_a.search("双栖同步", 10).unwrap().len(), 1);
        assert_eq!(store_a.search("event sourcing", 10).unwrap().len(), 1);
        assert_eq!(store_a.search("异步", 10).unwrap().len(), 1);

        let snap_before = store_a.snapshot().unwrap();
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
        assert_eq!(snap_after.documents[0].state.is_read, true);
        assert_eq!(snap_after.documents[0].state.is_starred, true);
        assert_eq!(
            snap_after.documents[0].state.cursor,
            snap_before.documents[0].state.cursor
        );

        // Sync pull from store_a -> idempotent push into store_b
        let pulled = store_a.pull_events(0, 100).unwrap();
        let store_b = UserStore::open_empty(dir.path().join("user_b.sqlite")).unwrap();
        let push1 = store_b.apply_remote_events(&pulled.events).unwrap();
        assert_eq!(push1.accepted, 6);
        let push2 = store_b.apply_remote_events(&pulled.events).unwrap();
        assert_eq!(push2.accepted, 0);
        assert_eq!(store_b.snapshot().unwrap().annotations.len(), 1);
    }
}
