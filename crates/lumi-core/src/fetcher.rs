use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use rand::Rng;
use reqwest::{
    dns::{Addrs, Name, Resolve, Resolving},
    header::{
        HeaderMap, HeaderValue, ACCEPT, ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED,
        LOCATION, RETRY_AFTER, USER_AGENT,
    },
    redirect::Policy,
    Client,
};
use tokio::sync::Semaphore;
use url::Url;

use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::net::{AllowlistPolicy, SsrfGuard};

pub const DEFAULT_FEED_MAX_BYTES: usize = 8 * 1024 * 1024;
pub const DEFAULT_ARTICLE_MAX_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_POLL_INTERVAL_MS: i64 = 15 * 60 * 1_000;
const MAX_HEADER_VALUE_LEN: usize = 1024;
const MAX_LOCATION_HEADER_LEN: usize = 2048;

#[derive(Debug, Clone)]
pub struct FetchConfig {
    pub max_redirects: usize,
    pub max_body_bytes: usize,
    pub connect_timeout: Duration,
    pub chunk_read_timeout: Duration,
    pub total_timeout: Duration,
    pub global_concurrency: usize,
    pub per_host_concurrency: usize,
    pub allow_https_to_http_downgrade: bool,
    pub user_agent: String,
}

impl Default for FetchConfig {
    fn default() -> Self {
        Self {
            max_redirects: 5,
            max_body_bytes: DEFAULT_FEED_MAX_BYTES,
            connect_timeout: Duration::from_secs(10),
            chunk_read_timeout: Duration::from_secs(10),
            total_timeout: Duration::from_secs(25),
            global_concurrency: 16,
            per_host_concurrency: 2,
            allow_https_to_http_downgrade: false,
            user_agent: "LumiRSS/3.0 (+https://github.com/paidethon/LumiRSS)".to_string(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct FetchConditionalHeaders {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

#[derive(Debug, Clone)]
pub enum FetchOutcome {
    Fetched {
        final_url: Url,
        status: u16,
        content_type: Option<String>,
        etag: Option<String>,
        last_modified: Option<String>,
        body: Vec<u8>,
    },
    NotModified {
        final_url: Url,
        etag: Option<String>,
        last_modified: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct FetchFailure {
    pub code: ErrorCode,
    pub message: String,
    pub http_status: Option<u16>,
    pub retry_after_ms: Option<i64>,
    pub retryable: bool,
}

impl FetchFailure {
    pub fn into_lumi_error(self) -> LumiError {
        if self.retryable {
            LumiError::retryable(self.code, self.message)
        } else {
            LumiError::new(self.code, self.message)
        }
    }
}

struct SsrfSafeDnsResolver {
    guard: Arc<SsrfGuard>,
}

impl Resolve for SsrfSafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let guard = Arc::clone(&self.guard);
        Box::pin(async move {
            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .collect();

            if resolved.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::AddrNotAvailable,
                    format!("Host '{host}' resolved to zero addresses"),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }

            // Fail-closed: if the host is not explicitly allow-listed (after port-level
            // syntax validation has already verified `(host, port)`), EVERY returned A/AAAA record
            // must be a public routable IP, defeating DNS rebinding and mixed-record Happy Eyeballs.
            if !guard.is_host_in_allowlist(&host) {
                for addr in &resolved {
                    if let Err(ssrf_err) = SsrfGuard::ensure_public_ip(addr.ip()) {
                        return Err(Box::new(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            ssrf_err.to_string(),
                        ))
                            as Box<dyn std::error::Error + Send + Sync>);
                    }
                }
            }

            let iter: Addrs = Box::new(resolved.into_iter());
            Ok(iter)
        })
    }
}

/// SSRF-hardened, bounded-concurrency HTTP fetcher supporting hop-by-hop redirect re-validation,
/// DNS-rebinding elimination, streaming post-decompression size limits, Conditional-GET (`304`),
/// `Retry-After`, and jittered exponential backoff.
pub struct SafeHttpFetcher {
    guard: Arc<SsrfGuard>,
    config: FetchConfig,
    client: Client,
    public_only_client: Client,
    global_sem: Arc<Semaphore>,
    host_sems: Mutex<HashMap<String, Arc<Semaphore>>>,
}

impl SafeHttpFetcher {
    pub fn new(guard: SsrfGuard, config: FetchConfig) -> LumiResult<Self> {
        let guard_arc = Arc::new(guard);
        let resolver = Arc::new(SsrfSafeDnsResolver {
            guard: Arc::clone(&guard_arc),
        });
        let public_only_resolver = Arc::new(SsrfSafeDnsResolver {
            guard: Arc::new(SsrfGuard::default()),
        });

        let client = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .connect_timeout(config.connect_timeout)
            .dns_resolver(resolver)
            .build()
            .map_err(|e| {
                LumiError::new(
                    ErrorCode::Internal,
                    format!("Failed to build HTTP client: {e}"),
                )
            })?;

        let public_only_client = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .connect_timeout(config.connect_timeout)
            .dns_resolver(public_only_resolver)
            .build()
            .map_err(|e| {
                LumiError::new(
                    ErrorCode::Internal,
                    format!("Failed to build public-only HTTP client: {e}"),
                )
            })?;

        Ok(Self {
            guard: guard_arc,
            global_sem: Arc::new(Semaphore::new(config.global_concurrency.max(1))),
            host_sems: Mutex::new(HashMap::new()),
            config,
            client,
            public_only_client,
        })
    }

    pub fn guard(&self) -> &SsrfGuard {
        &self.guard
    }

    pub fn config(&self) -> &FetchConfig {
        &self.config
    }

    fn host_semaphore(&self, host: &str) -> Arc<Semaphore> {
        let mut map = self.host_sems.lock();
        if map.len() > 256 {
            map.retain(|_, sem| Arc::strong_count(sem) > 1);
        }
        Arc::clone(
            map.entry(host.to_string()).or_insert_with(|| {
                Arc::new(Semaphore::new(self.config.per_host_concurrency.max(1)))
            }),
        )
    }

    pub async fn fetch_feed(
        &self,
        raw_url: &str,
        conditional: &FetchConditionalHeaders,
    ) -> Result<FetchOutcome, FetchFailure> {
        self.fetch_feed_with_policy(
            raw_url,
            conditional,
            AllowlistPolicy::PermitOperatorAllowlist,
        )
        .await
    }

    pub async fn fetch_feed_with_policy(
        &self,
        raw_url: &str,
        conditional: &FetchConditionalHeaders,
        policy: AllowlistPolicy,
    ) -> Result<FetchOutcome, FetchFailure> {
        self.fetch_with_limit_and_policy(
            raw_url,
            conditional,
            self.config.max_body_bytes,
            "application/feed+json, application/atom+xml, application/rss+xml, application/xml, text/xml;q=0.9, text/html;q=0.8, */*;q=0.5",
            policy,
        )
        .await
    }

    pub async fn fetch_html_page(
        &self,
        raw_url: &str,
        max_bytes: usize,
    ) -> Result<FetchOutcome, FetchFailure> {
        self.fetch_html_page_with_policy(
            raw_url,
            max_bytes,
            AllowlistPolicy::PermitOperatorAllowlist,
        )
        .await
    }

    pub async fn fetch_html_page_with_policy(
        &self,
        raw_url: &str,
        max_bytes: usize,
        policy: AllowlistPolicy,
    ) -> Result<FetchOutcome, FetchFailure> {
        self.fetch_with_limit_and_policy(
            raw_url,
            &FetchConditionalHeaders::default(),
            max_bytes,
            "text/html, application/xhtml+xml;q=0.9, */*;q=0.5",
            policy,
        )
        .await
    }

    pub async fn fetch_with_limit(
        &self,
        raw_url: &str,
        conditional: &FetchConditionalHeaders,
        max_body_bytes: usize,
        accept_header: &'static str,
    ) -> Result<FetchOutcome, FetchFailure> {
        self.fetch_with_limit_and_policy(
            raw_url,
            conditional,
            max_body_bytes,
            accept_header,
            AllowlistPolicy::PermitOperatorAllowlist,
        )
        .await
    }

    pub async fn fetch_with_limit_and_policy(
        &self,
        raw_url: &str,
        conditional: &FetchConditionalHeaders,
        max_body_bytes: usize,
        accept_header: &'static str,
        policy: AllowlistPolicy,
    ) -> Result<FetchOutcome, FetchFailure> {
        let hop0 = self
            .guard
            .validate_url_syntax_with_policy(raw_url, policy)
            .map_err(|err| FetchFailure {
                code: err.code(),
                message: err.to_string(),
                http_status: None,
                retry_after_ms: None,
                retryable: false,
            })?;

        // Acquire per-host permit BEFORE global permit to prevent a single slow host
        // from monopolizing all global workers (head-of-line blocking elimination).
        let host_sem = self.host_semaphore(&hop0.host);
        let _host_permit = host_sem.acquire_owned().await.map_err(|_| FetchFailure {
            code: ErrorCode::Internal,
            message: "Per-host concurrency limiter closed".into(),
            http_status: None,
            retry_after_ms: None,
            retryable: true,
        })?;

        let _global_permit = Arc::clone(&self.global_sem)
            .acquire_owned()
            .await
            .map_err(|_| FetchFailure {
                code: ErrorCode::Internal,
                message: "Global concurrency limiter closed".into(),
                http_status: None,
                retry_after_ms: None,
                retryable: true,
            })?;

        let total_deadline = self.config.total_timeout;
        tokio::time::timeout(
            total_deadline,
            self.execute_redirect_chain(hop0, conditional, max_body_bytes, accept_header, policy),
        )
        .await
        .map_err(|_| FetchFailure {
            code: ErrorCode::FetchFailed,
            message: format!("HTTP fetch timed out after {}s", total_deadline.as_secs()),
            http_status: None,
            retry_after_ms: None,
            retryable: true,
        })?
    }

    async fn execute_redirect_chain(
        &self,
        hop0: crate::net::ValidatedUrlSyntax,
        conditional: &FetchConditionalHeaders,
        max_body_bytes: usize,
        accept_header: &'static str,
        policy: AllowlistPolicy,
    ) -> Result<FetchOutcome, FetchFailure> {
        let initial_allowlisted = hop0.is_allowlisted;
        let initial_origin = hop0.url.origin();
        let mut current = hop0;
        let active_client = match policy {
            AllowlistPolicy::PermitOperatorAllowlist => &self.client,
            AllowlistPolicy::PublicOnly => &self.public_only_client,
        };

        for hop in 0..=self.config.max_redirects {
            let same_origin_as_initial = current.url.origin() == initial_origin;
            let mut req = active_client
                .get(current.url.as_str())
                .header(USER_AGENT, &self.config.user_agent)
                .header(ACCEPT, accept_header);

            let mut sent_conditional = false;
            if same_origin_as_initial {
                if let Some(etag_val) = sanitize_validator_header(conditional.etag.as_deref()) {
                    req = req.header(IF_NONE_MATCH, etag_val);
                    sent_conditional = true;
                }
                if let Some(lm_val) =
                    sanitize_validator_header(conditional.last_modified.as_deref())
                {
                    req = req.header(IF_MODIFIED_SINCE, lm_val);
                    sent_conditional = true;
                }
            }

            let mut resp = req.send().await.map_err(classify_reqwest_error)?;
            let status = resp.status();
            let status_u16 = status.as_u16();

            if matches!(status_u16, 301 | 302 | 303 | 307 | 308) {
                if hop >= self.config.max_redirects {
                    return Err(FetchFailure {
                        code: ErrorCode::FetchFailed,
                        message: format!(
                            "Exceeded maximum redirect hops ({})",
                            self.config.max_redirects
                        ),
                        http_status: Some(status_u16),
                        retry_after_ms: None,
                        retryable: false,
                    });
                }

                let loc_raw = resp
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.len() <= MAX_LOCATION_HEADER_LEN)
                    .ok_or_else(|| FetchFailure {
                        code: ErrorCode::FetchFailed,
                        message: format!(
                            "Redirect HTTP {status_u16} missing or oversized Location header"
                        ),
                        http_status: Some(status_u16),
                        retry_after_ms: None,
                        retryable: false,
                    })?;

                let next_url = current.url.join(loc_raw).map_err(|err| FetchFailure {
                    code: ErrorCode::ValidationFailed,
                    message: format!("Invalid redirect Location URL: {err}"),
                    http_status: Some(status_u16),
                    retry_after_ms: None,
                    retryable: false,
                })?;

                if current.url.scheme() == "https"
                    && next_url.scheme() == "http"
                    && !self.config.allow_https_to_http_downgrade
                {
                    return Err(FetchFailure {
                        code: ErrorCode::SsrfBlocked,
                        message: "Blocked insecure HTTPS to HTTP redirect downgrade".into(),
                        http_status: Some(status_u16),
                        retry_after_ms: None,
                        retryable: false,
                    });
                }

                let next_checked = self
                    .guard
                    .validate_url_syntax_with_policy(next_url.as_str(), policy)
                    .map_err(|err| FetchFailure {
                        code: err.code(),
                        message: err.to_string(),
                        http_status: Some(status_u16),
                        retry_after_ms: None,
                        retryable: false,
                    })?;

                // Prevent an untrusted public URL from 302-redirecting into an operator-allowlisted
                // internal service host (regardless of port).
                if !initial_allowlisted
                    && (next_checked.is_allowlisted
                        || self.guard.is_host_in_allowlist(&next_checked.host))
                {
                    return Err(FetchFailure {
                        code: ErrorCode::SsrfBlocked,
                        message:
                            "Blocked external redirect into allow-listed internal service host"
                                .into(),
                        http_status: Some(status_u16),
                        retry_after_ms: None,
                        retryable: false,
                    });
                }

                current = next_checked;
                continue;
            }

            if status_u16 == 304 {
                if !sent_conditional {
                    return Err(FetchFailure {
                        code: ErrorCode::FetchFailed,
                        message:
                            "Upstream returned unsolicited 304 Not Modified without validators"
                                .into(),
                        http_status: Some(304),
                        retry_after_ms: None,
                        retryable: true,
                    });
                }

                let new_etag =
                    extract_clean_header(resp.headers(), ETAG).or_else(|| conditional.etag.clone());
                let new_lm = extract_clean_header(resp.headers(), LAST_MODIFIED)
                    .or_else(|| conditional.last_modified.clone());
                return Ok(FetchOutcome::NotModified {
                    final_url: current.url,
                    etag: new_etag,
                    last_modified: new_lm,
                });
            }

            if !status.is_success() {
                let now = current_epoch_ms();
                let retry_after_ms = parse_retry_after_header(resp.headers(), now);
                let code = if status_u16 == 429 {
                    ErrorCode::RateLimited
                } else {
                    ErrorCode::FetchFailed
                };
                let retryable = matches!(status_u16, 408 | 425 | 429 | 500..=599);
                return Err(FetchFailure {
                    code,
                    message: format!("Upstream returned HTTP {status_u16}"),
                    http_status: Some(status_u16),
                    retry_after_ms,
                    retryable,
                });
            }

            if let Some(declared_len) = resp.content_length() {
                if declared_len > max_body_bytes as u64 {
                    return Err(FetchFailure {
                        code: ErrorCode::FetchFailed,
                        message: format!(
                            "Response Content-Length ({declared_len} bytes) exceeds limit ({max_body_bytes} bytes)"
                        ),
                        http_status: Some(status_u16),
                        retry_after_ms: None,
                        retryable: false,
                    });
                }
            }

            let content_type = extract_clean_header(resp.headers(), reqwest::header::CONTENT_TYPE);
            let etag = extract_clean_header(resp.headers(), ETAG);
            let last_modified = extract_clean_header(resp.headers(), LAST_MODIFIED);

            let initial_cap = resp
                .content_length()
                .map(|n| (n as usize).min(64 * 1024))
                .unwrap_or(16 * 1024);
            let mut body = Vec::with_capacity(initial_cap);

            loop {
                let next_chunk = tokio::time::timeout(self.config.chunk_read_timeout, resp.chunk())
                    .await
                    .map_err(|_| FetchFailure {
                        code: ErrorCode::FetchFailed,
                        message: "Response body stream read timed out".into(),
                        http_status: Some(status_u16),
                        retry_after_ms: None,
                        retryable: true,
                    })?
                    .map_err(classify_reqwest_error)?;

                let Some(chunk) = next_chunk else {
                    break;
                };

                if body.len().saturating_add(chunk.len()) > max_body_bytes {
                    return Err(FetchFailure {
                        code: ErrorCode::FetchFailed,
                        message: format!(
                            "Decompressed response body exceeded maximum limit of {max_body_bytes} bytes"
                        ),
                        http_status: Some(status_u16),
                        retry_after_ms: None,
                        retryable: false,
                    });
                }
                body.extend_from_slice(&chunk);
            }

            return Ok(FetchOutcome::Fetched {
                final_url: current.url,
                status: status_u16,
                content_type,
                etag,
                last_modified,
                body,
            });
        }

        Err(FetchFailure {
            code: ErrorCode::FetchFailed,
            message: "Redirect loop terminated unexpectedly".into(),
            http_status: None,
            retry_after_ms: None,
            retryable: false,
        })
    }
}

fn sanitize_validator_header(raw: Option<&str>) -> Option<HeaderValue> {
    let s = raw?.trim();
    if s.is_empty() || s.len() > MAX_HEADER_VALUE_LEN {
        return None;
    }
    HeaderValue::from_str(s).ok()
}

fn extract_clean_header(headers: &HeaderMap, name: reqwest::header::HeaderName) -> Option<String> {
    let val = headers.get(name)?.to_str().ok()?.trim();
    if val.is_empty() || val.len() > MAX_HEADER_VALUE_LEN {
        return None;
    }
    HeaderValue::from_str(val).ok()?;
    Some(val.to_string())
}

pub fn parse_retry_after_header(headers: &HeaderMap, now_ms: i64) -> Option<i64> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    parse_retry_after_value(raw, now_ms)
}

pub fn parse_retry_after_value(raw: &str, now_ms: i64) -> Option<i64> {
    const MIN_MS: i64 = 30_000;
    const MAX_MS: i64 = 24 * 60 * 60 * 1_000;

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Ok(seconds) = trimmed.parse::<i64>() {
        return Some((seconds.saturating_mul(1_000)).clamp(MIN_MS, MAX_MS));
    }

    if let Ok(target_time) = httpdate::parse_http_date(trimmed) {
        if let Ok(dur) = target_time.duration_since(UNIX_EPOCH) {
            let target_ms = dur.as_millis() as i64;
            let delta = target_ms.saturating_sub(now_ms);
            return Some(delta.clamp(MIN_MS, MAX_MS));
        }
    }

    None
}

pub fn compute_next_poll_at(now_ms: i64, base_interval_ms: i64) -> i64 {
    let clamped = base_interval_ms.clamp(1_000, 24 * 60 * 60 * 1_000);
    now_ms.saturating_add(apply_jitter_ms(clamped))
}

pub fn compute_backoff_until(
    now_ms: i64,
    consecutive_failures: u32,
    http_status: Option<u16>,
    code: ErrorCode,
    retry_after_ms: Option<i64>,
) -> i64 {
    if let Some(ra_ms) = retry_after_ms {
        return now_ms.saturating_add(ra_ms.clamp(30_000, 24 * 60 * 60 * 1_000));
    }

    if http_status == Some(410) || code == ErrorCode::SsrfBlocked {
        let delay = apply_jitter_ms(20 * 60 * 60 * 1_000).min(24 * 60 * 60 * 1_000);
        return now_ms.saturating_add(delay);
    }

    let exp = consecutive_failures.saturating_sub(1).min(9);
    let base_ms = (60_000_i64)
        .saturating_mul(1_i64 << exp)
        .min(6 * 60 * 60 * 1_000);
    now_ms.saturating_add(apply_jitter_ms(base_ms))
}

fn apply_jitter_ms(base_ms: i64) -> i64 {
    let mut rng = rand::thread_rng();
    let factor: f64 = rng.gen_range(0.80..=1.20);
    ((base_ms as f64) * factor).round() as i64
}

fn classify_reqwest_error(err: reqwest::Error) -> FetchFailure {
    let mut is_ssrf_denied = false;
    let mut ssrf_detail: Option<String> = None;
    let mut cursor: Option<&(dyn std::error::Error + 'static)> = Some(&err);
    while let Some(cause) = cursor {
        if let Some(io_err) = cause.downcast_ref::<std::io::Error>() {
            if io_err.kind() == std::io::ErrorKind::PermissionDenied {
                is_ssrf_denied = true;
                ssrf_detail = Some(io_err.to_string());
                break;
            }
        }
        let text = cause.to_string();
        if text.contains("Blocked ") {
            is_ssrf_denied = true;
            ssrf_detail = Some(text);
            break;
        }
        cursor = cause.source();
    }

    if is_ssrf_denied {
        return FetchFailure {
            code: ErrorCode::SsrfBlocked,
            message: ssrf_detail.unwrap_or_else(|| err.to_string()),
            http_status: None,
            retry_after_ms: None,
            retryable: false,
        };
    }

    if err.is_redirect() {
        return FetchFailure {
            code: ErrorCode::FetchFailed,
            message: err.to_string(),
            http_status: None,
            retry_after_ms: None,
            retryable: false,
        };
    }

    FetchFailure {
        code: ErrorCode::FetchFailed,
        message: format!("Network transport failure: {}", err),
        http_status: err.status().map(|s| s.as_u16()),
        retry_after_ms: None,
        retryable: err.is_timeout() || err.is_connect() || err.is_request(),
    }
}

fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_retry_after_seconds_and_http_date_with_bounds() {
        let now = 1_700_000_000_000_i64;
        assert_eq!(parse_retry_after_value("120", now), Some(120_000));
        // Sub-30s values clamp to 30s floor
        assert_eq!(parse_retry_after_value("5", now), Some(30_000));
        // Over-24h values clamp to 24h ceiling
        assert_eq!(
            parse_retry_after_value("999999", now),
            Some(24 * 60 * 60 * 1_000)
        );
    }

    #[test]
    fn exponential_backoff_scales_with_jitter_and_caps_at_6h() {
        let now = 1_000_000_i64;
        let b1 = compute_backoff_until(now, 1, Some(502), ErrorCode::FetchFailed, None) - now;
        assert!((48_000..=72_000).contains(&b1), "b1={b1}");

        let b3 = compute_backoff_until(now, 3, Some(503), ErrorCode::FetchFailed, None) - now;
        assert!((192_000..=288_000).contains(&b3), "b3={b3}");

        let b_max = compute_backoff_until(now, 20, Some(500), ErrorCode::FetchFailed, None) - now;
        assert!(
            b_max <= (6 * 60 * 60 * 1_000 * 12 / 10) + 1_000,
            "b_max={b_max}"
        );
    }

    #[tokio::test]
    async fn blocks_redirect_to_loopback_and_handles_conditional_304() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");

                    let resp = if first_line.contains("GET /evil-redirect ") {
                        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:22/secret\r\nContent-Length: 0\r\n\r\n"
                            .to_string()
                    } else if first_line.contains("GET /feed.xml ")
                        && req.to_ascii_lowercase().contains("if-none-match: w/\"v1\"")
                    {
                        "HTTP/1.1 304 Not Modified\r\nETag: W/\"v1\"\r\n\r\n".to_string()
                    } else if first_line.contains("GET /feed.xml ") {
                        let body =
                            "<rss version=\"2.0\"><channel><title>OK</title></channel></rss>";
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nETag: W/\"v1\"\r\nContent-Length: {}\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else if first_line.contains("GET /oversized ") {
                        let big = "A".repeat(4096);
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                            big.len(),
                            big
                        )
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_string()
                    };
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });

        // Allow ONLY the mock server's exact ephemeral port on 127.0.0.1; 127.0.0.1:22 stays blocked!
        let guard = SsrfGuard::new([format!("127.0.0.1:{}", addr.port())]);
        let fetcher = SafeHttpFetcher::new(guard, FetchConfig::default()).unwrap();

        // 1. Hop-by-hop redirect to non-allowlisted 127.0.0.1:22 MUST be blocked by SsrfGuard
        let redir_err = fetcher
            .fetch_feed(
                &format!("http://127.0.0.1:{}/evil-redirect", addr.port()),
                &FetchConditionalHeaders::default(),
            )
            .await
            .unwrap_err();
        assert_eq!(redir_err.code, ErrorCode::SsrfBlocked);

        // 2. First GET /feed.xml returns 200 + ETag W/"v1"
        let first = fetcher
            .fetch_feed(
                &format!("http://127.0.0.1:{}/feed.xml", addr.port()),
                &FetchConditionalHeaders::default(),
            )
            .await
            .unwrap();
        let etag = match first {
            FetchOutcome::Fetched { etag, body, .. } => {
                assert!(!body.is_empty());
                etag
            }
            FetchOutcome::NotModified { .. } => panic!("expected 200"),
        };
        assert_eq!(etag.as_deref(), Some("W/\"v1\""));

        // 3. Second GET with If-None-Match hits 304 Not Modified short-circuit
        let second = fetcher
            .fetch_feed(
                &format!("http://127.0.0.1:{}/feed.xml", addr.port()),
                &FetchConditionalHeaders {
                    etag,
                    last_modified: None,
                },
            )
            .await
            .unwrap();
        assert!(matches!(second, FetchOutcome::NotModified { .. }));

        // 4. Body size cap enforcement
        let oversized_err = fetcher
            .fetch_html_page(&format!("http://127.0.0.1:{}/oversized", addr.port()), 1024)
            .await
            .unwrap_err();
        assert_eq!(oversized_err.code, ErrorCode::FetchFailed);

        server.abort();
    }
}
