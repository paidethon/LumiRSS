use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::RwLock;

use lumi_core::{
    fetcher::{FetchConfig, DEFAULT_POLL_INTERVAL_MS},
    ingest::IngestionCoordinator,
    net::SsrfGuard,
    ControlStore, ErrorCode, LumiError, LumiResult, UserStore,
};

pub struct AppState {
    data_dir: PathBuf,
    pub control: ControlStore,
    pub ingestor: Arc<IngestionCoordinator>,
    tenants: RwLock<HashMap<String, Arc<UserStore>>>,
}

impl AppState {
    pub fn open(data_dir: impl AsRef<Path>) -> LumiResult<Arc<Self>> {
        let allow_env = std::env::var("LUMID_SSRF_ALLOW_HOSTS").unwrap_or_default();
        let allowed: Vec<String> = allow_env
            .split(',')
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
        let ingestor =
            IngestionCoordinator::with_poll_interval_ms(guard, fetch_config, poll_interval_ms)?;
        Ok(Arc::new(Self {
            data_dir: root,
            control,
            ingestor,
            tenants: RwLock::new(HashMap::new()),
        }))
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Resolves the isolated SQLite store for a server-verified `user_id`.
    /// Rejects any path-unsafe characters as defense in depth.
    pub fn user_store(&self, verified_user_id: &str) -> LumiResult<Arc<UserStore>> {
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
            return Ok(Arc::clone(existing));
        }

        let mut guard = self.tenants.write();
        if let Some(existing) = guard.get(verified_user_id) {
            return Ok(Arc::clone(existing));
        }

        let db_path = self
            .data_dir
            .join("users")
            .join(verified_user_id)
            .join("lumi.sqlite");
        let opened = Arc::new(UserStore::open(db_path)?);
        guard.insert(verified_user_id.to_string(), Arc::clone(&opened));
        Ok(opened)
    }
}
