use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use parking_lot::{Mutex, RwLock};
use tokio::sync::Semaphore;

use lumi_core::{
    blobs::CasBlobStore,
    e2ee::E2eeSyncCoordinator,
    fetcher::{FetchConfig, DEFAULT_POLL_INTERVAL_MS},
    ingest::IngestionCoordinator,
    net::SsrfGuard,
    secrets::SecretVault,
    translation::TranslationService,
    ControlStore, ErrorCode, LumiError, LumiResult, UserStore,
};

const MAX_CONCURRENT_HEAVY_PARSES: usize = 4;
const MAX_CONCURRENT_BLOB_STREAMS: usize = 16;
const PASSWORD_CHECK_BUCKET_CAPACITY: f64 = 5.0;
const PASSWORD_CHECK_REFILL_PER_SEC: f64 = 1.0;

#[derive(Clone)]
pub struct TenantContext {
    pub store: Arc<UserStore>,
    pub cas: Arc<CasBlobStore>,
    pub vault: Arc<SecretVault>,
}

pub struct AppState {
    data_dir: PathBuf,
    pub control: ControlStore,
    pub ingestor: Arc<IngestionCoordinator>,
    pub ssrf_guard: SsrfGuard,
    pub translator: Arc<TranslationService>,
    pub e2ee: Arc<E2eeSyncCoordinator>,
    pub heavy_parse_semaphore: Arc<Semaphore>,
    pub blob_stream_semaphore: Arc<Semaphore>,
    tenants: RwLock<HashMap<String, TenantContext>>,
    password_check_buckets: Mutex<HashMap<String, (f64, Instant)>>,
}

impl AppState {
    pub fn open(data_dir: impl AsRef<Path>) -> LumiResult<Arc<Self>> {
        let allow_hosts = std::env::var("LUMID_SSRF_ALLOW_HOSTS").unwrap_or_default();
        let allow_list = std::env::var("LUMID_SSRF_ALLOWLIST").unwrap_or_default();
        let allowed: Vec<String> = allow_hosts
            .split(',')
            .chain(allow_list.split(','))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        let poll_ms = std::env::var("LUMID_POLL_INTERVAL_MS")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(DEFAULT_POLL_INTERVAL_MS);

        Self::open_with_guard(
            data_dir,
            SsrfGuard::new(allowed),
            FetchConfig::default(),
            poll_ms,
        )
    }

    pub fn open_with_guard(
        data_dir: impl AsRef<Path>,
        guard: SsrfGuard,
        fetch_config: FetchConfig,
        poll_interval_ms: i64,
    ) -> LumiResult<Arc<Self>> {
        let root = data_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(root.join("users"))?;
        let control = ControlStore::open(root.join("control.sqlite"))?;
        let ingestor = IngestionCoordinator::with_poll_interval_ms(
            guard.clone(),
            fetch_config,
            poll_interval_ms,
        )?;
        let translator = Arc::new(TranslationService::new(guard.clone()));
        let e2ee = Arc::new(E2eeSyncCoordinator::new(guard.clone()));
        Ok(Arc::new(Self {
            data_dir: root,
            control,
            ingestor,
            ssrf_guard: guard,
            translator,
            e2ee,
            heavy_parse_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_HEAVY_PARSES)),
            blob_stream_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_BLOB_STREAMS)),
            tenants: RwLock::new(HashMap::new()),
            password_check_buckets: Mutex::new(HashMap::new()),
        }))
    }

    /// Token-bucket throttle protecting per-user Argon2 login-password reuse checks from brute-force
    /// oracle abuse (Gate 2 Low 2).
    pub fn acquire_password_check_slot(&self, verified_user_id: &str) -> LumiResult<()> {
        let now = Instant::now();
        let mut buckets = self.password_check_buckets.lock();
        if buckets.len() > 1024 {
            buckets.retain(|_, (_, ts)| now.duration_since(*ts).as_secs() < 60);
        }
        let (tokens, last_ts) = buckets
            .entry(verified_user_id.to_owned())
            .or_insert((PASSWORD_CHECK_BUCKET_CAPACITY, now));
        let elapsed_secs = now.duration_since(*last_ts).as_secs_f64();
        *tokens = (*tokens + elapsed_secs * PASSWORD_CHECK_REFILL_PER_SEC)
            .min(PASSWORD_CHECK_BUCKET_CAPACITY);
        *last_ts = now;
        if *tokens < 1.0 {
            return Err(LumiError::retryable(
                ErrorCode::RateLimited,
                "Too many password verification attempts; please wait briefly",
            ));
        }
        *tokens -= 1.0;
        Ok(())
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Resolves the isolated SQLite store, CAS blob directory, and SecretVault for a
    /// server-verified `user_id`. Rejects any path-unsafe characters as defense in depth.
    pub fn tenant(&self, verified_user_id: &str) -> LumiResult<TenantContext> {
        if verified_user_id.is_empty()
            || !verified_user_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Err(LumiError::new(
                ErrorCode::Unauthorized,
                "Invalid server-derived user identifier",
            ));
        }

        if let Some(existing) = self.tenants.read().get(verified_user_id) {
            return Ok(existing.clone());
        }

        let mut guard = self.tenants.write();
        if let Some(existing) = guard.get(verified_user_id) {
            return Ok(existing.clone());
        }

        let user_root = self.data_dir.join("users").join(verified_user_id);
        std::fs::create_dir_all(&user_root)?;
        let store = Arc::new(UserStore::open(user_root.join("lumi.sqlite"))?);
        let cas = Arc::new(CasBlobStore::new(user_root.join("blobs"))?);
        let vault = Arc::new(SecretVault::new(user_root.join("secrets.json")));
        let ctx = TenantContext { store, cas, vault };
        guard.insert(verified_user_id.to_string(), ctx.clone());
        Ok(ctx)
    }

    pub fn user_store(&self, verified_user_id: &str) -> LumiResult<Arc<UserStore>> {
        Ok(self.tenant(verified_user_id)?.store)
    }

    pub fn user_cas(&self, verified_user_id: &str) -> LumiResult<Arc<CasBlobStore>> {
        Ok(self.tenant(verified_user_id)?.cas)
    }

    pub fn user_vault(&self, verified_user_id: &str) -> LumiResult<Arc<SecretVault>> {
        Ok(self.tenant(verified_user_id)?.vault)
    }
}
