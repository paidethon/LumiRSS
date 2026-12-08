use std::collections::{hash_map::RandomState, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::hash::BuildHasher;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use parking_lot::{Mutex, RwLock};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use lumi_core::{
    agent::{AiProviderService, FencedStoreView},
    blobs::CasBlobStore,
    db::control::sha256_hex,
    e2ee::E2eeSyncCoordinator,
    fetcher::{FetchConfig, DEFAULT_POLL_INTERVAL_MS},
    ingest::IngestionCoordinator,
    models::PluginTrustRoot,
    net::SsrfGuard,
    secrets::SecretVault,
    translation::TranslationService,
    ControlStore, ErrorCode, LumiError, LumiResult, UserStore,
};

const MAX_CONCURRENT_HEAVY_PARSES: usize = 4;
const MAX_TENANT_HEAVY_PARSES: usize = 2;
const MAX_CONCURRENT_BLOB_STREAMS: usize = 16;
const MAX_TENANT_BLOB_STREAMS: usize = 4;
const MAX_CONCURRENT_MCP_REQUESTS: usize = 16;
const MAX_TENANT_MCP_REQUESTS: usize = 4;
const MAX_CONCURRENT_ARGON2: usize = 4;
const SEMAPHORE_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

const CLIENT_AUTH_STRIPES: usize = 4096;
const CLIENT_ACCOUNT_STRIPES: usize = 4096;
const USER_E2EE_STRIPES: usize = 1024;

const CLIENT_AUTH_BUCKET_CAPACITY: f64 = 12.0;
const CLIENT_AUTH_REFILL_PER_SEC: f64 = 0.5;
const CLIENT_ACCOUNT_BUCKET_CAPACITY: f64 = 6.0;
const CLIENT_ACCOUNT_REFILL_PER_SEC: f64 = 0.2;
const USER_E2EE_BUCKET_CAPACITY: f64 = 5.0;
const USER_E2EE_REFILL_PER_SEC: f64 = 0.2;
const MCP_TOKEN_REQUESTS_PER_WINDOW: u32 = 60;
const MCP_TOKEN_WINDOW: Duration = Duration::from_secs(60);

type TokenBucket = (f64, Instant);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpPrefix {
    V4 { network: u32, prefix_len: u8 },
    V6 { network: u128, prefix_len: u8 },
}

impl IpPrefix {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some((addr_part, len_part)) = trimmed.split_once('/') {
            let addr: IpAddr = addr_part.trim().parse().ok()?;
            let prefix_len: u8 = len_part.trim().parse().ok()?;
            match addr {
                IpAddr::V4(v4) => {
                    if prefix_len > 32 {
                        return None;
                    }
                    let mask = ipv4_mask(prefix_len);
                    Some(Self::V4 {
                        network: u32::from(v4) & mask,
                        prefix_len,
                    })
                }
                IpAddr::V6(v6) => {
                    if prefix_len > 128 {
                        return None;
                    }
                    if let Some(v4) = v6.to_ipv4_mapped() {
                        if prefix_len >= 96 {
                            let v4_len = prefix_len - 96;
                            let mask = ipv4_mask(v4_len);
                            return Some(Self::V4 {
                                network: u32::from(v4) & mask,
                                prefix_len: v4_len,
                            });
                        }
                    }
                    let mask = ipv6_mask(prefix_len);
                    Some(Self::V6 {
                        network: u128::from(v6) & mask,
                        prefix_len,
                    })
                }
            }
        } else {
            let addr = canonicalize_ip(trimmed.parse::<IpAddr>().ok()?);
            match addr {
                IpAddr::V4(v4) => Some(Self::V4 {
                    network: u32::from(v4),
                    prefix_len: 32,
                }),
                IpAddr::V6(v6) => Some(Self::V6 {
                    network: u128::from(v6),
                    prefix_len: 128,
                }),
            }
        }
    }

    pub fn contains(self, ip: IpAddr) -> bool {
        let canonical = canonicalize_ip(ip);
        match (self, canonical) {
            (
                Self::V4 {
                    network,
                    prefix_len,
                },
                IpAddr::V4(v4),
            ) => (u32::from(v4) & ipv4_mask(prefix_len)) == network,
            (
                Self::V6 {
                    network,
                    prefix_len,
                },
                IpAddr::V6(v6),
            ) => (u128::from(v6) & ipv6_mask(prefix_len)) == network,
            (
                Self::V6 {
                    network,
                    prefix_len,
                },
                IpAddr::V4(v4),
            ) => (u128::from(v4.to_ipv6_mapped()) & ipv6_mask(prefix_len)) == network,
            (Self::V4 { .. }, IpAddr::V6(_)) => false,
        }
    }
}

fn ipv4_mask(prefix_len: u8) -> u32 {
    if prefix_len == 0 {
        0
    } else {
        !0u32 << (32 - prefix_len)
    }
}

fn ipv6_mask(prefix_len: u8) -> u128 {
    if prefix_len == 0 {
        0
    } else {
        !0u128 << (128 - prefix_len)
    }
}

fn canonicalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
    }
}

fn parse_header_ip(raw: &str) -> Option<IpAddr> {
    let trimmed = raw.trim().trim_matches('"').trim();
    if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return inner.parse::<Ipv6Addr>().ok().map(IpAddr::V6);
    }
    // SocketAddr also handles a port on bracketed IPv6 addresses.
    trimmed
        .parse::<IpAddr>()
        .ok()
        .or_else(|| trimmed.parse::<SocketAddr>().ok().map(|socket| socket.ip()))
}

fn format_client_bucket_key(ip: IpAddr) -> String {
    match canonicalize_ip(ip) {
        IpAddr::V4(v4) => format!("v4:{v4}/32"),
        IpAddr::V6(v6) => {
            let s = v6.segments();
            format!("v6:{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
    }
}

pub fn parse_trusted_proxies(raw: &str) -> Vec<IpPrefix> {
    let mut out = Vec::new();
    for entry in raw.split(',') {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        match IpPrefix::parse(trimmed) {
            Some(prefix) => out.push(prefix),
            None => {
                tracing::warn!(entry = %trimmed, "Ignoring invalid LUMID_TRUSTED_PROXIES entry");
            }
        }
    }
    out
}

fn generate_boot_secret() -> [u8; 16] {
    let lo = RandomState::new().hash_one(0x9E37_79B9_7F4A_7C15_u64);
    let hi = RandomState::new().hash_one(0xBF58_476D_1CE4_E5B9_u64);
    let mut secret = [0u8; 16];
    secret[..8].copy_from_slice(&lo.to_le_bytes());
    secret[8..].copy_from_slice(&hi.to_le_bytes());
    secret
}

pub(crate) fn backup_selfcheck_name() -> String {
    // The name is not an authentication secret; create_dir rejects any collision.
    let mut bytes = generate_boot_secret();
    bytes[6] = (bytes[6] & 0x0f) | 0x40; // UUIDv4 version
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // RFC 9562 variant
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    format!(
        ".selfcheck-{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

fn new_bucket_array<const N: usize>(capacity: f64) -> Box<[Mutex<TokenBucket>; N]> {
    let now = Instant::now();
    let vec: Vec<Mutex<TokenBucket>> = (0..N).map(|_| Mutex::new((capacity, now))).collect();
    vec.into_boxed_slice()
        .try_into()
        .unwrap_or_else(|_| unreachable!("bucket vec length matches const N"))
}

fn refill_bucket(bucket: &mut TokenBucket, now: Instant, capacity: f64, refill_per_sec: f64) {
    let elapsed_secs = now.saturating_duration_since(bucket.1).as_secs_f64();
    bucket.0 = (bucket.0 + elapsed_secs * refill_per_sec).min(capacity);
    bucket.1 = now;
}

async fn acquire_two_permits(
    tenant_sem: &Arc<Semaphore>,
    global_sem: &Arc<Semaphore>,
    timeout: Duration,
    busy_message: &str,
) -> LumiResult<(OwnedSemaphorePermit, OwnedSemaphorePermit)> {
    let deadline = tokio::time::Instant::now() + timeout;
    let tenant_permit = tokio::time::timeout_at(deadline, Arc::clone(tenant_sem).acquire_owned())
        .await
        .map_err(|_| LumiError::retryable(ErrorCode::RateLimited, busy_message))?
        .map_err(|_| LumiError::new(ErrorCode::Internal, "Tenant semaphore closed"))?;
    let global_permit = tokio::time::timeout_at(deadline, Arc::clone(global_sem).acquire_owned())
        .await
        .map_err(|_| LumiError::retryable(ErrorCode::RateLimited, busy_message))?
        .map_err(|_| LumiError::new(ErrorCode::Internal, "Global semaphore closed"))?;
    Ok((tenant_permit, global_permit))
}

#[derive(Clone)]
pub struct TenantContext {
    pub store: Arc<UserStore>,
    pub cas: Arc<CasBlobStore>,
    pub vault: Arc<SecretVault>,
    pub heavy_parse_semaphore: Arc<Semaphore>,
    pub blob_stream_semaphore: Arc<Semaphore>,
    pub mcp_semaphore: Arc<Semaphore>,
}

struct McpRateWindow {
    started: Instant,
    counts: HashMap<String, u32>,
}

impl McpRateWindow {
    fn charge(&mut self, token_id: &str, now: Instant) -> LumiResult<()> {
        if now.duration_since(self.started) >= MCP_TOKEN_WINDOW {
            self.started = now;
            self.counts = HashMap::new();
        }
        let count = self.counts.entry(token_id.to_owned()).or_default();
        if *count >= MCP_TOKEN_REQUESTS_PER_WINDOW {
            return Err(LumiError::retryable(
                ErrorCode::RateLimited,
                "Too many requests for this MCP token; please retry shortly",
            ));
        }
        *count += 1;
        Ok(())
    }
}

pub struct TenantRegistry {
    data_dir: PathBuf,
    opened: RwLock<HashMap<String, TenantContext>>,
    mcp_rate_window: Mutex<McpRateWindow>,
    mcp_global_semaphore: Arc<Semaphore>,
}

impl TenantRegistry {
    fn new(data_dir: PathBuf) -> LumiResult<Self> {
        fs::create_dir_all(data_dir.join("users"))?;
        let registry = Self {
            data_dir,
            opened: RwLock::new(HashMap::new()),
            mcp_rate_window: Mutex::new(McpRateWindow {
                started: Instant::now(),
                counts: HashMap::new(),
            }),
            mcp_global_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_MCP_REQUESTS)),
        };
        for entry in fs::read_dir(registry.backups_staging_root()?)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(".selfcheck-")
                && entry.file_type()?.is_dir()
            {
                if let Err(error) = fs::remove_dir_all(entry.path()) {
                    tracing::warn!(%error, path = %entry.path().display(), "Could not remove stale backup self-check");
                }
            }
        }
        Ok(registry)
    }

    /// Counts only authenticated MCP token IDs, with independent quotas in each fixed window.
    pub fn check_mcp_token_rate_limit(&self, token_id: &str) -> LumiResult<()> {
        self.mcp_rate_window.lock().charge(token_id, Instant::now())
    }

    /// Acquires per-tenant (4 max) ahead of global (16 max) MCP execution permits within 5s.
    pub async fn acquire_mcp_permits(
        &self,
        tenant: &TenantContext,
    ) -> LumiResult<(OwnedSemaphorePermit, OwnedSemaphorePermit)> {
        acquire_two_permits(
            &tenant.mcp_semaphore,
            &self.mcp_global_semaphore,
            SEMAPHORE_ACQUIRE_TIMEOUT,
            "MCP concurrency limit reached; please retry shortly",
        )
        .await
    }

    pub fn tenant_db_path(&self, user_id: &str) -> LumiResult<PathBuf> {
        if user_id.is_empty()
            || !user_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(LumiError::new(
                ErrorCode::Unauthorized,
                "Invalid server-derived user identifier",
            ));
        }
        Ok(self
            .data_dir
            .join("users")
            .join(user_id)
            .join("lumi.sqlite"))
    }

    pub fn backups_staging_root(&self) -> LumiResult<PathBuf> {
        let path = self.data_dir.join("backups");
        fs::create_dir_all(&path)?;
        if !fs::symlink_metadata(&path)?.file_type().is_dir() {
            return Err(LumiError::new(
                ErrorCode::StorageError,
                "Backup staging root is not a regular directory",
            ));
        }
        Ok(path)
    }

    fn load_tenant(&self, user_id: &str, control: &ControlStore) -> LumiResult<TenantContext> {
        let db_path = self.tenant_db_path(user_id)?;
        if let Some(existing) = self.opened.read().get(user_id) {
            return Ok(existing.clone());
        }

        let mut opened = self.opened.write();
        if let Some(existing) = opened.get(user_id) {
            return Ok(existing.clone());
        }

        let user_root = self.data_dir.join("users").join(user_id);
        fs::create_dir_all(&user_root)?;
        let store = Arc::new(UserStore::open(db_path)?);
        let cas = Arc::new(CasBlobStore::new(user_root.join("blobs"))?);
        let vault = Arc::new(SecretVault::new(user_root.join("secrets.json")));
        let roots = control.list_plugin_trust_roots()?;
        reconcile_tenant_trust_roots(&store, &vault, &roots)?;

        let ctx = TenantContext {
            store,
            cas,
            vault,
            heavy_parse_semaphore: Arc::new(Semaphore::new(MAX_TENANT_HEAVY_PARSES)),
            blob_stream_semaphore: Arc::new(Semaphore::new(MAX_TENANT_BLOB_STREAMS)),
            mcp_semaphore: Arc::new(Semaphore::new(MAX_TENANT_MCP_REQUESTS)),
        };
        opened.insert(user_id.to_owned(), ctx.clone());
        Ok(ctx)
    }

    pub fn sweep_revoked_trust_roots_across_tenants(&self, roots: &[PluginTrustRoot]) {
        let entries = match fs::read_dir(self.data_dir.join("users")) {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(%error, "Could not enumerate tenants for plugin trust reconciliation");
                return;
            }
        };
        for entry in entries {
            let result = (|| -> LumiResult<()> {
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    return Ok(());
                }
                let name = entry.file_name();
                let Some(user_id) = name.to_str() else {
                    return Ok(());
                };
                let Ok(db_path) = self.tenant_db_path(user_id) else {
                    return Ok(());
                };
                // Reuse a live vault's lock, and exclude concurrent opens/sweeps while
                // temporarily opening an unloaded store. Don't cache every user at boot.
                let opened = self.opened.upgradable_read();
                if let Some(ctx) = opened.get(user_id) {
                    return reconcile_tenant_trust_roots(&ctx.store, &ctx.vault, roots);
                }
                match fs::symlink_metadata(&db_path) {
                    Ok(meta) if !meta.file_type().is_file() => return Ok(()),
                    Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
                    Err(error) => return Err(error.into()),
                    Ok(_) => {}
                }
                let store = UserStore::open(&db_path)?;
                let vault = SecretVault::new(db_path.with_file_name("secrets.json"));
                reconcile_tenant_trust_roots(&store, &vault, roots)
            })();
            if let Err(error) = result {
                tracing::warn!(%error, "Plugin trust reconciliation failed for a tenant");
            }
        }
    }
}

fn reconcile_tenant_trust_roots(
    store: &UserStore,
    vault: &SecretVault,
    roots: &[PluginTrustRoot],
) -> LumiResult<()> {
    let disabled = FencedStoreView::new(store).reconcile_revoked_trust_roots(roots)?;
    let mut result = Ok(());
    for plugin_id in disabled {
        if let Err(error) = vault.remove_prefix(&format!("plugin/{plugin_id}/secret/")) {
            result = Err(error);
        }
    }
    result
}

pub struct AppState {
    pub tenants: TenantRegistry,
    pub control: ControlStore,
    pub ingestor: Arc<IngestionCoordinator>,
    pub ssrf_guard: SsrfGuard,
    pub translator: Arc<TranslationService>,
    pub ai: Arc<AiProviderService>,
    pub e2ee: Arc<E2eeSyncCoordinator>,
    pub heavy_parse_semaphore: Arc<Semaphore>,
    pub blob_stream_semaphore: Arc<Semaphore>,
    pub argon2_semaphore: Arc<Semaphore>,
    trusted_proxies: Vec<IpPrefix>,
    boot_secret: [u8; 16],
    client_auth_buckets: Box<[Mutex<TokenBucket>; CLIENT_AUTH_STRIPES]>,
    client_account_buckets: Box<[Mutex<TokenBucket>; CLIENT_ACCOUNT_STRIPES]>,
    user_e2ee_buckets: Box<[Mutex<TokenBucket>; USER_E2EE_STRIPES]>,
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
        let trusted_proxies_raw = std::env::var("LUMID_TRUSTED_PROXIES").unwrap_or_default();
        let trusted_proxies = parse_trusted_proxies(&trusted_proxies_raw);

        Self::open_with_trusted_proxies(
            data_dir,
            SsrfGuard::new(allowed),
            FetchConfig::default(),
            poll_ms,
            trusted_proxies,
        )
    }

    pub fn open_with_guard(
        data_dir: impl AsRef<Path>,
        guard: SsrfGuard,
        fetch_config: FetchConfig,
        poll_interval_ms: i64,
    ) -> LumiResult<Arc<Self>> {
        Self::open_with_trusted_proxies(data_dir, guard, fetch_config, poll_interval_ms, Vec::new())
    }

    pub fn open_with_trusted_proxies(
        data_dir: impl AsRef<Path>,
        guard: SsrfGuard,
        fetch_config: FetchConfig,
        poll_interval_ms: i64,
        trusted_proxies: Vec<IpPrefix>,
    ) -> LumiResult<Arc<Self>> {
        let root = data_dir.as_ref();
        let tenants = TenantRegistry::new(root.to_path_buf())?;
        let control = ControlStore::open(root.join("control.sqlite"))?;
        tenants.sweep_revoked_trust_roots_across_tenants(&control.list_plugin_trust_roots()?);
        let ingestor = IngestionCoordinator::with_poll_interval_ms(
            guard.clone(),
            fetch_config,
            poll_interval_ms,
        )?;
        let translator = Arc::new(TranslationService::new(guard.clone()));
        let ai = Arc::new(AiProviderService::new(guard.clone()));
        let e2ee = Arc::new(E2eeSyncCoordinator::new(guard.clone()));
        Ok(Arc::new(Self {
            tenants,
            control,
            ingestor,
            ssrf_guard: guard,
            translator,
            ai,
            e2ee,
            heavy_parse_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_HEAVY_PARSES)),
            blob_stream_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_BLOB_STREAMS)),
            argon2_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_ARGON2)),
            trusted_proxies,
            boot_secret: generate_boot_secret(),
            client_auth_buckets: new_bucket_array(CLIENT_AUTH_BUCKET_CAPACITY),
            client_account_buckets: new_bucket_array(CLIENT_ACCOUNT_BUCKET_CAPACITY),
            user_e2ee_buckets: new_bucket_array(USER_E2EE_BUCKET_CAPACITY),
        }))
    }

    fn is_trusted_proxy(&self, ip: IpAddr) -> bool {
        self.trusted_proxies
            .iter()
            .any(|prefix| prefix.contains(ip))
    }

    fn stripe_index(&self, domain: &str, parts: &[&str], len: usize) -> usize {
        let extra_cap: usize = parts.iter().map(|p| p.len() + 8).sum();
        let mut material = String::with_capacity(34 + domain.len() + extra_cap);
        for byte in self.boot_secret {
            let _ = write!(&mut material, "{byte:02x}");
        }
        material.push('|');
        material.push_str(domain);
        for part in parts {
            let _ = write!(&mut material, "|{}:{}", part.len(), part);
        }
        let digest = sha256_hex(&material);
        let head = u64::from_str_radix(&digest[..16], 16).unwrap_or(0);
        (head as usize) % len
    }

    /// Derives a normalized client bucket key (`v4:<ip>/32` or `v6:<prefix>::/64`).
    /// Forwarded headers (`X-Forwarded-For`, `X-Real-Ip`) are honored strictly when `peer_addr`
    /// matches `LUMID_TRUSTED_PROXIES`. Unit-test `oneshot()` requests lacking `ConnectInfo`
    /// map to `"local-direct"`.
    pub fn extract_client_bucket_key(
        &self,
        headers: &HeaderMap,
        peer_addr: Option<SocketAddr>,
    ) -> String {
        let Some(sock) = peer_addr else {
            return "local-direct".to_string();
        };
        let peer_ip = canonicalize_ip(sock.ip());
        if self.is_trusted_proxy(peer_ip) {
            let mut xff_entries: Vec<&str> = Vec::new();
            for val in headers.get_all("x-forwarded-for") {
                if let Ok(text) = val.to_str() {
                    for part in text.split(',') {
                        let trimmed = part.trim();
                        if !trimmed.is_empty() {
                            xff_entries.push(trimmed);
                        }
                    }
                }
            }
            let mut leftmost_trusted: Option<IpAddr> = None;
            for raw_entry in xff_entries.into_iter().rev() {
                let Some(ip) = parse_header_ip(raw_entry).map(canonicalize_ip) else {
                    leftmost_trusted = None;
                    break;
                };
                if !self.is_trusted_proxy(ip) {
                    return format_client_bucket_key(ip);
                }
                leftmost_trusted = Some(ip);
            }
            if let Some(ip) = leftmost_trusted {
                return format_client_bucket_key(ip);
            }
            if let Some(real_ip) = headers
                .get("x-real-ip")
                .and_then(|v| v.to_str().ok())
                .and_then(parse_header_ip)
                .map(canonicalize_ip)
            {
                if !self.is_trusted_proxy(real_ip) {
                    return format_client_bucket_key(real_ip);
                }
            }
        }
        format_client_bucket_key(peer_ip)
    }

    /// Eviction-proof fixed-array pre-login rate limiter evaluated BEFORE `argon2_semaphore`
    /// across `/auth/setup`, `/auth/login`, `/auth/activate`, and `/auth/register`.
    pub fn check_prelogin_rate_limit(&self, client_key: &str, username: &str) -> LumiResult<()> {
        let now = Instant::now();
        let norm_user = username.trim().to_ascii_lowercase();
        let client_idx = self.stripe_index("client_auth", &[client_key], CLIENT_AUTH_STRIPES);
        let acct_idx = self.stripe_index(
            "client_account",
            &[client_key, &norm_user],
            CLIENT_ACCOUNT_STRIPES,
        );

        let mut client_bucket = self.client_auth_buckets[client_idx].lock();
        refill_bucket(
            &mut client_bucket,
            now,
            CLIENT_AUTH_BUCKET_CAPACITY,
            CLIENT_AUTH_REFILL_PER_SEC,
        );
        if client_bucket.0 < 1.0 {
            return Err(LumiError::retryable(
                ErrorCode::RateLimited,
                "Too many authentication attempts from this client; please retry shortly",
            ));
        }

        let mut acct_bucket = self.client_account_buckets[acct_idx].lock();
        refill_bucket(
            &mut acct_bucket,
            now,
            CLIENT_ACCOUNT_BUCKET_CAPACITY,
            CLIENT_ACCOUNT_REFILL_PER_SEC,
        );
        if acct_bucket.0 < 1.0 {
            return Err(LumiError::retryable(
                ErrorCode::RateLimited,
                "Too many authentication attempts for this account; please retry shortly",
            ));
        }

        client_bucket.0 -= 1.0;
        acct_bucket.0 -= 1.0;
        Ok(())
    }

    /// Eviction-proof fixed-array per-user rate limiter for authenticated E2EE Argon2 routes
    /// (`/e2ee/configure` with passphrase, `/e2ee/unlock`, `/e2ee/rotate-passphrase`).
    pub fn acquire_user_e2ee_slot(&self, verified_user_id: &str) -> LumiResult<()> {
        let now = Instant::now();
        let idx = self.stripe_index("user_e2ee", &[verified_user_id], USER_E2EE_STRIPES);
        let mut bucket = self.user_e2ee_buckets[idx].lock();
        refill_bucket(
            &mut bucket,
            now,
            USER_E2EE_BUCKET_CAPACITY,
            USER_E2EE_REFILL_PER_SEC,
        );
        if bucket.0 < 1.0 {
            return Err(LumiError::retryable(
                ErrorCode::RateLimited,
                "Too many E2EE passphrase attempts; please wait briefly",
            ));
        }
        bucket.0 -= 1.0;
        Ok(())
    }

    /// Acquires a bounded global Argon2 execution permit (4 concurrent max, 5s timeout).
    pub async fn acquire_argon2_permit(&self) -> LumiResult<OwnedSemaphorePermit> {
        tokio::time::timeout(
            SEMAPHORE_ACQUIRE_TIMEOUT,
            Arc::clone(&self.argon2_semaphore).acquire_owned(),
        )
        .await
        .map_err(|_| {
            LumiError::retryable(
                ErrorCode::RateLimited,
                "Authentication service busy; please retry shortly",
            )
        })?
        .map_err(|_| LumiError::new(ErrorCode::Internal, "Argon2 semaphore closed"))
    }

    /// Acquires per-tenant (2 max) ahead of global (4 max) heavy-parse permits within 5s.
    pub async fn acquire_heavy_parse_permits(
        &self,
        tenant: &TenantContext,
    ) -> LumiResult<(OwnedSemaphorePermit, OwnedSemaphorePermit)> {
        acquire_two_permits(
            &tenant.heavy_parse_semaphore,
            &self.heavy_parse_semaphore,
            SEMAPHORE_ACQUIRE_TIMEOUT,
            "Import parser busy; please retry shortly",
        )
        .await
    }

    /// Acquires per-tenant (4 max) ahead of global (16 max) blob-stream permits within 5s.
    pub async fn acquire_blob_stream_permits(
        &self,
        tenant: &TenantContext,
    ) -> LumiResult<(OwnedSemaphorePermit, OwnedSemaphorePermit)> {
        acquire_two_permits(
            &tenant.blob_stream_semaphore,
            &self.blob_stream_semaphore,
            SEMAPHORE_ACQUIRE_TIMEOUT,
            "Blob stream concurrency limit reached; please retry shortly",
        )
        .await
    }

    pub fn data_dir(&self) -> &Path {
        &self.tenants.data_dir
    }

    /// Resolves the isolated SQLite store, CAS blob directory, SecretVault, and per-tenant
    /// semaphores for a server-verified `user_id`. Rejects path-unsafe characters as defense in depth.
    pub fn tenant(&self, verified_user_id: &str) -> LumiResult<TenantContext> {
        self.tenants.load_tenant(verified_user_id, &self.control)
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

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn ip_prefix_parsing_and_matching() {
        let v4_net = IpPrefix::parse("10.0.0.0/8").unwrap();
        assert!(v4_net.contains("10.42.1.7".parse().unwrap()));
        assert!(v4_net.contains("::ffff:10.42.1.7".parse().unwrap()));
        assert!(!v4_net.contains("192.168.1.1".parse().unwrap()));

        let v6_net = IpPrefix::parse("2001:db8:abcd::/48").unwrap();
        assert!(v6_net.contains("2001:db8:abcd:9999::1".parse().unwrap()));
        assert!(!v6_net.contains("2001:db8:ffff::1".parse().unwrap()));

        let host = IpPrefix::parse("127.0.0.1").unwrap();
        assert!(host.contains("127.0.0.1".parse().unwrap()));
        assert!(!host.contains("127.0.0.2".parse().unwrap()));

        assert!(IpPrefix::parse("10.0.0.1/33").is_none());
        assert!(IpPrefix::parse("2001:db8::/129").is_none());
        assert!(IpPrefix::parse("not-an-ip").is_none());
    }

    #[test]
    fn client_bucket_key_honors_trusted_proxies_only() {
        let dir = tempdir().unwrap();
        let untrusted = AppState::open_with_trusted_proxies(
            dir.path(),
            SsrfGuard::default(),
            FetchConfig::default(),
            60_000,
            Vec::new(),
        )
        .unwrap();

        let mut hdrs = HeaderMap::new();
        hdrs.insert(
            "x-forwarded-for",
            HeaderValue::from_static("198.51.100.1, 203.0.113.55"),
        );
        let peer: SocketAddr = "127.0.0.1:41234".parse().unwrap();

        assert_eq!(
            untrusted.extract_client_bucket_key(&hdrs, None),
            "local-direct"
        );
        assert_eq!(
            untrusted.extract_client_bucket_key(&hdrs, Some(peer)),
            "v4:127.0.0.1/32"
        );

        let trusted = AppState::open_with_trusted_proxies(
            dir.path(),
            SsrfGuard::default(),
            FetchConfig::default(),
            60_000,
            parse_trusted_proxies("127.0.0.1, 10.0.0.0/8"),
        )
        .unwrap();
        // Rightmost non-trusted proxy wins, defeating spoofed leftmost XFF entry
        assert_eq!(
            trusted.extract_client_bucket_key(&hdrs, Some(peer)),
            "v4:203.0.113.55/32"
        );

        let mut v6_hdrs = HeaderMap::new();
        v6_hdrs.insert(
            "x-forwarded-for",
            HeaderValue::from_static("2001:db8:12:34:5678:9abc:def0:1, 10.1.2.3"),
        );
        assert_eq!(
            trusted.extract_client_bucket_key(&v6_hdrs, Some(peer)),
            "v6:2001:db8:12:34::/64"
        );
    }

    #[test]
    fn x_real_ip_cannot_select_another_trusted_proxy_bucket() {
        let dir = tempdir().unwrap();
        let state = AppState::open_with_trusted_proxies(
            dir.path(),
            SsrfGuard::default(),
            FetchConfig::default(),
            60_000,
            parse_trusted_proxies("127.0.0.1, 10.0.0.0/8"),
        )
        .unwrap();
        let peer = Some("10.1.2.3:41234".parse().unwrap());
        let mut headers = HeaderMap::new();
        for raw in ["::ffff:127.0.0.1", "[::ffff:127.0.0.1]:8080", "127.0.0.1"] {
            headers.insert("x-real-ip", HeaderValue::from_static(raw));
            assert_eq!(
                state.extract_client_bucket_key(&headers, peer),
                "v4:10.1.2.3/32"
            );
        }
        for raw in ["[2001:db8::1]", "[2001:db8::1]:8080"] {
            headers.insert("x-real-ip", HeaderValue::from_static(raw));
            assert_eq!(
                state.extract_client_bucket_key(&headers, peer),
                "v6:2001:db8:0:0::/64"
            );
        }
    }

    #[test]
    fn mcp_token_rate_limit_is_per_token_and_resets_after_one_minute() {
        let dir = tempdir().unwrap();
        let registry = TenantRegistry::new(dir.path().to_path_buf()).unwrap();
        for _ in 0..60 {
            registry.check_mcp_token_rate_limit("first").unwrap();
        }
        assert_eq!(
            registry
                .check_mcp_token_rate_limit("first")
                .unwrap_err()
                .code(),
            ErrorCode::RateLimited
        );
        registry.check_mcp_token_rate_limit("second").unwrap();
        let mut window = registry.mcp_rate_window.lock();
        let next_window_start = window.started + MCP_TOKEN_WINDOW;
        window.charge("first", next_window_start).unwrap();
    }

    #[test]
    fn startup_removes_stale_selfcheck_directories_only() {
        let dir = tempdir().unwrap();
        let backups = dir.path().join("backups");
        let stale = backups.join(".selfcheck-interrupted");
        let saved = backups.join("saved");
        fs::create_dir_all(&stale).unwrap();
        fs::write(stale.join("partial.sqlite"), b"incomplete").unwrap();
        fs::create_dir(&saved).unwrap();
        TenantRegistry::new(dir.path().to_path_buf()).unwrap();
        assert!(!stale.exists());
        assert!(saved.is_dir());
    }
}
