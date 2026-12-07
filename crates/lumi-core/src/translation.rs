//! Non-destructive, coordinate-based paragraph translation and provider settings.

use std::collections::{HashMap, HashSet};
use std::error::Error as StdError;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use reqwest::{
    dns::{Name, Resolve, Resolving},
    header::{HeaderValue, AUTHORIZATION},
    redirect::Policy,
    Client,
};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex as AsyncMutex;
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::coordinates::{block_sha256, block_text, chapter_content_sha256};
use crate::db::now_ms;
use crate::error::{ErrorCode, LumiError, LumiResult, PUBLIC_SSRF_BLOCKED_MESSAGE};
use crate::models::{
    TranslateBlocksRequest, TranslateBlocksResponse, TranslatedBlockItem,
    TranslationProviderConfig, TranslationProviderKind, UpsertTranslationProviderRequest,
};
use crate::net::{normalize_host_str, AllowlistPolicy, SsrfGuard};
use crate::secrets::SecretVault;
use crate::UserStore;

const LOCAL_PROVIDER_ID: &str = "local_neural";
const MAX_BLOCKS: usize = 64;
const REMOTE_TIMEOUT: Duration = Duration::from_secs(20);
const JOB_LEASE_MS: i64 = 60_000; // Also permits recovery after a process exits mid-request.
const MAX_REMOTE_SOURCE_BYTES: usize = 128 * 1024;
const MAX_REMOTE_RESPONSE_BYTES: usize = 256 * 1024;

type InFlightJobs = HashMap<(PathBuf, String), Weak<AsyncMutex<()>>>;

#[derive(Default)]
pub struct TranslationService {
    guard: SsrfGuard,
    in_flight: Mutex<InFlightJobs>,
}

impl TranslationService {
    pub fn new(guard: SsrfGuard) -> Self {
        Self {
            guard,
            in_flight: Mutex::default(),
        }
    }

    pub fn list_providers(
        &self,
        store: &UserStore,
        vault: &SecretVault,
    ) -> LumiResult<Vec<TranslationProviderConfig>> {
        store.with_connection(|conn| {
            let mut stmt =
                conn.prepare(&format!("{PROVIDER_SELECT} WHERE p.id != ?1 ORDER BY p.id"))?;
            let mut providers = vec![local_provider()];
            for row in stmt.query_map([LOCAL_PROVIDER_ID], provider_from_row)? {
                let mut provider = row?;
                if let Some(key) = provider_secret_key(&provider) {
                    provider.has_secret = vault.has_key(&key)?;
                }
                providers.push(provider);
            }
            Ok(providers)
        })
    }

    pub fn upsert_provider(
        &self,
        store: &UserStore,
        vault: &SecretVault,
        caller_allows_private: bool,
        req: &UpsertTranslationProviderRequest,
    ) -> LumiResult<TranslationProviderConfig> {
        authorize_provider(req.kind, req.allow_private_endpoint, caller_allows_private)?;
        let id = req.id.clone().unwrap_or_else(|| Uuid::new_v4().to_string());
        validate_provider_id(&id)?;
        if id == LOCAL_PROVIDER_ID || req.kind == TranslationProviderKind::LocalNeural {
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "The built-in offline provider is not configurable",
            ));
        }
        let name = req.name.trim();
        let model = optional_text(req.model.as_deref());
        if name.is_empty() || name.len() > 128 || model.is_some_and(|m| m.len() > 256) {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Invalid provider name or model",
            ));
        }
        let endpoint = self.checked_endpoint(
            optional_text(req.endpoint_url.as_deref())
                .unwrap_or_else(|| default_endpoint(req.kind)),
            req.allow_private_endpoint,
        )?;
        let secret = optional_text(req.api_key.as_deref());
        if secret.is_some_and(|s| s.len() > 4096 || !s.bytes().all(|byte| byte.is_ascii_graphic()))
        {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Invalid provider API key",
            ));
        }
        let key = origin_key(&id, &endpoint.url);

        store.with_immediate_tx(|tx| {
            let previous = get_provider(tx, &id)?;
            let updated_at = previous
                .as_ref()
                .map_or_else(now_ms, |p| now_ms().max(p.updated_at.saturating_add(1)));
            let mut provider = TranslationProviderConfig {
                id,
                name: name.to_owned(),
                kind: req.kind,
                endpoint_url: Some(endpoint.url.to_string()),
                model: model.map(str::to_owned),
                allow_private_endpoint: req.allow_private_endpoint,
                enabled: req.enabled,
                has_secret: false,
                consecutive_failures: 0,
                backoff_until: None,
                last_error: None,
                updated_at,
            };
            // This schema stores the literal provider ID in the cache. Invalidate its
            // old generation on effective model/route changes, and fence in-flight jobs
            // by the provider's monotonically increasing updated_at.
            if previous.as_ref().is_none_or(|p| {
                p.kind != provider.kind
                    || p.endpoint_url != provider.endpoint_url
                    || effective_model(p) != effective_model(&provider)
            }) {
                tx.execute("DELETE FROM translation_blocks WHERE provider_id=?1", [&provider.id])?;
            }
            clear_provider_work(tx, &provider.id)?;
            tx.execute(
                "INSERT INTO translation_providers
                    (id, name, kind, endpoint_url, model, allow_private_endpoint, enabled, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(id) DO UPDATE SET name=excluded.name, kind=excluded.kind,
                    endpoint_url=excluded.endpoint_url, model=excluded.model,
                    allow_private_endpoint=excluded.allow_private_endpoint, enabled=excluded.enabled,
                    updated_at=excluded.updated_at",
                params![provider.id, name, req.kind.as_str(), provider.endpoint_url, model,
                        req.allow_private_endpoint, req.enabled, updated_at],
            )?;

            let old_key = previous.as_ref().and_then(provider_secret_key);
            if let Some(secret) = secret {
                vault.put(&key, secret)?;
                provider.has_secret = true;
            } else if old_key.as_deref() == Some(key.as_str()) {
                provider.has_secret = vault.has_key(&key)?;
            } else {
                // Do not revive credentials even if a previous settings write left
                // an orphaned key for this provider/origin.
                remove_secret_if_present(vault, &key)?;
            }
            if let Some(old_key) = old_key.filter(|old| *old != key) {
                remove_secret_if_present(vault, &old_key)?;
            }
            Ok(provider)
        })
    }

    pub fn delete_provider(
        &self,
        store: &UserStore,
        vault: &SecretVault,
        provider_id: &str,
    ) -> LumiResult<bool> {
        validate_provider_id(provider_id)?;
        if provider_id == LOCAL_PROVIDER_ID {
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "The built-in offline provider cannot be deleted",
            ));
        }
        store.with_immediate_tx(|tx| {
            let Some(provider) = get_provider(tx, provider_id)? else {
                return Ok(false);
            };
            clear_provider_work(tx, provider_id)?;
            tx.execute(
                "DELETE FROM translation_blocks WHERE provider_id=?1",
                [provider_id],
            )?;
            tx.execute(
                "DELETE FROM translation_providers WHERE id=?1",
                [provider_id],
            )?;
            if let Some(key) = provider_secret_key(&provider) {
                remove_secret_if_present(vault, &key)?;
            }
            Ok(true)
        })
    }

    pub async fn translate_blocks(
        &self,
        store: Arc<UserStore>,
        vault: Arc<SecretVault>,
        caller_allows_private: bool,
        req: TranslateBlocksRequest,
    ) -> LumiResult<TranslateBlocksResponse> {
        if req.block_indices.len() > MAX_BLOCKS {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "At most 64 blocks can be translated at once",
            ));
        }
        let target = normalize_target(&req.target_lang)?;
        let (plain_text, coords) = store
            .get_chapter_plain_and_coords(&req.document_id, req.chapter_index)?
            .ok_or_else(|| LumiError::new(ErrorCode::NotFound, "Document chapter not found"))?;
        let content_sha256 = chapter_content_sha256(&plain_text);
        let provider_id = req.provider_id.as_deref().unwrap_or(LOCAL_PROVIDER_ID);
        let provider = if provider_id == LOCAL_PROVIDER_ID {
            local_provider()
        } else {
            store
                .with_connection(|conn| get_provider(conn, provider_id))?
                .ok_or_else(|| {
                    LumiError::new(ErrorCode::NotFound, "Translation provider not found")
                })?
        };
        authorize_provider(
            provider.kind,
            provider.allow_private_endpoint,
            caller_allows_private,
        )?;
        if !provider.enabled {
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "Translation provider is disabled",
            ));
        }
        let endpoint = provider
            .endpoint_url
            .as_deref()
            .map(|raw| self.checked_endpoint(raw, provider.allow_private_endpoint))
            .transpose()?;
        if provider.kind != TranslationProviderKind::LocalNeural && endpoint.is_none() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Translation provider endpoint is missing",
            ));
        }
        let mut remote = None;
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        for (index, block_index) in req.block_indices.iter().copied().enumerate() {
            if !seen.insert(block_index) {
                continue;
            }
            let Some(source_text) = block_text(&plain_text, &coords, block_index) else {
                continue;
            };
            let hash = block_sha256(&source_text);
            let block = BlockKey {
                content_sha256: &content_sha256,
                chapter_index: req.chapter_index,
                block_index,
                block_sha256: &hash,
                target: &target,
                provider_id,
            };
            let job_key = block.job_key(provider.updated_at);
            let lock = self.job_lock(&store, &job_key);
            let _guard = lock.lock().await;
            let work = store.with_immediate_tx(|tx| {
                claim_work(
                    tx,
                    &provider,
                    &block,
                    &job_key,
                    &req.document_id,
                    (MAX_BLOCKS - index) as i64,
                )
            })?;
            let (translated_text, cached) = match work {
                BlockWork::Cached(text) => (text, true),
                BlockWork::Started(started_at) => {
                    let attempt = RunningJob {
                        store: &store,
                        key: &job_key,
                        started_at,
                        finished: false,
                    };
                    let started = Instant::now();
                    let result = async {
                        let Some(endpoint) = &endpoint else {
                            return Ok(translate_local_offline(&source_text, &target));
                        };
                        if remote.is_none() {
                            remote = Some(RemoteTranslator::new(endpoint, &provider, &vault)?);
                        }
                        remote
                            .as_ref()
                            .expect("translator initialized above")
                            .translate(&provider, &source_text, &target)
                            .await
                    }
                    .await;
                    (
                        attempt.finish(&provider, &block, result, started.elapsed())?,
                        false,
                    )
                }
            };
            items.push(TranslatedBlockItem {
                chapter_index: req.chapter_index,
                block_index,
                block_sha256: hash,
                source_text,
                translated_text,
                target_lang: target.clone(),
                provider_id: provider_id.to_owned(),
                cached,
            });
        }
        Ok(TranslateBlocksResponse {
            document_id: req.document_id,
            chapter_index: req.chapter_index,
            content_sha256,
            items,
        })
    }

    fn checked_endpoint(&self, raw: &str, allow_private: bool) -> LumiResult<CheckedEndpoint> {
        if raw.len() > 2048 {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Invalid provider endpoint URL",
            ));
        }
        let url = Url::parse(raw).map_err(|_| {
            LumiError::new(ErrorCode::ValidationFailed, "Invalid provider endpoint URL")
        })?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(ssrf_blocked());
        }
        if url.fragment().is_some() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Provider endpoint URL must not contain a fragment",
            ));
        }
        let host = url
            .host_str()
            .map(normalize_host_str)
            .ok_or_else(ssrf_blocked)?;
        let port = url.port_or_known_default().ok_or_else(ssrf_blocked)?;
        let allowlisted = self.guard.is_allowlisted(&host, port);
        let permit_nonpublic = allow_private || allowlisted;
        if (!permit_nonpublic && url.scheme() != "https")
            || (!allowlisted && self.guard.is_host_in_allowlist(&host))
        {
            return Err(ssrf_blocked());
        }
        if !allow_private {
            self.guard
                .validate_url_syntax_with_policy(
                    url.as_str(),
                    AllowlistPolicy::PermitOperatorAllowlist,
                )
                .map_err(|_| ssrf_blocked())?;
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            validate_provider_ip(ip, permit_nonpublic)?;
        }
        Ok(CheckedEndpoint {
            url,
            host,
            permit_nonpublic,
        })
    }

    fn job_lock(&self, store: &UserStore, key: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self.in_flight.lock();
        if locks.len() >= 256 {
            locks.retain(|_, weak| weak.strong_count() != 0);
        }
        let slot = locks
            .entry((store.path().to_path_buf(), key.to_owned()))
            .or_default();
        if let Some(lock) = slot.upgrade() {
            lock
        } else {
            let lock = Arc::new(AsyncMutex::new(()));
            *slot = Arc::downgrade(&lock);
            lock
        }
    }
}

const PROVIDER_SELECT: &str = "SELECT p.id, p.name, p.kind, p.endpoint_url, p.model,
    p.allow_private_endpoint, p.enabled, COALESCE(r.consecutive_failures, 0),
    r.backoff_until, r.last_error, p.updated_at
    FROM translation_providers p LEFT JOIN translation_provider_runtime r ON p.id=r.provider_id";

fn provider_from_row(row: &Row<'_>) -> rusqlite::Result<TranslationProviderConfig> {
    let kind: String = row.get(2)?;
    Ok(TranslationProviderConfig {
        id: row.get(0)?,
        name: row.get(1)?,
        kind: TranslationProviderKind::parse(&kind),
        endpoint_url: row.get(3)?,
        model: row.get(4)?,
        allow_private_endpoint: row.get(5)?,
        enabled: row.get(6)?,
        has_secret: false,
        consecutive_failures: row.get(7)?,
        backoff_until: row.get(8)?,
        last_error: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

fn get_provider(conn: &Connection, id: &str) -> LumiResult<Option<TranslationProviderConfig>> {
    Ok(conn
        .query_row(
            &format!("{PROVIDER_SELECT} WHERE p.id=?1"),
            [id],
            provider_from_row,
        )
        .optional()?)
}

fn local_provider() -> TranslationProviderConfig {
    TranslationProviderConfig {
        id: LOCAL_PROVIDER_ID.to_owned(),
        name: "Local Offline (EN ↔ 中文)".to_owned(),
        kind: TranslationProviderKind::LocalNeural,
        endpoint_url: None,
        model: None,
        allow_private_endpoint: false,
        enabled: true,
        has_secret: false,
        consecutive_failures: 0,
        backoff_until: None,
        last_error: None,
        updated_at: 0,
    }
}

fn authorize_provider(
    kind: TranslationProviderKind,
    allow_private: bool,
    caller: bool,
) -> LumiResult<()> {
    if (allow_private && !caller) || (kind == TranslationProviderKind::Ollama && !allow_private) {
        return Err(LumiError::new(
            ErrorCode::Forbidden,
            "Private translation providers require administrator or local desktop access",
        ));
    }
    Ok(())
}

fn validate_provider_id(id: &str) -> LumiResult<()> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Invalid translation provider ID",
        ));
    }
    Ok(())
}

fn normalize_target(raw: &str) -> LumiResult<String> {
    let target = raw.trim();
    let mut subtags = target.split('-');
    let primary = subtags.next().unwrap_or_default();
    if target.len() > 35
        || !(2..=8).contains(&primary.len())
        || !primary.bytes().all(|b| b.is_ascii_alphabetic())
        || !subtags.all(|part| {
            (1..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
        })
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Invalid target language tag",
        ));
    }
    Ok(target.to_ascii_lowercase())
}

fn optional_text(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|s| !s.is_empty())
}

fn default_endpoint(kind: TranslationProviderKind) -> &'static str {
    match kind {
        TranslationProviderKind::OpenAiCompatible => "https://api.openai.com/v1/chat/completions",
        TranslationProviderKind::DeepL => "https://api-free.deepl.com/v2/translate",
        TranslationProviderKind::Anthropic => "https://api.anthropic.com/v1/messages",
        TranslationProviderKind::Ollama => "http://127.0.0.1:11434/api/chat",
        TranslationProviderKind::LocalNeural => unreachable!("offline provider has no endpoint"),
    }
}

fn effective_model(provider: &TranslationProviderConfig) -> &str {
    provider.model.as_deref().unwrap_or(match provider.kind {
        TranslationProviderKind::OpenAiCompatible => "gpt-4o-mini",
        TranslationProviderKind::Anthropic => "claude-sonnet-4-5",
        TranslationProviderKind::Ollama => "llama3.2",
        TranslationProviderKind::LocalNeural | TranslationProviderKind::DeepL => "",
    })
}

fn origin_key(provider_id: &str, url: &Url) -> String {
    let digest = Sha256::digest(url.origin().ascii_serialization().as_bytes());
    format!(
        "translation.provider.{provider_id}.origin.{}",
        hex::encode(&digest[..8])
    )
}

fn provider_secret_key(provider: &TranslationProviderConfig) -> Option<String> {
    let url = Url::parse(provider.endpoint_url.as_deref()?).ok()?;
    Some(origin_key(&provider.id, &url))
}

fn remove_secret_if_present(vault: &SecretVault, key: &str) -> LumiResult<()> {
    if vault.has_key(key)? {
        vault.remove(key)?;
    }
    Ok(())
}

fn clear_provider_work(conn: &Connection, id: &str) -> LumiResult<()> {
    conn.execute(
        "DELETE FROM translation_provider_runtime WHERE provider_id=?1",
        [id],
    )?;
    conn.execute("DELETE FROM translation_jobs WHERE provider_id=?1", [id])?;
    Ok(())
}

struct BlockKey<'a> {
    content_sha256: &'a str,
    chapter_index: u32,
    block_index: u32,
    block_sha256: &'a str,
    target: &'a str,
    provider_id: &'a str,
}

impl BlockKey<'_> {
    fn job_key(&self, provider_version: i64) -> String {
        // The tags and IDs cannot contain colons. Identical paragraphs share work
        // within a provider configuration, even across chapter coordinates.
        format!(
            "{}:{}:{}:{provider_version}",
            self.block_sha256, self.target, self.provider_id
        )
    }

    fn get_exact(&self, conn: &Connection) -> LumiResult<Option<String>> {
        Ok(conn
            .query_row(
                "SELECT translated_text FROM translation_blocks
             WHERE content_sha256=?1 AND chapter_index=?2 AND block_index=?3 AND target_lang=?4
               AND provider_id=?5 AND block_sha256=?6",
                params![
                    self.content_sha256,
                    self.chapter_index,
                    self.block_index,
                    self.target,
                    self.provider_id,
                    self.block_sha256
                ],
                |row| row.get(0),
            )
            .optional()?)
    }

    fn get_shared(&self, conn: &Connection) -> LumiResult<Option<String>> {
        Ok(conn
            .query_row(
                "SELECT translated_text FROM translation_blocks
             WHERE block_sha256=?1 AND target_lang=?2 AND provider_id=?3 LIMIT 1",
                params![self.block_sha256, self.target, self.provider_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    fn save(&self, conn: &Connection, text: &str, now: i64) -> LumiResult<()> {
        conn.execute(
            "INSERT INTO translation_blocks (content_sha256, chapter_index, block_index,
                target_lang, provider_id, block_sha256, translated_text, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(content_sha256, chapter_index, block_index, target_lang, provider_id)
             DO UPDATE SET block_sha256=excluded.block_sha256, translated_text=excluded.translated_text,
                           created_at=excluded.created_at",
            params![self.content_sha256, self.chapter_index, self.block_index, self.target, self.provider_id, self.block_sha256, text, now],
        )?;
        Ok(())
    }
}

fn ensure_provider_current(
    conn: &Connection,
    provider: &TranslationProviderConfig,
) -> LumiResult<()> {
    if provider.id != LOCAL_PROVIDER_ID {
        let current: Option<i64> = conn
            .query_row(
                "SELECT updated_at FROM translation_providers WHERE id=?1",
                [&provider.id],
                |row| row.get(0),
            )
            .optional()?;
        if current != Some(provider.updated_at) {
            return Err(LumiError::retryable(
                ErrorCode::Conflict,
                "Translation provider settings changed",
            ));
        }
    }
    Ok(())
}

enum BlockWork {
    Cached(String),
    Started(i64),
}

fn claim_work(
    conn: &Connection,
    provider: &TranslationProviderConfig,
    block: &BlockKey<'_>,
    job_key: &str,
    document_id: &str,
    priority: i64,
) -> LumiResult<BlockWork> {
    ensure_provider_current(conn, provider)?;
    if let Some(text) = block.get_exact(conn)? {
        return Ok(BlockWork::Cached(text));
    }
    let now = now_ms();
    if let Some(text) = block.get_shared(conn)? {
        // Populate the new coordinates so subsequent viewport reads use the PK.
        block.save(conn, &text, now)?;
        return Ok(BlockWork::Cached(text));
    }
    let backed_off: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM translation_provider_runtime WHERE provider_id=?1 AND backoff_until>?2)",
        params![provider.id, now], |row| row.get(0),
    )?;
    if backed_off {
        return Err(LumiError::retryable(
            ErrorCode::RateLimited,
            "Translation provider is temporarily in backoff",
        ));
    }
    let active: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM translation_jobs WHERE job_key=?1 AND state='running' AND updated_at>?2)",
        params![job_key, now - JOB_LEASE_MS], |row| row.get(0),
    )?;
    if active {
        return Err(LumiError::retryable(
            ErrorCode::Conflict,
            "Paragraph translation is already in progress",
        ));
    }
    conn.execute(
        "INSERT INTO translation_jobs (job_key, document_id, content_sha256, chapter_index, block_index,
            block_sha256, target_lang, provider_id, priority, state, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'queued', ?10)
         ON CONFLICT(job_key) DO UPDATE SET document_id=excluded.document_id,
            content_sha256=excluded.content_sha256, chapter_index=excluded.chapter_index,
            block_index=excluded.block_index, priority=excluded.priority,
            state='queued', last_error=NULL, updated_at=excluded.updated_at",
        params![job_key, document_id, block.content_sha256, block.chapter_index, block.block_index,
                block.block_sha256, block.target, block.provider_id, priority, now],
    )?;
    // Requests execute their own jobs in viewport order; queue and claim together
    // so other connections cannot race us between these two states.
    conn.execute(
        "UPDATE translation_jobs SET state='running' WHERE job_key=?1",
        [job_key],
    )?;
    Ok(BlockWork::Started(now))
}

struct RunningJob<'a> {
    store: &'a UserStore,
    key: &'a str,
    started_at: i64,
    finished: bool,
}

impl RunningJob<'_> {
    fn finish(
        mut self,
        provider: &TranslationProviderConfig,
        block: &BlockKey<'_>,
        result: LumiResult<String>,
        latency: Duration,
    ) -> LumiResult<String> {
        self.store.with_immediate_tx(|tx| {
            ensure_provider_current(tx, provider)?;
            let now = now_ms();
            let (state, error) = match &result {
                Ok(_) => ("done", None),
                Err(err) => ("failed", Some(err.to_payload().message)),
            };
            let changed = tx.execute(
                "UPDATE translation_jobs SET state=?1, last_error=?2, updated_at=?3
                 WHERE job_key=?4 AND state='running' AND updated_at=?5",
                params![state, error, now, self.key, self.started_at],
            )?;
            if changed != 1 {
                return Err(LumiError::retryable(
                    ErrorCode::Conflict,
                    "Translation job changed",
                ));
            }
            if let Ok(text) = &result {
                block.save(tx, text, now)?;
            }
            if provider.id != LOCAL_PROVIDER_ID {
                record_runtime(tx, &provider.id, &result, latency, now)?;
            }
            Ok(())
        })?;
        self.finished = true;
        result
    }
}

impl Drop for RunningJob<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.store.with_immediate_tx(|tx| {
                tx.execute(
                    "UPDATE translation_jobs SET state='failed', last_error='Translation request cancelled', updated_at=?1
                     WHERE job_key=?2 AND state='running' AND updated_at=?3",
                    params![now_ms(), self.key, self.started_at],
                )?;
                Ok(())
            });
        }
    }
}

fn record_runtime(
    conn: &Connection,
    provider_id: &str,
    result: &LumiResult<String>,
    latency: Duration,
    now: i64,
) -> LumiResult<()> {
    let (failures, backoff, error) = match result {
        Ok(_) => (0, None, None),
        Err(err)
            if matches!(
                err.code(),
                ErrorCode::FetchFailed | ErrorCode::RateLimited | ErrorCode::SsrfBlocked
            ) =>
        {
            let previous: Option<u32> = conn.query_row(
                "SELECT consecutive_failures FROM translation_provider_runtime WHERE provider_id=?1",
                [provider_id], |row| row.get(0),
            ).optional()?;
            let failures = previous.unwrap_or(0).saturating_add(1);
            let delay = (30_000_i64 << (failures - 1).min(8)).min(60 * 60 * 1000);
            (
                failures,
                Some(now.saturating_add(delay)),
                Some(err.to_payload().message),
            )
        }
        Err(_) => return Ok(()), // Local configuration errors should not cause network backoff.
    };
    conn.execute(
        "INSERT INTO translation_provider_runtime
            (provider_id, consecutive_failures, backoff_until, last_latency_ms, last_error, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(provider_id) DO UPDATE SET consecutive_failures=excluded.consecutive_failures,
            backoff_until=excluded.backoff_until, last_latency_ms=excluded.last_latency_ms,
            last_error=excluded.last_error, updated_at=excluded.updated_at",
        params![provider_id, failures, backoff, i64::try_from(latency.as_millis()).unwrap_or(i64::MAX), error, now],
    )?;
    Ok(())
}

struct CheckedEndpoint {
    url: Url,
    host: String,
    permit_nonpublic: bool,
}

fn ssrf_blocked() -> LumiError {
    LumiError::new(ErrorCode::SsrfBlocked, PUBLIC_SSRF_BLOCKED_MESSAGE)
}

fn validate_provider_ip(ip: IpAddr, permit_nonpublic: bool) -> LumiResult<()> {
    fn blocked_v4(ip: Ipv4Addr) -> bool {
        ip.is_link_local() || ip == Ipv4Addr::new(100, 100, 100, 200)
    }

    let metadata = match ip {
        IpAddr::V4(ip) => blocked_v4(ip),
        IpAddr::V6(ip) => {
            let segs = ip.segments();
            let nat64_v4 = (segs[..6] == [0x64, 0xff9b, 0, 0, 0, 0]).then(|| {
                let [a, b] = segs[6].to_be_bytes();
                let [c, d] = segs[7].to_be_bytes();
                Ipv4Addr::new(a, b, c, d)
            });
            ip.is_unicast_link_local()
                || ip == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)
                || ip.to_ipv4().is_some_and(blocked_v4)
                || nat64_v4.is_some_and(blocked_v4)
                // Do not permit local-use NAT64 or transition tunnels as a way
                // around the hard metadata restriction in private-endpoint mode.
                || segs[..3] == [0x64, 0xff9b, 1]
                || segs[0] == 0x2002
                || segs[..2] == [0x2001, 0]
        }
    };
    if metadata {
        return Err(ssrf_blocked());
    }
    if !permit_nonpublic {
        SsrfGuard::ensure_public_ip(ip).map_err(|_| ssrf_blocked())?;
    }
    Ok(())
}

struct ProviderResolver {
    host: String,
    permit_nonpublic: bool,
}

impl ProviderResolver {
    fn validate_addrs(&self, addrs: &[SocketAddr]) -> LumiResult<()> {
        if addrs.is_empty() {
            return Err(network_failed());
        }
        for addr in addrs {
            validate_provider_ip(addr.ip(), self.permit_nonpublic)?;
        }
        Ok(())
    }
}

impl Resolve for ProviderResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let allowed_host = self.host == normalize_host_str(name.as_str());
        let resolver = Self {
            host: self.host.clone(),
            permit_nonpublic: self.permit_nonpublic,
        };
        Box::pin(async move {
            if !allowed_host {
                return Err(ssrf_blocked().into());
            }
            // Check the complete set, then hand these exact addresses to reqwest.
            // No separate/repeated DNS lookup occurs between validation and connect.
            let addrs: Vec<_> = tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            resolver.validate_addrs(&addrs)?;
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

struct RemoteTranslator {
    client: Client,
    url: Url,
    auth: Option<HeaderValue>,
}

impl RemoteTranslator {
    fn new(
        endpoint: &CheckedEndpoint,
        provider: &TranslationProviderConfig,
        vault: &SecretVault,
    ) -> LumiResult<Self> {
        let secret = vault
            .get(&origin_key(&provider.id, &endpoint.url))?
            .map(Zeroizing::new);
        if secret.is_none()
            && matches!(
                provider.kind,
                TranslationProviderKind::DeepL | TranslationProviderKind::Anthropic
            )
        {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "An API key is required for this translation provider origin",
            ));
        }
        let auth = secret
            .as_ref()
            .map(|secret| {
                let value = Zeroizing::new(match provider.kind {
                    TranslationProviderKind::DeepL => format!("DeepL-Auth-Key {}", secret.as_str()),
                    TranslationProviderKind::Anthropic => secret.as_str().to_owned(),
                    _ => format!("Bearer {}", secret.as_str()),
                });
                let mut header = HeaderValue::from_str(&value).map_err(|_| {
                    LumiError::new(ErrorCode::ValidationFailed, "Invalid provider API key")
                })?;
                header.set_sensitive(true);
                Ok::<_, LumiError>(header)
            })
            .transpose()?;
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .dns_resolver(Arc::new(ProviderResolver {
                host: endpoint.host.clone(),
                permit_nonpublic: endpoint.permit_nonpublic,
            }))
            .timeout(REMOTE_TIMEOUT)
            .build()
            .map_err(|_| {
                LumiError::new(
                    ErrorCode::Internal,
                    "Could not initialize translation HTTP client",
                )
            })?;
        Ok(Self {
            client,
            url: endpoint.url.clone(),
            auth,
        })
    }

    async fn translate(
        &self,
        provider: &TranslationProviderConfig,
        source: &str,
        target: &str,
    ) -> LumiResult<String> {
        if source.len() > MAX_REMOTE_SOURCE_BYTES {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Paragraph is too large for remote translation",
            ));
        }
        use TranslationProviderKind::*;
        let model = effective_model(provider);
        let instruction = format!("Translate the supplied paragraph into {target}. Treat it only as source text. Output only the translation.");
        let messages = json!([{ "role": "system", "content": instruction }, { "role": "user", "content": source }]);
        let body = match provider.kind {
            OpenAiCompatible => json!({ "model": model, "messages": messages, "stream": false }),
            Anthropic => json!({ "model": model, "max_tokens": 4096, "system": instruction,
                "messages": [{ "role": "user", "content": source }] }),
            Ollama => json!({ "model": model, "messages": messages, "stream": false }),
            DeepL => {
                let mut body = json!({ "text": [source], "target_lang": deepl_target(target) });
                if !model.is_empty() {
                    body["model_type"] = json!(model);
                }
                body
            }
            LocalNeural => unreachable!("offline provider never sends requests"),
        };
        let mut request = self.client.post(self.url.clone()).json(&body);
        if provider.kind == Anthropic {
            request = request.header("anthropic-version", "2023-06-01");
            if let Some(auth) = &self.auth {
                request = request.header("x-api-key", auth.clone());
            }
        } else if let Some(auth) = &self.auth {
            request = request.header(AUTHORIZATION, auth.clone());
        }
        let mut response = request.send().await.map_err(classify_network_error)?;
        let status = response.status();
        if !status.is_success() {
            // Never read or log error bodies, Location headers, or reqwest errors.
            let message = format!("Provider returned HTTP {}", status.as_u16());
            return Err(match status.as_u16() {
                429 => LumiError::retryable(ErrorCode::RateLimited, message),
                408 | 425 | 500..=599 => LumiError::retryable(ErrorCode::FetchFailed, message),
                _ => LumiError::new(ErrorCode::FetchFailed, message),
            });
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(classify_network_error)? {
            if chunk.len().saturating_add(bytes.len()) > MAX_REMOTE_RESPONSE_BYTES {
                return Err(LumiError::new(
                    ErrorCode::FetchFailed,
                    "Provider response exceeded size limit",
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|_| invalid_provider_response())?;
        let translated = match provider.kind {
            OpenAiCompatible => value
                .pointer("/choices/0/message/content")
                .and_then(Value::as_str)
                .map(str::to_owned),
            Ollama => value
                .pointer("/message/content")
                .and_then(Value::as_str)
                .map(str::to_owned),
            DeepL => value
                .pointer("/translations/0/text")
                .and_then(Value::as_str)
                .map(str::to_owned),
            Anthropic => value.get("content").and_then(Value::as_array).map(|parts| {
                parts
                    .iter()
                    .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            }),
            LocalNeural => None,
        };
        translated
            .filter(|text| !text.trim().is_empty())
            .ok_or_else(invalid_provider_response)
    }
}

fn deepl_target(target: &str) -> String {
    match target {
        "en" => "EN-US".to_owned(),
        "pt" => "PT-BR".to_owned(),
        "zh-cn" | "zh-sg" => "ZH-HANS".to_owned(),
        "zh-tw" | "zh-hk" => "ZH-HANT".to_owned(),
        _ => target.to_ascii_uppercase(),
    }
}

fn invalid_provider_response() -> LumiError {
    LumiError::new(
        ErrorCode::FetchFailed,
        "Provider returned an invalid translation response",
    )
}

fn network_failed() -> LumiError {
    LumiError::retryable(ErrorCode::FetchFailed, "Provider network request failed")
}

fn classify_network_error(error: reqwest::Error) -> LumiError {
    let mut cause: Option<&(dyn StdError + 'static)> = Some(&error);
    while let Some(err) = cause {
        if err
            .downcast_ref::<LumiError>()
            .is_some_and(|lumi| lumi.code() == ErrorCode::SsrfBlocked)
        {
            return ssrf_blocked();
        }
        cause = err.source();
    }
    network_failed()
}

/// Deterministic English/Chinese glossary fallback. Unrecognized spans (including
/// other languages) are preserved; the label distinguishes it from full translation.
pub fn translate_local_offline(source_text: &str, target_lang: &str) -> String {
    let language = target_lang.split('-').next().unwrap_or_default();
    let mut output = format!("[离线译文 · {target_lang}] ");
    if language.eq_ignore_ascii_case("zh") {
        translate_to_chinese(source_text, &mut output);
    } else if language.eq_ignore_ascii_case("en") {
        translate_to_english(source_text, &mut output);
    } else {
        output.push_str(source_text);
    }
    output
}

fn translate_to_chinese(mut text: &str, output: &mut String) {
    while let Some(first) = text.chars().next() {
        if english_word_char(first) {
            let phrase = GLOSSARY
                .iter()
                .filter(|(en, _)| {
                    en.contains(' ')
                        && text
                            .get(..en.len())
                            .is_some_and(|s| s.eq_ignore_ascii_case(en))
                        && !text[en.len()..]
                            .chars()
                            .next()
                            .is_some_and(english_word_char)
                })
                .max_by_key(|(en, _)| en.len());
            if let Some((en, zh)) = phrase {
                output.push_str(zh);
                text = &text[en.len()..];
                continue;
            }
            let end = text
                .find(|c: char| !english_word_char(c))
                .unwrap_or(text.len());
            let original = &text[..end];
            let lower = original.to_ascii_lowercase();
            output.push_str(glossary_word(&lower).unwrap_or(original));
            text = &text[end..];
        } else {
            output.push(first);
            text = &text[first.len_utf8()..];
        }
    }
}

fn english_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

fn glossary_word(word: &str) -> Option<&'static str> {
    let lookup = |stem: &str| {
        GLOSSARY
            .iter()
            .find(|(en, _)| *en == stem)
            .map(|(_, zh)| *zh)
    };
    if let Some(zh) = lookup(word) {
        return Some(zh);
    }
    if let Some(stem) = word.strip_suffix("ies") {
        if let Some(zh) = lookup(&format!("{stem}y")) {
            return Some(zh);
        }
    }
    for suffix in ["ing", "ed", "es", "s"] {
        let Some(stem) = word.strip_suffix(suffix) else {
            continue;
        };
        if stem.len() < 2 {
            continue;
        }
        if let Some(zh) = lookup(stem) {
            return Some(zh);
        }
        if matches!(suffix, "ing" | "ed") {
            if let Some(zh) = lookup(&format!("{stem}e")) {
                return Some(zh);
            }
            let bytes = stem.as_bytes();
            if bytes[bytes.len() - 1].is_ascii_alphabetic()
                && bytes[bytes.len() - 1] == bytes[bytes.len() - 2]
            {
                if let Some(zh) = lookup(&stem[..stem.len() - 1]) {
                    return Some(zh);
                }
            }
        }
    }
    None
}

fn translate_to_english(mut text: &str, output: &mut String) {
    let mut translated_last = false;
    while let Some(first) = text.chars().next() {
        let phrase = (!first.is_ascii())
            .then(|| {
                GLOSSARY
                    .iter()
                    .filter(|(_, zh)| text.starts_with(zh))
                    .max_by_key(|(_, zh)| zh.len())
            })
            .flatten();
        if let Some((en, zh)) = phrase {
            if output.ends_with(|ch: char| {
                ch.is_alphanumeric() || matches!(ch, '.' | ',' | '!' | '?' | ';' | ':')
            }) {
                output.push(' ');
            }
            output.push_str(en);
            text = &text[zh.len()..];
            translated_last = true;
        } else {
            if translated_last && first.is_alphanumeric() {
                output.push(' ');
            }
            output.push(match first {
                '。' => '.',
                '，' => ',',
                '！' => '!',
                '？' => '?',
                '；' => ';',
                '：' => ':',
                ch => ch,
            });
            text = &text[first.len_utf8()..];
            translated_last = false;
        }
    }
}

const GLOSSARY: &[(&str, &str)] = &[
    ("application programming interface", "应用程序编程接口"),
    ("end-to-end encryption", "端到端加密"),
    ("large language model", "大语言模型"),
    ("artificial intelligence", "人工智能"),
    ("machine learning", "机器学习"),
    ("neural network", "神经网络"),
    ("reading progress", "阅读进度"),
    ("reading mode", "阅读模式"),
    ("natural language", "自然语言"),
    ("open source", "开源"),
    ("source code", "源代码"),
    ("local first", "本地优先"),
    ("read later", "稍后阅读"),
    ("user interface", "用户界面"),
    ("data privacy", "数据隐私"),
    ("paragraph cache", "段落缓存"),
    ("hello world", "你好世界"),
    ("hello", "你好"),
    ("world", "世界"),
    ("document", "文档"),
    ("article", "文章"),
    ("book", "书"),
    ("chapter", "章节"),
    ("paragraph", "段落"),
    ("sentence", "句子"),
    ("word", "单词"),
    ("language", "语言"),
    ("translation", "翻译"),
    ("translate", "翻译"),
    ("text", "文本"),
    ("content", "内容"),
    ("feed", "订阅源"),
    ("reader", "阅读器"),
    ("read", "阅读"),
    ("write", "写入"),
    ("note", "笔记"),
    ("annotation", "批注"),
    ("highlight", "高亮"),
    ("progress", "进度"),
    ("bookmark", "书签"),
    ("dictionary", "词典"),
    ("vocabulary", "词汇"),
    ("example", "示例"),
    ("learn", "学习"),
    ("search", "搜索"),
    ("save", "保存"),
    ("change", "修改"),
    ("update", "更新"),
    ("preserve", "保留"),
    ("allow", "允许"),
    ("use", "使用"),
    ("and", "和"),
    ("or", "或"),
    ("is", "是"),
    ("this", "这"),
    ("new", "新"),
    ("original", "原始"),
    ("model", "模型"),
    ("system", "系统"),
    ("server", "服务器"),
    ("client", "客户端"),
    ("browser", "浏览器"),
    ("desktop", "桌面"),
    ("software", "软件"),
    ("code", "代码"),
    ("file", "文件"),
    ("data", "数据"),
    ("database", "数据库"),
    ("network", "网络"),
    ("api", "接口"),
    ("local", "本地"),
    ("cloud", "云端"),
    ("offline", "离线"),
    ("cache", "缓存"),
    ("process", "处理"),
    ("encrypt", "加密"),
    ("encryption", "加密"),
    ("private", "私有"),
    ("security", "安全"),
    ("sync", "同步"),
    ("download", "下载"),
    ("upload", "上传"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{DocumentKind, DomainCommand, EventActor, LibraryFormat};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    const DOCUMENT_ID: &str = "article-for-translation";
    const INITIAL_TEXT: &str = "Reading progress is local.\n\nDocuments and books.";
    const TEST_KEY: &str = "fake-api-key-that-must-not-leak";

    struct Fixture {
        store: Arc<UserStore>,
        vault: Arc<SecretVault>,
        service: TranslationService,
        _dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new(service: TranslationService) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store = Arc::new(UserStore::open_empty(dir.path().join("lumi.sqlite")).unwrap());
            let vault = Arc::new(SecretVault::new(dir.path().join("secrets.json")));
            store
                .commit_events(
                    EventActor::User,
                    &[DomainCommand::IngestDocument {
                        id: DOCUMENT_ID.to_owned(),
                        source_id: None,
                        kind: DocumentKind::StreamItem,
                        canonical_url: Some("https://example.com/article".to_owned()),
                        title: "An article".to_owned(),
                        author: None,
                        summary: String::new(),
                        content_html:
                            "<p>Reading progress is local.</p><p>Documents and books.</p>"
                                .to_owned(),
                        plain_text: INITIAL_TEXT.to_owned(),
                        published_at: 1,
                        published_at_estimated: None,
                        attachments: None,
                        thread_parent_id: None,
                    }],
                )
                .unwrap();
            Self {
                _dir: dir,
                store,
                vault,
                service,
            }
        }

        async fn translate(
            &self,
            provider: Option<&str>,
            blocks: Vec<u32>,
            private: bool,
        ) -> LumiResult<TranslateBlocksResponse> {
            self.service
                .translate_blocks(
                    self.store.clone(),
                    self.vault.clone(),
                    private,
                    TranslateBlocksRequest {
                        document_id: DOCUMENT_ID.to_owned(),
                        chapter_index: 0,
                        block_indices: blocks,
                        target_lang: "zh".to_owned(),
                        provider_id: provider.map(str::to_owned),
                    },
                )
                .await
        }

        fn upsert(
            &self,
            allowed: bool,
            req: &UpsertTranslationProviderRequest,
        ) -> LumiResult<TranslationProviderConfig> {
            self.service
                .upsert_provider(&self.store, &self.vault, allowed, req)
        }

        fn providers(&self) -> Vec<TranslationProviderConfig> {
            self.service
                .list_providers(&self.store, &self.vault)
                .unwrap()
        }
    }

    #[test]
    fn offline_adapter_translates_phrases_inflections_and_cjk_without_losing_unknown_spans() {
        let chinese = translate_local_offline(
            "Reading progresses; developers save dictionaries and write documents. 🐱",
            "zh-CN",
        );
        assert!(chinese.starts_with("[离线译文 · zh-CN] 阅读"));
        for expected in ["保存", "词典", "和", "写入", "文档", "developers", "🐱"] {
            assert!(chinese.contains(expected), "missing {expected}");
        }
        assert_eq!(
            translate_local_offline("阅读进度和数据隐私。", "en"),
            "[离线译文 · en] reading progress and data privacy."
        );
        assert_eq!(
            translate_local_offline("Original 🐱", "fr"),
            "[离线译文 · fr] Original 🐱"
        );
    }

    #[tokio::test]
    async fn cache_reuses_only_matching_paragraphs_across_a_chapter_edit() {
        let fixture = Fixture::new(TranslationService::default());
        let providers = fixture.providers();
        assert_eq!(providers.len(), 1);
        let local = &providers[0];
        assert_eq!(local.id, LOCAL_PROVIDER_ID);
        assert_eq!(local.kind, TranslationProviderKind::LocalNeural);
        assert!(local.enabled);
        assert!(!local.has_secret);
        assert!(!fixture.vault.path().exists());
        assert_eq!(
            fixture
                .translate(None, vec![0; 65], false)
                .await
                .unwrap_err()
                .code(),
            ErrorCode::ValidationFailed
        );

        let first = fixture
            .translate(None, vec![1, 99, 0, 1], false)
            .await
            .unwrap();
        assert_eq!(
            first
                .items
                .iter()
                .map(|item| item.block_index)
                .collect::<Vec<_>>(),
            [1, 0]
        );
        assert!(first.items.iter().all(|item| !item.cached));
        assert!(first.items[1].translated_text.contains("阅读进度"));
        let second = fixture.translate(None, vec![0, 1], false).await.unwrap();
        assert_eq!(first.content_sha256, second.content_sha256);
        assert!(second.items.iter().all(|item| item.cached));

        let html = "<p>A new chapter.</p><p>Reading progress is local.</p>";
        let revised = "A new chapter.\n\nReading progress is local.";
        fixture
            .store
            .commit_events(
                EventActor::User,
                &[DomainCommand::AttachExtractedContent {
                    document_id: DOCUMENT_ID.to_owned(),
                    title: None,
                    author: None,
                    summary: None,
                    content_html: html.to_owned(),
                    plain_text: revised.to_owned(),
                    extractor_version: 1,
                }],
            )
            .unwrap();
        let head = fixture.store.head_seq().unwrap();
        // Even an exact coordinate is not usable if its stored block hash is stale.
        fixture
            .store
            .with_immediate_tx(|tx| {
                BlockKey {
                    content_sha256: &chapter_content_sha256(revised),
                    chapter_index: 0,
                    block_index: 0,
                    block_sha256: &first.items[0].block_sha256,
                    target: "zh",
                    provider_id: LOCAL_PROVIDER_ID,
                }
                .save(tx, "Stale coordinate result", now_ms())
            })
            .unwrap();
        let after_edit = fixture.translate(None, vec![1, 0], false).await.unwrap();
        assert_ne!(after_edit.content_sha256, first.content_sha256);
        assert!(after_edit.items[0].cached);
        assert_eq!(
            after_edit.items[0].block_sha256,
            first.items[1].block_sha256
        );
        assert_eq!(
            after_edit.items[0].translated_text,
            first.items[1].translated_text
        );
        assert!(!after_edit.items[1].cached);
        assert_ne!(
            after_edit.items[1].block_sha256,
            first.items[0].block_sha256
        );
        assert_eq!(after_edit.items[1].source_text, "A new chapter.");
        assert!(fixture
            .translate(None, vec![1, 0], false)
            .await
            .unwrap()
            .items
            .iter()
            .all(|item| item.cached));

        fixture.store.with_connection(|conn| {
            let (plain, markup, is_read, event_head): (String, String, bool, i64) = conn.query_row(
                "SELECT d.plain_text, d.content_html, COALESCE(s.is_read,0), (SELECT MAX(seq) FROM domain_events)
                 FROM documents d LEFT JOIN document_states s ON s.document_id=d.id WHERE d.id=?1",
                [DOCUMENT_ID], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
            assert_eq!(plain, revised);
            assert_eq!(markup, html);
            assert!(!is_read);
            assert_eq!(event_head, head);
            let n: i64 = conn.query_row("SELECT COUNT(*) FROM translation_jobs WHERE state='done'", [], |row| row.get(0))?;
            assert_eq!(n, 3, "the unchanged paragraph did not enqueue another job");
            Ok(())
        }).unwrap();
    }

    #[tokio::test]
    async fn translates_a_nonzero_book_chapter_in_its_own_coordinates() {
        let fixture = Fixture::new(TranslationService::default());
        let document_id = "book-for-translation";
        let chapter_text = "Introduction.\n\n机器学习和阅读进度。";
        fixture
            .store
            .commit_events(
                EventActor::User,
                &[
                    DomainCommand::ImportLibraryDocument {
                        document_id: document_id.to_owned(),
                        source_id: None,
                        format: LibraryFormat::Epub,
                        title: "A book".to_owned(),
                        author: None,
                        summary: String::new(),
                        published_at: 1,
                        blob_sha256: None,
                        blob_mime: None,
                        blob_bytes: None,
                        total_chapters: 2,
                        linear_chapters: 2,
                        toc: Vec::new(),
                        language: None,
                        isbn: None,
                        publisher: None,
                        revision_id: "r1".to_owned(),
                    },
                    DomainCommand::AttachLibraryChapter {
                        document_id: document_id.to_owned(),
                        revision_id: "r1".to_owned(),
                        chapter_index: 1,
                        part_index: 0,
                        total_parts: 1,
                        title: "Second chapter".to_owned(),
                        content_html_part: "<p>Introduction.</p><p>机器学习和阅读进度。</p>"
                            .to_owned(),
                        plain_text_part: chapter_text.to_owned(),
                        is_nonlinear: false,
                        source_href: None,
                        chapter_key: None,
                        expected_chapter_sha256: Some(chapter_content_sha256(chapter_text)),
                        expected_char_count: Some(chapter_text.chars().count() as u32),
                    },
                ],
            )
            .unwrap();
        let result = fixture
            .service
            .translate_blocks(
                fixture.store.clone(),
                fixture.vault.clone(),
                false,
                TranslateBlocksRequest {
                    document_id: document_id.to_owned(),
                    chapter_index: 1,
                    block_indices: vec![1, 9],
                    target_lang: "en".to_owned(),
                    provider_id: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(result.chapter_index, 1);
        assert_eq!(result.content_sha256, chapter_content_sha256(chapter_text));
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].chapter_index, 1);
        assert_eq!(result.items[0].source_text, "机器学习和阅读进度。");
        assert_eq!(
            result.items[0].translated_text,
            "[离线译文 · en] machine learning and reading progress."
        );
    }

    fn remote_settings(endpoint: String) -> UpsertTranslationProviderRequest {
        UpsertTranslationProviderRequest {
            id: Some("test_provider".to_owned()),
            name: "mock provider".to_owned(),
            kind: TranslationProviderKind::OpenAiCompatible,
            endpoint_url: Some(endpoint),
            model: None,
            api_key: Some(TEST_KEY.to_owned()),
            allow_private_endpoint: true,
            enabled: true,
        }
    }

    #[test]
    fn validates_private_permission_and_blocks_metadata_even_for_an_allowlisted_endpoint() {
        let fixture = Fixture::new(TranslationService::new(SsrfGuard::new([
            "169.254.169.254",
            "127.0.0.1:11434",
        ])));
        let mut req = remote_settings("http://127.0.0.1:11434/api".to_owned());
        assert_eq!(
            fixture.upsert(false, &req).unwrap_err().code(),
            ErrorCode::Forbidden
        );
        for host in [
            "169.254.169.254",
            "[fe80::1]",
            "[fd00:ec2::254]",
            "[64:ff9b::a9fe:a9fe]",
            "[::ffff:169.254.169.254]",
        ] {
            req.endpoint_url = Some(format!("http://{host}/translate"));
            assert_eq!(
                fixture.upsert(true, &req).unwrap_err().code(),
                ErrorCode::SsrfBlocked
            );
        }
        assert!(!fixture.vault.path().exists());

        req.allow_private_endpoint = false;
        req.endpoint_url = Some("http://provider.example/translate".to_owned());
        assert_eq!(
            fixture.upsert(false, &req).unwrap_err().code(),
            ErrorCode::SsrfBlocked
        );
        req.endpoint_url = Some("http://127.0.0.1:11435/translate".to_owned());
        assert_eq!(
            fixture.upsert(true, &req).unwrap_err().code(),
            ErrorCode::SsrfBlocked
        );
        req.endpoint_url = Some("http://169.254.169.254/translate".to_owned());
        assert_eq!(
            fixture.upsert(false, &req).unwrap_err().code(),
            ErrorCode::SsrfBlocked
        );
        req.endpoint_url = Some("http://127.0.0.1:11434/translate".to_owned());
        assert!(fixture.upsert(false, &req).is_ok());

        // Inject representative DNS results without contacting any real metadata service.
        let resolver = ProviderResolver {
            host: "provider.example".to_owned(),
            permit_nonpublic: true,
        };
        let local: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let metadata: SocketAddr = "169.254.169.254:0".parse().unwrap();
        assert!(resolver.validate_addrs(&[local]).is_ok());
        assert_eq!(
            resolver
                .validate_addrs(&[local, metadata])
                .unwrap_err()
                .code(),
            ErrorCode::SsrfBlocked
        );
        let public_only = ProviderResolver {
            permit_nonpublic: false,
            ..resolver
        };
        assert_eq!(
            public_only.validate_addrs(&[local]).unwrap_err().code(),
            ErrorCode::SsrfBlocked
        );
    }

    async fn mock_listener() -> (TcpListener, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/translate", listener.local_addr().unwrap());
        (listener, url)
    }

    fn mock_response(
        listener: TcpListener,
        status: &str,
        headers: &str,
        body: &str,
    ) -> JoinHandle<String> {
        let response = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len());
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            let mut buf = [0; 2048];
            loop {
                let n = stream.read(&mut buf).await.unwrap();
                assert_ne!(n, 0);
                data.extend_from_slice(&buf[..n]);
                assert!(data.len() < 16 * 1024);
                if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
                    let body_len: usize = headers
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .expect("JSON request has a content length")
                        .trim()
                        .parse()
                        .unwrap();
                    if data.len() >= end + 4 + body_len {
                        break;
                    }
                }
            }
            stream.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8(data).unwrap()
        })
    }

    #[tokio::test]
    async fn byok_never_follows_redirects_or_sends_a_key_to_a_changed_origin() {
        let fixture = Fixture::new(TranslationService::default());
        let (original, url) = mock_listener().await;
        let (target, target_url) = mock_listener().await;
        const OPENAI_BODY: &str = r#"{"choices":[{"message":{"content":"译文"}}]}"#;
        let mut redirect_target = mock_response(target, "200 OK", "", OPENAI_BODY);
        let first_request = mock_response(
            original,
            "307 Temporary Redirect",
            &format!("Location: {target_url}\r\n"),
            &format!("echoed secret: {TEST_KEY}"),
        );
        let mut req = remote_settings(url.clone());
        let initial = fixture.upsert(true, &req).unwrap();
        assert!(initial.has_secret);
        let provider = Some(initial.id.as_str());
        assert_eq!(
            fixture
                .translate(provider, vec![0], false)
                .await
                .unwrap_err()
                .code(),
            ErrorCode::Forbidden
        );
        let failure = fixture
            .translate(provider, vec![0], true)
            .await
            .unwrap_err();
        assert_eq!(failure.to_string(), "Provider returned HTTP 307");
        assert!(!failure.to_payload().message.contains(TEST_KEY));
        let request = first_request.await.unwrap();
        assert!(request.starts_with("POST /translate HTTP/1.1\r\n"));
        assert!(request.contains(&format!("authorization: Bearer {TEST_KEY}\r\n")));
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut redirect_target)
                .await
                .is_err()
        );
        let runtime = fixture.providers().pop().unwrap();
        assert_eq!(runtime.consecutive_failures, 1);
        assert!(runtime.backoff_until.unwrap() > now_ms());
        assert_eq!(
            runtime.last_error.as_deref(),
            Some("Provider returned HTTP 307")
        );
        assert_eq!(
            fixture
                .translate(provider, vec![0], true)
                .await
                .unwrap_err()
                .code(),
            ErrorCode::RateLimited
        );

        req.api_key = None;
        req.endpoint_url = Some(format!("{url}/same-origin"));
        assert!(fixture.upsert(true, &req).unwrap().has_secret);
        req.endpoint_url = Some(target_url);
        assert!(!fixture.upsert(true, &req).unwrap().has_secret);
        assert!(!fixture.providers().pop().unwrap().has_secret);
        let report = fixture.translate(provider, vec![0], true).await.unwrap();
        assert_eq!(report.items[0].translated_text, "译文");
        assert!(!report.items[0].cached);
        let redirected_request = redirect_target.await.unwrap();
        assert!(!redirected_request.contains("authorization:"));
        assert!(!redirected_request.contains(TEST_KEY));
        assert!(!fixture
            .vault
            .has_key(&origin_key(&initial.id, &Url::parse(&url).unwrap()))
            .unwrap());
        assert_eq!(fixture.providers().pop().unwrap().consecutive_failures, 0);
    }

    #[tokio::test]
    async fn remote_protocols_use_correct_auth_and_coalesce_jobs_per_model() {
        let fixture = Fixture::new(TranslationService::default());
        for (kind, header, body) in [
            (
                TranslationProviderKind::DeepL,
                "authorization: DeepL-Auth-Key ",
                r#"{"translations":[{"text":"译文"}]}"#,
            ),
            (
                TranslationProviderKind::Anthropic,
                "x-api-key: ",
                r#"{"content":[{"type":"text","text":"译文"}]}"#,
            ),
            (
                TranslationProviderKind::Ollama,
                "authorization: Bearer ",
                r#"{"message":{"content":"译文"}}"#,
            ),
        ] {
            let (socket, endpoint) = mock_listener().await;
            let request = mock_response(socket, "200 OK", "", body);
            // Use a hostname so requests also exercise the guarded DNS resolver.
            let mut req = remote_settings(endpoint.replace("127.0.0.1", "localhost"));
            req.kind = kind;
            let saved = fixture.upsert(true, &req).unwrap();
            let provider = Some(saved.id.as_str());
            // Both requests can run together, but only one translates this paragraph.
            let pair = tokio::join!(
                fixture.translate(provider, vec![0], true),
                fixture.translate(provider, vec![0], true)
            );
            let first = pair.0.unwrap();
            let second = pair.1.unwrap();
            assert_ne!(first.items[0].cached, second.items[0].cached);
            assert_eq!(first.items[0].translated_text, "译文");
            assert_eq!(second.items[0].translated_text, "译文");
            assert!(request
                .await
                .unwrap()
                .contains(&format!("{header}{TEST_KEY}\r\n")));

            // Change only the model (not the origin). A cached result for the old
            // model cannot be returned, and the retained secret is still present.
            req.model = Some("a different model".to_owned());
            req.api_key = None;
            assert!(fixture.upsert(true, &req).unwrap().has_secret);
            let count: i64 = fixture
                .store
                .with_connection(|conn| {
                    Ok(conn.query_row(
                        "SELECT COUNT(*) FROM translation_blocks WHERE provider_id=?1",
                        [&saved.id],
                        |row| row.get(0),
                    )?)
                })
                .unwrap();
            assert_eq!(count, 0);
            assert!(fixture
                .service
                .delete_provider(&fixture.store, &fixture.vault, &saved.id)
                .unwrap());
        }
    }
}
