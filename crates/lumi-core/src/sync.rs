use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use reqwest::{header::AUTHORIZATION, redirect::Policy, Client, StatusCode};
use tokio::sync::{watch, Mutex as AsyncMutex, Notify};
use url::Url;

use crate::db::now_ms;
use crate::db::user::{SyncPeerRecord, UserStore};
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    AuthSuccessResponse, ConfigureSyncRequest, LoginRequest, SyncPullResponse, SyncPushRequest,
    SyncPushResponse, SyncRunState, SyncStatusSnapshot, UserSummary,
};
use crate::secrets::SecretVault;

pub const DEFAULT_SYNC_PEER_KEY: &str = "lumid_primary";
const SYNC_TOKEN_VAULT_KEY: &str = "desktop.lumid_primary.session_token";
const SYNC_PAGE_LIMIT: usize = 200;
const SYNC_MAX_BYTES: usize = 900 * 1024;
const MAX_PAGES_PER_CYCLE: usize = 50;

#[derive(Debug, Clone, Default)]
pub struct SyncCycleReport {
    pub pushed_events: usize,
    pub pulled_accepted: usize,
    pub remote_head_seq: Option<i64>,
}

/// Dedicated HTTP client for Desktop <-> `lumid` delta event sync.
/// Disables HTTP redirects so `Authorization: Bearer` tokens can never be redirected off-origin,
/// while allowing LAN / Tailscale / localhost self-hosted `lumid` addresses configured by the user.
#[derive(Clone)]
pub struct SyncHttpClient {
    client: Client,
}

impl SyncHttpClient {
    pub fn new() -> LumiResult<Self> {
        let client = Client::builder()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .user_agent("LumiRSS-DesktopSync/3.0")
            .build()
            .map_err(|e| {
                LumiError::new(
                    ErrorCode::Internal,
                    format!("Failed to initialize sync HTTP client: {e}"),
                )
            })?;
        Ok(Self { client })
    }

    pub fn normalize_server_url(raw: &str) -> LumiResult<String> {
        let trimmed = raw.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "lumid server URL is required",
            ));
        }
        let parsed = Url::parse(trimmed).map_err(|e| {
            LumiError::new(
                ErrorCode::ValidationFailed,
                format!("Invalid lumid server URL: {e}"),
            )
        })?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "lumid server URL must use http:// or https://",
            ));
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Credentials must not be embedded in lumid server URL",
            ));
        }
        if parsed.host_str().is_none() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "lumid server URL is missing host",
            ));
        }
        Ok(parsed.as_str().trim_end_matches('/').to_string())
    }

    pub async fn login(
        &self,
        base_url: &str,
        username: &str,
        password: &str,
    ) -> LumiResult<AuthSuccessResponse> {
        let endpoint = format!("{base_url}/api/v1/auth/login");
        let resp = self
            .client
            .post(&endpoint)
            .json(&LoginRequest {
                username: username.to_string(),
                password: password.to_string(),
            })
            .send()
            .await
            .map_err(|e| {
                LumiError::retryable(
                    ErrorCode::FetchFailed,
                    format!("Unable to connect to lumid server: {e}"),
                )
            })?;

        if resp.status() == StatusCode::UNAUTHORIZED {
            return Err(LumiError::new(
                ErrorCode::InvalidCredentials,
                "Invalid lumid username or password",
            ));
        }
        if !resp.status().is_success() {
            return Err(LumiError::new(
                ErrorCode::FetchFailed,
                format!("lumid login failed with HTTP {}", resp.status().as_u16()),
            ));
        }

        resp.json::<AuthSuccessResponse>().await.map_err(|e| {
            LumiError::new(
                ErrorCode::ParseFailed,
                format!("Invalid login response from lumid: {e}"),
            )
        })
    }

    pub async fn verify_me(&self, base_url: &str, token: &str) -> LumiResult<UserSummary> {
        let endpoint = format!("{base_url}/api/v1/auth/me");
        let resp = self
            .client
            .get(&endpoint)
            .header(AUTHORIZATION, format!("Bearer {}", token.trim()))
            .send()
            .await
            .map_err(|e| {
                LumiError::retryable(
                    ErrorCode::FetchFailed,
                    format!("Unable to reach lumid server: {e}"),
                )
            })?;

        if resp.status() == StatusCode::UNAUTHORIZED {
            return Err(LumiError::new(
                ErrorCode::Unauthorized,
                "lumid sync session token is invalid or expired",
            ));
        }
        if !resp.status().is_success() {
            return Err(LumiError::new(
                ErrorCode::FetchFailed,
                format!(
                    "lumid session verification returned HTTP {}",
                    resp.status().as_u16()
                ),
            ));
        }

        resp.json::<UserSummary>().await.map_err(|e| {
            LumiError::new(
                ErrorCode::ParseFailed,
                format!("Invalid /auth/me payload from lumid: {e}"),
            )
        })
    }

    pub async fn pull(
        &self,
        base_url: &str,
        token: &str,
        after_seq: i64,
        limit: usize,
    ) -> LumiResult<SyncPullResponse> {
        let endpoint = format!("{base_url}/api/v1/sync/pull?after_seq={after_seq}&limit={limit}");
        let resp = self
            .client
            .get(&endpoint)
            .header(AUTHORIZATION, format!("Bearer {}", token.trim()))
            .send()
            .await
            .map_err(|e| {
                LumiError::retryable(
                    ErrorCode::FetchFailed,
                    format!("Sync pull transport error: {e}"),
                )
            })?;

        if resp.status() == StatusCode::UNAUTHORIZED {
            return Err(LumiError::new(
                ErrorCode::Unauthorized,
                "Remote lumid session expired or unauthorized (401)",
            ));
        }
        if !resp.status().is_success() {
            return Err(LumiError::retryable(
                ErrorCode::FetchFailed,
                format!("Sync pull failed with HTTP {}", resp.status().as_u16()),
            ));
        }

        resp.json::<SyncPullResponse>().await.map_err(|e| {
            LumiError::new(
                ErrorCode::ParseFailed,
                format!("Invalid sync pull JSON payload: {e}"),
            )
        })
    }

    pub async fn push(
        &self,
        base_url: &str,
        token: &str,
        req: &SyncPushRequest,
    ) -> LumiResult<SyncPushResponse> {
        let endpoint = format!("{base_url}/api/v1/sync/push");
        let resp = self
            .client
            .post(&endpoint)
            .header(AUTHORIZATION, format!("Bearer {}", token.trim()))
            .json(req)
            .send()
            .await
            .map_err(|e| {
                LumiError::retryable(
                    ErrorCode::FetchFailed,
                    format!("Sync push transport error: {e}"),
                )
            })?;

        if resp.status() == StatusCode::UNAUTHORIZED {
            return Err(LumiError::new(
                ErrorCode::Unauthorized,
                "Remote lumid session expired or unauthorized (401)",
            ));
        }
        if !resp.status().is_success() {
            return Err(LumiError::retryable(
                ErrorCode::FetchFailed,
                format!("Sync push failed with HTTP {}", resp.status().as_u16()),
            ));
        }

        resp.json::<SyncPushResponse>().await.map_err(|e| {
            LumiError::new(
                ErrorCode::ParseFailed,
                format!("Invalid sync push JSON payload: {e}"),
            )
        })
    }
}

type SyncAppliedCallback = Arc<dyn Fn(usize) + Send + Sync>;

/// Coordinates incremental delta event synchronization between a local Desktop `UserStore`
/// and a remote `lumid` server with singleflight locking, multi-page catch-up, epoch detection,
/// and exponential reconnect backoff.
pub struct DesktopSyncCoordinator {
    store: Arc<UserStore>,
    vault: Arc<SecretVault>,
    http: SyncHttpClient,
    run_lock: AsyncMutex<()>,
    is_syncing: AtomicBool,
    wake_notify: Arc<Notify>,
    on_applied: Option<SyncAppliedCallback>,
}

impl DesktopSyncCoordinator {
    pub fn new(
        store: Arc<UserStore>,
        vault: Arc<SecretVault>,
        on_applied: Option<SyncAppliedCallback>,
    ) -> LumiResult<Arc<Self>> {
        Ok(Arc::new(Self {
            store,
            vault,
            http: SyncHttpClient::new()?,
            run_lock: AsyncMutex::new(()),
            is_syncing: AtomicBool::new(false),
            wake_notify: Arc::new(Notify::new()),
            on_applied,
        }))
    }

    pub fn notify_local_mutation(&self) {
        self.wake_notify.notify_one();
    }

    pub async fn status(&self) -> LumiResult<SyncStatusSnapshot> {
        let store = Arc::clone(&self.store);
        let vault = Arc::clone(&self.vault);
        let syncing = self.is_syncing.load(Ordering::SeqCst);

        tokio::task::spawn_blocking(move || {
            let peer = store.read_sync_peer(DEFAULT_SYNC_PEER_KEY)?;
            let has_token = vault
                .get(SYNC_TOKEN_VAULT_KEY)?
                .is_some_and(|t| !t.trim().is_empty());
            Ok(build_status_snapshot(peer.as_ref(), has_token, syncing))
        })
        .await
        .map_err(|e| LumiError::new(ErrorCode::Internal, format!("Sync status join error: {e}")))?
    }

    pub async fn has_active_remote_sync(&self) -> bool {
        self.status()
            .await
            .map(|s| s.enabled && s.server_url.is_some() && s.state != SyncRunState::AuthRequired)
            .unwrap_or(false)
    }

    pub async fn configure(&self, req: ConfigureSyncRequest) -> LumiResult<SyncStatusSnapshot> {
        if !req.enabled && req.server_url.trim().is_empty() {
            let store = Arc::clone(&self.store);
            tokio::task::spawn_blocking(move || {
                if let Some(existing) = store.read_sync_peer(DEFAULT_SYNC_PEER_KEY)? {
                    let _ = store.save_sync_peer_config(
                        DEFAULT_SYNC_PEER_KEY,
                        &existing.server_url,
                        existing.remote_user_id.as_deref(),
                        existing.remote_username.as_deref(),
                        false,
                    )?;
                }
                Ok::<(), LumiError>(())
            })
            .await
            .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;
            return self.status().await;
        }

        let base_url = SyncHttpClient::normalize_server_url(&req.server_url)?;
        let mut verified_user: Option<UserSummary> = None;

        if let (Some(uname), Some(pw)) = (
            req.username
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            req.password.as_deref().filter(|s| !s.is_empty()),
        ) {
            let auth = self.http.login(&base_url, uname, pw).await?;
            let vault = Arc::clone(&self.vault);
            let tok = auth.session_token;
            tokio::task::spawn_blocking(move || vault.put(SYNC_TOKEN_VAULT_KEY, &tok))
                .await
                .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;
            verified_user = Some(auth.user);
        } else if let Some(explicit_tok) = req
            .session_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let user = self.http.verify_me(&base_url, explicit_tok).await?;
            let vault = Arc::clone(&self.vault);
            let tok = explicit_tok.to_string();
            tokio::task::spawn_blocking(move || vault.put(SYNC_TOKEN_VAULT_KEY, &tok))
                .await
                .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;
            verified_user = Some(user);
        } else if req.enabled {
            let vault = Arc::clone(&self.vault);
            let stored_tok = tokio::task::spawn_blocking(move || vault.get(SYNC_TOKEN_VAULT_KEY))
                .await
                .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;
            let Some(tok) = stored_tok.filter(|t| !t.trim().is_empty()) else {
                return Err(LumiError::new(
                    ErrorCode::Unauthorized,
                    "Please provide username/password or a valid session token to enable lumid sync",
                ));
            };
            verified_user = Some(self.http.verify_me(&base_url, &tok).await?);
        }

        let store = Arc::clone(&self.store);
        let base_clone = base_url.clone();
        let uid = verified_user.as_ref().map(|u| u.id.clone());
        let uname = verified_user.as_ref().map(|u| u.username.clone());
        let enabled = req.enabled;
        tokio::task::spawn_blocking(move || {
            store.save_sync_peer_config(
                DEFAULT_SYNC_PEER_KEY,
                &base_clone,
                uid.as_deref(),
                uname.as_deref(),
                enabled,
            )
        })
        .await
        .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

        if req.enabled {
            let _ = self.sync_now(true).await?;
        }

        self.status().await
    }

    pub async fn sync_now(&self, ignore_backoff: bool) -> LumiResult<SyncCycleReport> {
        let _guard = self.run_lock.lock().await;
        self.is_syncing.store(true, Ordering::SeqCst);
        let result = self.run_cycle_locked(ignore_backoff).await;
        self.is_syncing.store(false, Ordering::SeqCst);
        result
    }

    async fn run_cycle_locked(&self, ignore_backoff: bool) -> LumiResult<SyncCycleReport> {
        let store = Arc::clone(&self.store);
        let vault = Arc::clone(&self.vault);
        let (peer_opt, token_opt) = tokio::task::spawn_blocking(move || -> LumiResult<_> {
            let peer = store.read_sync_peer(DEFAULT_SYNC_PEER_KEY)?;
            let tok = vault.get(SYNC_TOKEN_VAULT_KEY)?;
            Ok((peer, tok))
        })
        .await
        .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

        let Some(mut peer) = peer_opt else {
            return Ok(SyncCycleReport::default());
        };
        if !peer.enabled {
            return Ok(SyncCycleReport::default());
        }

        let now = now_ms();
        if !ignore_backoff {
            if peer.auth_paused {
                return Ok(SyncCycleReport::default());
            }
            if let Some(until) = peer.backoff_until {
                if until > now && until <= now + 24 * 60 * 60 * 1_000 {
                    return Ok(SyncCycleReport::default());
                }
            }
        }

        let Some(token) = token_opt.filter(|t| !t.trim().is_empty()) else {
            let store_err = Arc::clone(&self.store);
            let _ = tokio::task::spawn_blocking(move || {
                store_err.record_sync_failure(
                    DEFAULT_SYNC_PEER_KEY,
                    "Missing lumid session token; please sign in again",
                    true,
                    now,
                )
            })
            .await;
            return Err(LumiError::new(
                ErrorCode::Unauthorized,
                "Missing lumid sync session token",
            ));
        };

        let cycle_res = self.execute_push_and_pull(&mut peer, &token).await;
        match cycle_res {
            Ok(report) => {
                if report.pulled_accepted > 0 {
                    if let Some(ref cb) = self.on_applied {
                        cb(report.pulled_accepted);
                    }
                }
                Ok(report)
            }
            Err(err) => {
                let is_auth = matches!(
                    err.code(),
                    ErrorCode::Unauthorized | ErrorCode::InvalidCredentials
                );
                let msg = err.to_string();
                let store_err = Arc::clone(&self.store);
                let _ = tokio::task::spawn_blocking(move || {
                    store_err.record_sync_failure(DEFAULT_SYNC_PEER_KEY, &msg, is_auth, now_ms())
                })
                .await;
                Err(err)
            }
        }
    }

    async fn execute_push_and_pull(
        &self,
        peer: &mut SyncPeerRecord,
        token: &str,
    ) -> LumiResult<SyncCycleReport> {
        let base_url = peer.server_url.clone();

        // 1. Initial pull probe to detect server DB epoch change or cursor regression before pushing
        let mut initial_pull = self
            .http
            .pull(
                &base_url,
                token,
                peer.last_pulled_remote_seq,
                SYNC_PAGE_LIMIT,
            )
            .await?;

        let epoch_mismatch = !initial_pull.store_epoch.is_empty()
            && peer
                .remote_store_epoch
                .as_deref()
                .is_some_and(|prev| !prev.is_empty() && prev != initial_pull.store_epoch);
        let seq_regressed = initial_pull.head_seq < peer.last_pulled_remote_seq;

        if epoch_mismatch || seq_regressed {
            let store_rst = Arc::clone(&self.store);
            let new_epoch = initial_pull.store_epoch.clone();
            tokio::task::spawn_blocking(move || {
                store_rst.reset_sync_cursors_for_epoch(DEFAULT_SYNC_PEER_KEY, &new_epoch)
            })
            .await
            .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

            peer.remote_store_epoch = Some(initial_pull.store_epoch.clone());
            peer.last_pulled_remote_seq = 0;
            peer.last_pushed_local_seq = 0;
            initial_pull = self.http.pull(&base_url, token, 0, SYNC_PAGE_LIMIT).await?;
        }

        // 2. Push locally-originated events (`origin_peer != DEFAULT_SYNC_PEER_KEY`) in byte-bounded batches
        let mut total_pushed = 0usize;
        let mut push_cursor = peer.last_pushed_local_seq;
        for _ in 0..MAX_PAGES_PER_CYCLE {
            let store_push = Arc::clone(&self.store);
            let (batch, raw_commands, max_scanned_seq) = tokio::task::spawn_blocking(move || {
                store_push.pull_local_events_with_raw_for_push(
                    DEFAULT_SYNC_PEER_KEY,
                    push_cursor,
                    SYNC_PAGE_LIMIT,
                    SYNC_MAX_BYTES,
                )
            })
            .await
            .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

            if batch.is_empty() && max_scanned_seq <= push_cursor {
                break;
            }

            let mut remote_head = initial_pull.head_seq;
            let mut remote_epoch = if initial_pull.store_epoch.is_empty() {
                None
            } else {
                Some(initial_pull.store_epoch.clone())
            };

            if !batch.is_empty() {
                let batch_len = batch.len();
                let push_resp = self
                    .http
                    .push(
                        &base_url,
                        token,
                        &SyncPushRequest {
                            protocol_version: crate::models::PROTOCOL_VERSION,
                            events: batch,
                            raw_commands: if raw_commands.is_empty() {
                                None
                            } else {
                                Some(raw_commands)
                            },
                        },
                    )
                    .await?;
                if !push_resp.rejected.is_empty() {
                    tracing::warn!(
                        rejected_count = push_resp.rejected.len(),
                        first_event_id = %push_resp.rejected[0].event_id,
                        first_message = %push_resp.rejected[0].message,
                        "remote lumid rejected one or more pushed sync events"
                    );
                }
                total_pushed += batch_len;
                remote_head = push_resp.head_seq;
                if !push_resp.store_epoch.is_empty() {
                    remote_epoch = Some(push_resp.store_epoch);
                }
            }

            push_cursor = max_scanned_seq;
            let store_adv = Arc::clone(&self.store);
            tokio::task::spawn_blocking(move || {
                store_adv.advance_sync_push_cursor(
                    DEFAULT_SYNC_PEER_KEY,
                    push_cursor,
                    remote_head,
                    remote_epoch.as_deref(),
                )
            })
            .await
            .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;
        }

        // 3. Pull remote delta events in multi-page loop until completely caught up with `head_seq`
        let mut total_pulled_accepted = 0usize;
        let mut pull_cursor = peer.last_pulled_remote_seq;
        let mut pending_page = if total_pushed > 0 {
            // Re-pull so `head_seq` reflects our just-pushed events accurately
            Some(
                self.http
                    .pull(&base_url, token, pull_cursor, SYNC_PAGE_LIMIT)
                    .await?,
            )
        } else {
            Some(initial_pull)
        };

        let mut latest_remote_head = pull_cursor;
        for _ in 0..MAX_PAGES_PER_CYCLE {
            let page = match pending_page.take() {
                Some(p) => p,
                None => {
                    self.http
                        .pull(&base_url, token, pull_cursor, SYNC_PAGE_LIMIT)
                        .await?
                }
            };

            latest_remote_head = page.head_seq;
            let batch_max_seq = page
                .events
                .last()
                .map(|ev| ev.seq)
                .unwrap_or(pull_cursor)
                .max(pull_cursor);
            let page_empty = page.events.is_empty();

            let store_apply = Arc::clone(&self.store);
            let epoch_str = page.store_epoch.clone();
            let head_seq = page.head_seq;
            let events = page.events;
            let raw_commands = page.raw_commands;
            let accepted = tokio::task::spawn_blocking(move || {
                store_apply.apply_pulled_batch_with_raw_and_advance_cursor(
                    DEFAULT_SYNC_PEER_KEY,
                    &epoch_str,
                    head_seq,
                    &events,
                    raw_commands.as_ref(),
                    batch_max_seq,
                    now_ms(),
                )
            })
            .await
            .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

            total_pulled_accepted += accepted;
            pull_cursor = batch_max_seq;

            if page_empty || pull_cursor >= head_seq {
                break;
            }
        }

        Ok(SyncCycleReport {
            pushed_events: total_pushed,
            pulled_accepted: total_pulled_accepted,
            remote_head_seq: Some(latest_remote_head),
        })
    }

    /// Background daemon loop for `apps/desktop`: polls remote `lumid` every `interval`,
    /// wakes immediately on local mutations (with 600ms debounce), backs off exponentially
    /// during network disconnects, and pauses automatically on 401 auth expiry.
    pub async fn run_daemon(
        self: Arc<Self>,
        interval: Duration,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let mut ticker = tokio::time::interval(interval);
        ticker.tick().await;

        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        tracing::info!("desktop remote sync daemon shutting down cleanly");
                        break;
                    }
                }
                _ = self.wake_notify.notified() => {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    let _ = self.sync_now(false).await;
                }
                _ = ticker.tick() => {
                    let _ = self.sync_now(false).await;
                }
            }
        }
    }
}

fn build_status_snapshot(
    peer: Option<&SyncPeerRecord>,
    has_token: bool,
    is_syncing: bool,
) -> SyncStatusSnapshot {
    let Some(p) = peer else {
        return SyncStatusSnapshot {
            enabled: false,
            state: SyncRunState::Disabled,
            server_url: None,
            remote_user_id: None,
            remote_username: None,
            last_pulled_remote_seq: 0,
            last_pushed_local_seq: 0,
            remote_head_seq: None,
            last_synced_at: None,
            backoff_until: None,
            last_error: None,
        };
    };

    let now = now_ms();
    let state = if !p.enabled {
        SyncRunState::Disabled
    } else if !has_token || p.auth_paused {
        SyncRunState::AuthRequired
    } else if is_syncing {
        SyncRunState::Syncing
    } else if p.backoff_until.is_some_and(|b| b > now) {
        SyncRunState::Backoff
    } else {
        SyncRunState::Idle
    };

    SyncStatusSnapshot {
        enabled: p.enabled,
        state,
        server_url: Some(p.server_url.clone()),
        remote_user_id: p.remote_user_id.clone(),
        remote_username: p.remote_username.clone(),
        last_pulled_remote_seq: p.last_pulled_remote_seq,
        last_pushed_local_seq: p.last_pushed_local_seq,
        remote_head_seq: p.remote_head_seq,
        last_synced_at: p.last_synced_at,
        backoff_until: p.backoff_until,
        last_error: p.last_error.clone(),
    }
}
