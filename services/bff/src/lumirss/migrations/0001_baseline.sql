-- LumiRSS Clean Core Baseline Schema (Control Plane + Per-User Plane + FTS5)

-- ==================== CONTROL PLANE ====================

CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY,
    username TEXT NOT NULL UNIQUE COLLATE NOCASE,
    password_hash TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'member' CHECK (role IN ('owner', 'admin', 'member')),
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'paused')),
    display_name TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    password_updated_at INTEGER,
    scheme_id TEXT,
    deactivation_requested_at INTEGER
);

CREATE TABLE IF NOT EXISTS user_quotas (
    user_id TEXT PRIMARY KEY,
    caps TEXT NOT NULL DEFAULT '{}',
    updated_by TEXT,
    updated_at INTEGER NOT NULL DEFAULT 0,
    background_paused INTEGER NOT NULL DEFAULT 0,
    background_pause_reason TEXT
);

CREATE TABLE IF NOT EXISTS invite_schemes (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    ttl_hours INTEGER NOT NULL,
    initial_source_urls TEXT NOT NULL DEFAULT '[]',
    freshrss_pool_hold INTEGER NOT NULL DEFAULT 0,
    quota_note TEXT,
    created_by TEXT,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS invites (
    id TEXT PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    created_by TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'signup' CHECK (kind IN ('signup', 'recovery')),
    target_user TEXT,
    label TEXT,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_at INTEGER,
    used_by TEXT,
    revoked_at INTEGER,
    scheme_id TEXT,
    not_before INTEGER,
    held_pool_account TEXT
);
CREATE INDEX IF NOT EXISTS idx_invites_expires ON invites(expires_at);
CREATE INDEX IF NOT EXISTS idx_invites_scheme ON invites(scheme_id);

CREATE TABLE IF NOT EXISTS freshrss_pool (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    freshrss_username TEXT NOT NULL UNIQUE,
    base_url TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'ready' CHECK (state IN ('ready', 'assigned', 'held')),
    held_invite TEXT,
    assigned_user TEXT,
    assigned_at INTEGER,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS instance_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    updated_by TEXT
);

CREATE TABLE IF NOT EXISTS audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    object_type TEXT,
    object_id TEXT,
    outcome TEXT NOT NULL DEFAULT 'ok',
    detail TEXT
);
CREATE INDEX IF NOT EXISTS idx_audit_ts ON audit_log(ts);

CREATE TABLE IF NOT EXISTS token_owner_index (
    token_hash TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    purpose TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS auth_password (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    password_hash TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS auth_sessions (
    token_hash TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    user_agent TEXT,
    user_id TEXT NOT NULL DEFAULT '',
    device_label TEXT
);
CREATE INDEX IF NOT EXISTS idx_auth_sessions_expires ON auth_sessions(expires_at);
CREATE INDEX IF NOT EXISTS idx_auth_sessions_user ON auth_sessions(user_id, last_seen_at DESC);

CREATE TABLE IF NOT EXISTS login_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    device_label TEXT NOT NULL DEFAULT '',
    fingerprint TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    seen INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS ix_login_events_user_created ON login_events(user_id, created_at DESC);

CREATE TABLE IF NOT EXISTS totp_settings (
    user_id TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL DEFAULT 0,
    recovery_salt TEXT NOT NULL DEFAULT '',
    recovery_codes TEXT NOT NULL DEFAULT '[]',
    last_used_timeslice INTEGER
);

CREATE TABLE IF NOT EXISTS totp_pending_logins (
    token_hash TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_totp_pending_expires ON totp_pending_logins(expires_at);

CREATE TABLE IF NOT EXISTS webauthn_credentials (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    label TEXT NOT NULL DEFAULT '',
    public_key TEXT NOT NULL,
    sign_count INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    last_used_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_webauthn_credentials_user ON webauthn_credentials(user_id);

CREATE TABLE IF NOT EXISTS webauthn_challenges (
    challenge TEXT PRIMARY KEY,
    user_id TEXT NOT NULL DEFAULT '',
    purpose TEXT NOT NULL CHECK (purpose IN ('register', 'login')),
    expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_webauthn_challenges_expires ON webauthn_challenges(expires_at);

CREATE TABLE IF NOT EXISTS admin_step_up_tokens (
    token_hash TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    operation TEXT,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    used_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_admin_step_up_user ON admin_step_up_tokens(user_id, created_at DESC);

CREATE TABLE IF NOT EXISTS runtime_leases (
    scope TEXT PRIMARY KEY,
    owner TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    acquired_at TEXT NOT NULL
);

-- ==================== PER-USER PLANE ====================

CREATE TABLE IF NOT EXISTS lumi_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS freshrss_binding (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    base_url TEXT NOT NULL,
    username TEXT NOT NULL,
    public_url TEXT NOT NULL DEFAULT '',
    bound_at INTEGER NOT NULL,
    source TEXT NOT NULL DEFAULT 'pool'
);

CREATE TABLE IF NOT EXISTS feed_filter_rules (
    id TEXT PRIMARY KEY,
    feed_url TEXT NOT NULL,
    field TEXT NOT NULL CHECK (field IN ('title', 'author')),
    op TEXT NOT NULL CHECK (op IN ('contains', 'equals')),
    value TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);
CREATE INDEX IF NOT EXISTS idx_feed_filter_rules_feed ON feed_filter_rules(feed_url, enabled);

CREATE TABLE IF NOT EXISTS entry_extract_cache (
    entry_ref TEXT PRIMARY KEY,
    content_html TEXT NOT NULL,
    fetched_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);

CREATE TABLE IF NOT EXISTS read_later_items (
    entry_ref TEXT PRIMARY KEY,
    title TEXT NOT NULL DEFAULT '',
    feed_title TEXT NOT NULL DEFAULT '',
    feed_url TEXT,
    url TEXT,
    author TEXT,
    published_at TEXT,
    snippet TEXT,
    added_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_read_later_added ON read_later_items(added_at DESC, entry_ref DESC);

CREATE TABLE IF NOT EXISTS library_items (
    uuid TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN ('bookmark', 'clip', 'snapshot', 'api_item', 'newsletter_item', 'obsidian_note')),
    created_at TEXT NOT NULL,
    deleted_at TEXT
);
CREATE INDEX IF NOT EXISTS ix_library_items_kind ON library_items(kind, created_at);

CREATE TABLE IF NOT EXISTS library_bookmarks (
    item_uuid TEXT PRIMARY KEY REFERENCES library_items(uuid) ON DELETE CASCADE,
    item_type TEXT NOT NULL CHECK (item_type IN ('url', 'rss')),
    url TEXT,
    rss_item_ref TEXT,
    title TEXT NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    CHECK ((item_type = 'url') = (url IS NOT NULL)),
    CHECK ((item_type = 'rss') = (rss_item_ref IS NOT NULL))
);
CREATE INDEX IF NOT EXISTS ix_bookmarks_created ON library_bookmarks(created_at, item_uuid);
CREATE UNIQUE INDEX IF NOT EXISTS ux_bookmarks_rss_ref ON library_bookmarks(rss_item_ref) WHERE rss_item_ref IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS ux_bookmarks_url ON library_bookmarks(url) WHERE url IS NOT NULL;

CREATE TABLE IF NOT EXISTS library_clips (
    item_uuid TEXT PRIMARY KEY REFERENCES library_items(uuid) ON DELETE CASCADE,
    url TEXT NOT NULL,
    title TEXT NOT NULL,
    byline TEXT,
    content_html TEXT NOT NULL,
    content_text TEXT NOT NULL,
    fetched_at TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_clips_created ON library_clips(created_at);
CREATE UNIQUE INDEX IF NOT EXISTS ux_clips_url ON library_clips(url);

CREATE TABLE IF NOT EXISTS ai_profiles (
    id TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    provider TEXT NOT NULL,
    base_url TEXT NOT NULL DEFAULT '',
    model TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS ai_summaries (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    entry_ref TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    prompt_version TEXT NOT NULL,
    language TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('not_generated', 'generating', 'success', 'failed')),
    summary_text TEXT,
    failure_type TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    input_chars INTEGER,
    truncated INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX IF NOT EXISTS ai_summaries_cache_identity ON ai_summaries(
    entry_ref, content_hash, provider, model, prompt_version, language
);

CREATE TABLE IF NOT EXISTS ai_translations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    entry_ref TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    prompt_version TEXT NOT NULL,
    target_language TEXT NOT NULL,
    glossary_version TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL CHECK (status IN ('not_generated', 'generating', 'success', 'failed')),
    translated_title TEXT,
    translated_text TEXT,
    failure_type TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS ai_translations_cache_identity ON ai_translations(
    entry_ref, content_hash, provider, model, prompt_version, target_language, glossary_version
);

CREATE TABLE IF NOT EXISTS ai_translation_segments (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    entry_ref TEXT NOT NULL,
    block_index INTEGER NOT NULL,
    block_hash TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    prompt_version TEXT NOT NULL,
    target_language TEXT NOT NULL,
    glossary_version TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL CHECK (status IN ('success', 'failed')),
    translated_text TEXT,
    source_text TEXT,
    failure_type TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ai_translation_segments_entry ON ai_translation_segments(entry_ref, target_language);
CREATE UNIQUE INDEX IF NOT EXISTS ai_translation_segments_identity ON ai_translation_segments(
    entry_ref, block_index, block_hash, provider, model, prompt_version, target_language, glossary_version
);

CREATE TABLE IF NOT EXISTS backup_jobs (
    id TEXT PRIMARY KEY,
    type TEXT NOT NULL CHECK (type IN ('full', 'safety', 'restore')),
    status TEXT NOT NULL CHECK (status IN ('queued', 'running', 'succeeded', 'failed', 'interrupted')),
    stage TEXT,
    target TEXT,
    created_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT,
    summary TEXT,
    safe_error TEXT
);
CREATE INDEX IF NOT EXISTS backup_jobs_created_at ON backup_jobs(created_at);

CREATE TABLE IF NOT EXISTS search_entries (
    id INTEGER PRIMARY KEY,
    item_id TEXT UNIQUE NOT NULL,
    entry_ref TEXT UNIQUE NOT NULL,
    feed_url TEXT NOT NULL,
    feed_title TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    author TEXT NOT NULL DEFAULT '',
    url TEXT NOT NULL DEFAULT '',
    content_text TEXT NOT NULL DEFAULT '',
    published_at TEXT NOT NULL,
    read INTEGER NOT NULL DEFAULT 0,
    starred INTEGER NOT NULL DEFAULT 0,
    fetched_at INTEGER NOT NULL,
    content_max_len INTEGER NOT NULL DEFAULT 0,
    content_hash TEXT NOT NULL DEFAULT '',
    time_flags INTEGER NOT NULL DEFAULT 0,
    crawled_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_search_entries_feed ON search_entries(feed_url);
CREATE INDEX IF NOT EXISTS idx_search_entries_published ON search_entries(published_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_search_entries_starred ON search_entries(starred, published_at DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS search_entries_fts USING fts5(
    title,
    content_text,
    author,
    content='search_entries',
    content_rowid='id',
    tokenize='trigram'
);

CREATE TRIGGER IF NOT EXISTS trg_search_entries_ai AFTER INSERT ON search_entries BEGIN
    INSERT INTO search_entries_fts(rowid, title, content_text, author)
    VALUES (new.id, new.title, new.content_text, new.author);
END;

CREATE TRIGGER IF NOT EXISTS trg_search_entries_ad AFTER DELETE ON search_entries BEGIN
    INSERT INTO search_entries_fts(search_entries_fts, rowid, title, content_text, author)
    VALUES ('delete', old.id, old.title, old.content_text, old.author);
END;

CREATE TRIGGER IF NOT EXISTS trg_search_entries_au AFTER UPDATE OF title, content_text, author ON search_entries BEGIN
    INSERT INTO search_entries_fts(search_entries_fts, rowid, title, content_text, author)
    VALUES ('delete', old.id, old.title, old.content_text, old.author);
    INSERT INTO search_entries_fts(rowid, title, content_text, author)
    VALUES (new.id, new.title, new.content_text, new.author);
END;

CREATE TABLE IF NOT EXISTS search_feeds (
    feed_url TEXT PRIMARY KEY,
    feed_title TEXT NOT NULL DEFAULT '',
    category_id TEXT,
    refreshed_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS search_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS search_library (
    ref TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL DEFAULT '',
    url TEXT,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_search_library_updated ON search_library(updated_at DESC, ref DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS search_library_fts USING fts5(
    title,
    body,
    url,
    content='search_library',
    content_rowid='rowid',
    tokenize='trigram'
);

CREATE TRIGGER IF NOT EXISTS trg_search_library_ai AFTER INSERT ON search_library BEGIN
    INSERT INTO search_library_fts(rowid, title, body, url)
    VALUES (new.rowid, new.title, new.body, COALESCE(new.url, ''));
END;

CREATE TRIGGER IF NOT EXISTS trg_search_library_ad AFTER DELETE ON search_library BEGIN
    INSERT INTO search_library_fts(search_library_fts, rowid, title, body, url)
    VALUES ('delete', old.rowid, old.title, old.body, COALESCE(old.url, ''));
END;

CREATE TRIGGER IF NOT EXISTS trg_search_library_au AFTER UPDATE ON search_library BEGIN
    INSERT INTO search_library_fts(search_library_fts, rowid, title, body, url)
    VALUES ('delete', old.rowid, old.title, old.body, COALESCE(old.url, ''));
    INSERT INTO search_library_fts(rowid, title, body, url)
    VALUES (new.rowid, new.title, new.body, COALESCE(new.url, ''));
END;
