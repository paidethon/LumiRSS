//! Object transports for encrypted sync. Remote response data is never used as a request URL.

use std::collections::{btree_map::Entry, BTreeMap, BTreeSet, VecDeque};
use std::error::Error;
use std::future::Future;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use parking_lot::RwLock;
use quick_xml::{events::Event, Reader};
use reqwest::{
    dns::{Addrs, Name, Resolve, Resolving},
    header::{
        HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, ETAG, HOST,
        IF_NONE_MATCH,
    },
    redirect::Policy,
    Client, Method, RequestBuilder, Response, StatusCode,
};
use sha2::{Digest, Sha256};
use url::{Host, Position, Url};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::E2eeBackendKind;
use crate::net::SsrfGuard;

const MAX_KEY_BYTES: usize = 512;
const MAX_LIST_BYTES: usize = 8 * 1024 * 1024;
const MAX_OBJECT_BYTES: usize = 210 * 1024 * 1024;
const MAX_ETAG_BYTES: usize = 1024;
const MAX_S3_LIST_PAGES: usize = 50;
const MAX_LIST_ENTRIES: usize = MAX_S3_LIST_PAGES * 1000;
const MAX_DAV_LIST_REQUESTS: usize = 512;

/// Hard byte quota per in-memory testing object-store namespace (64 MiB — Gate 2 H-A).
pub const MAX_MEMORY_NAMESPACE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum retained in-memory testing namespaces in the process-local LRU registry (Gate 2 H-A).
pub const MAX_MEMORY_NAMESPACES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteObjectEntry {
    pub key: String,
    pub byte_length: Option<u64>,
    pub etag: Option<String>,
}

// Do not derive Debug for credentials. Keep the public fields easy to construct, but wipe
// their buffers on drop, including when backend construction fails.
#[derive(Clone, Default, Zeroize, ZeroizeOnDrop)]
pub struct ObjectStoreCredentials {
    pub access_key_or_user: Option<String>,
    pub secret_key_or_password: Option<String>,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait ObjectStoreBackend: Send + Sync {
    fn kind(&self) -> E2eeBackendKind;
    fn get_object<'a>(&'a self, key: &'a str) -> BoxFuture<'a, LumiResult<Option<Vec<u8>>>>;
    fn put_object<'a>(
        &'a self,
        key: &'a str,
        bytes: Vec<u8>,
        content_type: &'a str,
    ) -> BoxFuture<'a, LumiResult<()>>;
    fn put_object_if_absent<'a>(
        &'a self,
        key: &'a str,
        bytes: Vec<u8>,
        content_type: &'a str,
    ) -> BoxFuture<'a, LumiResult<bool>>;
    fn head_object<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, LumiResult<Option<RemoteObjectEntry>>>;
    fn list_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFuture<'a, LumiResult<Vec<RemoteObjectEntry>>>;
}

pub fn build_object_store_backend(
    kind: E2eeBackendKind,
    endpoint_url: &str,
    bucket_or_root: &str,
    region: Option<&str>,
    creds: ObjectStoreCredentials,
    guard: &SsrfGuard,
    allow_private_endpoint: bool,
) -> LumiResult<Arc<dyn ObjectStoreBackend>> {
    match kind {
        E2eeBackendKind::Memory => Ok(memory_store_for_namespace(endpoint_url, bucket_or_root)),
        E2eeBackendKind::WebDav => Ok(Arc::new(WebDavObjectStore::new(
            HttpTransport::new(endpoint_url, guard, allow_private_endpoint)?,
            bucket_or_root,
            &creds,
        )?)),
        E2eeBackendKind::S3 => Ok(Arc::new(S3ObjectStore::new(
            HttpTransport::new(endpoint_url, guard, allow_private_endpoint)?,
            bucket_or_root,
            region,
            creds,
        )?)),
    }
}

fn valid_object_path(path: &str, is_prefix: bool) -> bool {
    if path.is_empty() {
        return is_prefix;
    }
    path.len() <= MAX_KEY_BYTES
        && !path.starts_with('/')
        && !path.contains("..")
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && (is_prefix || !path.ends_with('/'))
        && path
            .strip_suffix('/')
            .unwrap_or(path)
            .split('/')
            .all(|segment| !segment.is_empty() && segment != ".")
}

fn validate_object_path(path: &str, is_prefix: bool) -> LumiResult<()> {
    if !valid_object_path(path, is_prefix) {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Invalid object store key or prefix",
        ));
    }
    Ok(())
}

/// Process-local backend for testing sync across multiple coordinators.
///
/// Enforces a hard `MAX_MEMORY_NAMESPACE_BYTES` (64 MiB) byte cap per namespace and a bounded
/// `MAX_MEMORY_NAMESPACES` LRU registry (Gate 2 H-A).
#[derive(Default)]
pub struct MemoryObjectStore {
    inner: RwLock<MemoryStoreInner>,
}

#[derive(Default)]
struct MemoryStoreInner {
    objects: BTreeMap<String, (Vec<u8>, String)>,
    total_bytes: usize,
}

#[derive(Default)]
struct MemoryNamespaceRegistry {
    map: BTreeMap<(String, String), Arc<MemoryObjectStore>>,
    lru: VecDeque<(String, String)>,
}

pub fn memory_store_for_namespace(
    endpoint_url: &str,
    bucket_or_root: &str,
) -> Arc<MemoryObjectStore> {
    // Keep up to MAX_MEMORY_NAMESPACES active test stores alive across coordinator instances.
    static NAMESPACES: OnceLock<RwLock<MemoryNamespaceRegistry>> = OnceLock::new();
    let key = (endpoint_url.to_owned(), bucket_or_root.to_owned());
    let mut reg = NAMESPACES.get_or_init(RwLock::default).write();
    if let Some(existing) = reg.map.get(&key).cloned() {
        reg.lru.retain(|k| k != &key);
        reg.lru.push_back(key);
        return existing;
    }
    while reg.map.len() >= MAX_MEMORY_NAMESPACES {
        if let Some(oldest) = reg.lru.pop_front() {
            reg.map.remove(&oldest);
        } else {
            break;
        }
    }
    let created = Arc::new(MemoryObjectStore::new());
    reg.map.insert(key.clone(), Arc::clone(&created));
    reg.lru.push_back(key);
    created
}

impl MemoryObjectStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the total byte count currently stored in this in-memory namespace.
    pub fn total_bytes(&self) -> usize {
        self.inner.read().total_bytes
    }

    /// Edit an existing object in place to simulate remote tampering. Returns false if absent.
    pub fn tamper_bytes(&self, key: &str, edit: impl FnOnce(&mut Vec<u8>)) -> bool {
        let mut guard = self.inner.write();
        let Some((bytes, etag)) = guard.objects.get_mut(key) else {
            return false;
        };
        let old_len = bytes.len();
        edit(bytes);
        let new_len = bytes.len();
        *etag = sha256_hex(bytes);
        guard.total_bytes = guard.total_bytes.saturating_sub(old_len) + new_len;
        true
    }

    /// Simulate remote deletion. Returns false if the object was already absent.
    pub fn delete_object(&self, key: &str) -> bool {
        let mut guard = self.inner.write();
        if let Some((removed, _)) = guard.objects.remove(key) {
            guard.total_bytes = guard.total_bytes.saturating_sub(removed.len());
            true
        } else {
            false
        }
    }
}

impl ObjectStoreBackend for MemoryObjectStore {
    fn kind(&self) -> E2eeBackendKind {
        E2eeBackendKind::Memory
    }

    fn get_object<'a>(&'a self, key: &'a str) -> BoxFuture<'a, LumiResult<Option<Vec<u8>>>> {
        Box::pin(async move {
            validate_object_path(key, false)?;
            Ok(self
                .inner
                .read()
                .objects
                .get(key)
                .map(|(bytes, _)| bytes.clone()))
        })
    }

    fn put_object<'a>(
        &'a self,
        key: &'a str,
        bytes: Vec<u8>,
        _content_type: &'a str,
    ) -> BoxFuture<'a, LumiResult<()>> {
        Box::pin(async move {
            validate_object_path(key, false)?;
            let etag = sha256_hex(&bytes);
            let mut guard = self.inner.write();
            let replaced_len = guard.objects.get(key).map_or(0, |(b, _)| b.len());
            let next_total = guard
                .total_bytes
                .saturating_sub(replaced_len)
                .checked_add(bytes.len())
                .ok_or_else(|| {
                    LumiError::new(
                        ErrorCode::QuotaExceeded,
                        "In-memory object store byte quota overflow",
                    )
                })?;
            if next_total > MAX_MEMORY_NAMESPACE_BYTES {
                return Err(LumiError::new(
                    ErrorCode::QuotaExceeded,
                    format!(
                        "In-memory object store exceeded {MAX_MEMORY_NAMESPACE_BYTES}-byte testing quota"
                    ),
                ));
            }
            guard.objects.insert(key.to_owned(), (bytes, etag));
            guard.total_bytes = next_total;
            Ok(())
        })
    }

    fn put_object_if_absent<'a>(
        &'a self,
        key: &'a str,
        bytes: Vec<u8>,
        _content_type: &'a str,
    ) -> BoxFuture<'a, LumiResult<bool>> {
        Box::pin(async move {
            validate_object_path(key, false)?;
            let etag = sha256_hex(&bytes);
            let mut guard = self.inner.write();
            let next_total = guard.total_bytes.checked_add(bytes.len()).ok_or_else(|| {
                LumiError::new(
                    ErrorCode::QuotaExceeded,
                    "In-memory object store byte quota overflow",
                )
            })?;
            if let Entry::Vacant(slot) = guard.objects.entry(key.to_owned()) {
                if next_total > MAX_MEMORY_NAMESPACE_BYTES {
                    return Err(LumiError::new(
                        ErrorCode::QuotaExceeded,
                        format!(
                            "In-memory object store exceeded {MAX_MEMORY_NAMESPACE_BYTES}-byte testing quota"
                        ),
                    ));
                }
                slot.insert((bytes, etag));
                guard.total_bytes = next_total;
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }

    fn head_object<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, LumiResult<Option<RemoteObjectEntry>>> {
        Box::pin(async move {
            validate_object_path(key, false)?;
            Ok(self
                .inner
                .read()
                .objects
                .get(key)
                .map(|object| memory_metadata(key, object)))
        })
    }

    fn list_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFuture<'a, LumiResult<Vec<RemoteObjectEntry>>> {
        Box::pin(async move {
            validate_object_path(prefix, true)?;
            Ok(self
                .inner
                .read()
                .objects
                .range(prefix.to_owned()..)
                .take_while(|(key, _)| key.starts_with(prefix))
                .map(|(key, object)| memory_metadata(key, object))
                .collect())
        })
    }
}

fn memory_metadata(key: &str, (bytes, etag): &(Vec<u8>, String)) -> RemoteObjectEntry {
    RemoteObjectEntry {
        key: key.to_owned(),
        byte_length: Some(bytes.len() as u64),
        etag: Some(etag.clone()),
    }
}

// The syntax gate and the connector share the same policy. The connector validates *all*
// addresses returned by the one lookup actually used to connect (no preflight DNS TOCTOU).
struct ObjectStoreEndpointPolicy {
    guard: SsrfGuard,
    allow_private: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("Object store endpoint resolved to a blocked address")]
struct BlockedAddress;

fn ensure_address(ip: IpAddr, private_ok: bool) -> Result<(), BlockedAddress> {
    let metadata = match ip {
        IpAddr::V4(ip) => ip.is_link_local(),
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            // Check the translated/embedded IPv4 link-local forms as well as native IPv6.
            let nat64 =
                segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] || segments[..3] == [0x64, 0xff9b, 1];
            ip.is_unicast_link_local()
                || ip == Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254)
                || ip.to_ipv4().is_some_and(|ipv4| ipv4.is_link_local())
                || (nat64 && segments[6] == 0xa9fe)
                || (segments[..3] == [0x64, 0xff9b, 1] && segments[3] == 0xa9fe)
                || (segments[0] == 0x2002 && segments[1] == 0xa9fe)
        }
    };
    if metadata || (!private_ok && SsrfGuard::ensure_public_ip(ip).is_err()) {
        return Err(BlockedAddress);
    }
    Ok(())
}

impl ObjectStoreEndpointPolicy {
    fn validate_url(&self, url: &Url) -> LumiResult<()> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(LumiError::new(
                ErrorCode::SsrfBlocked,
                "Invalid object store URL scheme",
            ));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(LumiError::new(
                ErrorCode::SsrfBlocked,
                "Credentials in object store URLs are forbidden",
            ));
        }
        let host = url.host_str().ok_or_else(invalid_endpoint)?;
        let port = url
            .port_or_known_default()
            .filter(|&port| port != 0)
            .ok_or_else(invalid_endpoint)?;
        let private_ok = self.allow_private || self.guard.is_allowlisted(host, port);
        if url.scheme() == "http" && !private_ok {
            return Err(LumiError::new(
                ErrorCode::SsrfBlocked,
                "Object store endpoints require HTTPS",
            ));
        }
        if !self.allow_private {
            self.guard
                .validate_url_syntax(url.as_str())
                .map_err(|err| {
                    LumiError::new(err.code(), "Object store endpoint rejected by URL policy")
                })?;
        }
        // Literal URLs may bypass reqwest's DNS resolver. Apply the same hard denylist here,
        // irrespective of the private-endpoint switch or the operator allowlist.
        let ip = match url.host() {
            Some(Host::Ipv4(ip)) => Some(IpAddr::V4(ip)),
            Some(Host::Ipv6(ip)) => Some(IpAddr::V6(ip)),
            _ => None,
        };
        if let Some(ip) = ip {
            ensure_address(ip, private_ok).map_err(|_| blocked_endpoint())?;
        }
        Ok(())
    }
}

impl Resolve for ObjectStoreEndpointPolicy {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        // reqwest supplies the actual port after resolution. Exact-port allowlist matching
        // already took place when constructing the URL, before any authenticated request.
        let private_ok = self.allow_private || self.guard.is_host_in_allowlist(&host);
        Box::pin(async move {
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if addrs.is_empty() {
                return Err(std::io::Error::from(std::io::ErrorKind::AddrNotAvailable).into());
            }
            for addr in &addrs {
                ensure_address(addr.ip(), private_ok)?;
            }
            let checked: Addrs = Box::new(addrs.into_iter());
            Ok(checked)
        })
    }
}

struct HttpTransport {
    client: Client,
    endpoint: Url,
    policy: Arc<ObjectStoreEndpointPolicy>,
}

impl HttpTransport {
    fn new(endpoint: &str, guard: &SsrfGuard, allow_private: bool) -> LumiResult<Self> {
        let policy = Arc::new(ObjectStoreEndpointPolicy {
            guard: guard.clone(),
            allow_private,
        });
        let endpoint = Url::parse(endpoint.trim()).map_err(|_| invalid_endpoint())?;
        policy.validate_url(&endpoint)?;
        if endpoint.query().is_some() || endpoint.fragment().is_some() {
            return Err(invalid_endpoint());
        }
        let client = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .dns_resolver(policy.clone())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(30))
            .timeout(Duration::from_secs(300))
            .build()
            .map_err(|_| {
                LumiError::new(
                    ErrorCode::Internal,
                    "Could not create object store HTTP client",
                )
            })?;
        Ok(Self {
            client,
            endpoint,
            policy,
        })
    }

    // Only append encoded, validated keys/path components to the configured origin.
    fn url(&self, encoded_path: &str, query: Option<&str>) -> LumiResult<Url> {
        let mut url = self.endpoint.clone();
        url.set_path(&format!(
            "{}/{}",
            self.endpoint.path().trim_end_matches('/'),
            encoded_path
        ));
        url.set_query(query);
        self.policy.validate_url(&url)?;
        Ok(url)
    }
}

fn invalid_endpoint() -> LumiError {
    LumiError::new(
        ErrorCode::ValidationFailed,
        "Invalid object store endpoint URL",
    )
}

fn blocked_endpoint() -> LumiError {
    LumiError::new(
        ErrorCode::SsrfBlocked,
        "Object store endpoint uses a blocked IP address",
    )
}

fn transport_error(err: reqwest::Error) -> LumiError {
    let mut cause = err.source();
    while let Some(inner) = cause {
        if inner.is::<BlockedAddress>() {
            return blocked_endpoint();
        }
        cause = inner.source();
    }
    // reqwest error strings may contain URLs or other upstream-controlled data.
    LumiError::retryable(ErrorCode::FetchFailed, "Object store HTTP transport failed")
}

fn check_status(status: StatusCode) -> LumiResult<()> {
    if status.is_success() {
        return Ok(());
    }
    let code = match status {
        StatusCode::UNAUTHORIZED => ErrorCode::Unauthorized,
        StatusCode::FORBIDDEN => ErrorCode::Forbidden,
        StatusCode::TOO_MANY_REQUESTS => ErrorCode::RateLimited,
        _ => ErrorCode::FetchFailed,
    };
    let message = format!("Object store returned HTTP {}", status.as_u16());
    if status.is_server_error() || matches!(status.as_u16(), 408 | 425 | 429) {
        Err(LumiError::retryable(code, message))
    } else {
        Err(LumiError::new(code, message))
    }
}

async fn send(request: RequestBuilder) -> LumiResult<Response> {
    request.send().await.map_err(transport_error)
}

async fn read_bounded(mut response: Response, limit: usize) -> LumiResult<Vec<u8>> {
    let length = response.content_length();
    let too_large = || {
        LumiError::new(
            ErrorCode::FetchFailed,
            format!("Object store response exceeds {limit} bytes"),
        )
    };
    if length.is_some_and(|length| length > limit as u64) {
        return Err(too_large());
    }
    let mut body = Vec::with_capacity(length.unwrap_or(0).min(64 * 1024) as usize);
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        if chunk.len() > limit - body.len() {
            return Err(too_large());
        }
        let needed = body.len() + chunk.len();
        if needed > body.capacity() {
            let capacity = limit.min(needed.max(body.capacity() * 2));
            body.reserve_exact(capacity - body.len());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn get_object(request: RequestBuilder) -> LumiResult<Option<Vec<u8>>> {
    let response = send(request).await?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    check_status(response.status())?;
    Ok(Some(read_bounded(response, MAX_OBJECT_BYTES).await?))
}

async fn head_object(request: RequestBuilder, key: &str) -> LumiResult<Option<RemoteObjectEntry>> {
    let response = send(request).await?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    check_status(response.status())?;
    let headers = response.headers();
    Ok(Some(RemoteObjectEntry {
        key: key.to_owned(),
        byte_length: headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse().ok()),
        etag: headers
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .and_then(optional_etag),
    }))
}

fn content_type(value: &str) -> LumiResult<HeaderValue> {
    HeaderValue::from_str(value)
        .map_err(|_| LumiError::new(ErrorCode::ValidationFailed, "Invalid object content type"))
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

// URL's form encoding is not suitable for S3: spaces must be %20, '+' must be %2B,
// and unreserved bytes, including '~', must not be escaped.
fn uri_encode(bytes: &[u8], preserve_slashes: bool) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        if byte.is_ascii_alphanumeric()
            || b"-_.~".contains(&byte)
            || (preserve_slashes && byte == b'/')
        {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    out
}

fn percent_decode(encoded: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(encoded.len());
    let mut bytes = encoded.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)? as u8;
            let low = char::from(bytes.next()?).to_digit(16)? as u8;
            out.push(high << 4 | low);
        } else {
            out.push(byte);
        }
    }
    Some(out)
}

struct WebDavObjectStore {
    http: HttpTransport,
    root: String,
    authorization: Option<Zeroizing<String>>,
}

const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="UTF-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getcontentlength/><d:getetag/></d:prop></d:propfind>"#;

impl WebDavObjectStore {
    fn new(http: HttpTransport, root: &str, creds: &ObjectStoreCredentials) -> LumiResult<Self> {
        // A WebDAV root is a relative collection under the configured endpoint, not a URI.
        let root = root.trim_matches('/');
        validate_object_path(root, true)?;
        let authorization = match (&creds.access_key_or_user, &creds.secret_key_or_password) {
            (None, None) => None,
            (Some(user), Some(password))
                if !user.is_empty()
                    && !user.contains(':')
                    && !user.chars().any(char::is_control) =>
            {
                let mut raw =
                    Zeroizing::new(String::with_capacity(user.len() + 1 + password.len()));
                raw.push_str(user);
                raw.push(':');
                raw.push_str(password);
                let mut encoded =
                    Zeroizing::new(String::with_capacity(6 + raw.len().div_ceil(3) * 4));
                encoded.push_str("Basic ");
                STANDARD.encode_string(raw.as_bytes(), &mut encoded);
                Some(encoded)
            }
            _ => return Err(invalid_credentials()),
        };
        Ok(Self {
            http,
            root: root.to_owned(),
            authorization,
        })
    }

    fn rooted_key(&self, key: &str) -> String {
        if self.root.is_empty() {
            key.to_owned()
        } else {
            format!("{}/{key}", self.root)
        }
    }

    fn request(&self, method: Method, dav_path: &str) -> LumiResult<RequestBuilder> {
        let url = self
            .http
            .url(&uri_encode(dav_path.as_bytes(), true), None)?;
        self.request_url(method, url)
    }

    fn request_url(&self, method: Method, url: Url) -> LumiResult<RequestBuilder> {
        let mut request = self.http.client.request(method, url);
        if let Some(authorization) = &self.authorization {
            request = request.header(AUTHORIZATION, auth_header(authorization)?);
        }
        Ok(request)
    }

    async fn put(
        &self,
        key: &str,
        bytes: Vec<u8>,
        mime: &str,
        create_only: bool,
    ) -> LumiResult<bool> {
        validate_object_path(key, false)?;
        let mime = content_type(mime)?;
        let path = self.rooted_key(key);
        for (end, _) in path.match_indices('/') {
            let mkcol = Method::from_bytes(b"MKCOL").expect("valid WebDAV method");
            let response = send(self.request(mkcol, &path[..end])?).await?;
            match response.status() {
                StatusCode::CREATED
                | StatusCode::METHOD_NOT_ALLOWED
                | StatusCode::MOVED_PERMANENTLY => (),
                status => check_status(status)?,
            }
        }
        // This pre-check protects an existing object even on a DAV server that ignores the
        // conditional header. Only a server honoring If-None-Match can make the race atomic.
        if create_only && self.head_object(key).await?.is_some() {
            return Ok(false);
        }
        let mut request = self
            .request(Method::PUT, &path)?
            .header(CONTENT_TYPE, mime)
            .body(bytes);
        if create_only {
            request = request.header(IF_NONE_MATCH, "*");
        }
        let status = send(request).await?.status();
        if create_only && status == StatusCode::PRECONDITION_FAILED {
            return Ok(false);
        }
        check_status(status)?;
        Ok(true)
    }

    async fn list_collection(
        &self,
        directory: &str,
        budget: &mut usize,
    ) -> LumiResult<Vec<DavEntry>> {
        *budget = budget.checked_sub(1).ok_or_else(list_limit)?;
        let path = self.rooted_key(directory);
        let url = self.http.url(&uri_encode(path.as_bytes(), true), None)?;
        let request = self
            .request_url(
                Method::from_bytes(b"PROPFIND").expect("valid WebDAV method"),
                url.clone(),
            )?
            .header("depth", "1")
            .header(CONTENT_TYPE, "application/xml; charset=utf-8")
            .body(PROPFIND_BODY);
        let response = send(request).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        check_status(response.status())?;
        let bytes = read_bounded(response, MAX_LIST_BYTES).await?;
        parse_dav_listing(&bytes, &url, directory)
    }
}

impl ObjectStoreBackend for WebDavObjectStore {
    fn kind(&self) -> E2eeBackendKind {
        E2eeBackendKind::WebDav
    }

    fn get_object<'a>(&'a self, key: &'a str) -> BoxFuture<'a, LumiResult<Option<Vec<u8>>>> {
        Box::pin(async move {
            validate_object_path(key, false)?;
            get_object(self.request(Method::GET, &self.rooted_key(key))?).await
        })
    }

    fn put_object<'a>(
        &'a self,
        key: &'a str,
        bytes: Vec<u8>,
        content_type: &'a str,
    ) -> BoxFuture<'a, LumiResult<()>> {
        Box::pin(async move { self.put(key, bytes, content_type, false).await.map(|_| ()) })
    }

    fn put_object_if_absent<'a>(
        &'a self,
        key: &'a str,
        bytes: Vec<u8>,
        content_type: &'a str,
    ) -> BoxFuture<'a, LumiResult<bool>> {
        Box::pin(self.put(key, bytes, content_type, true))
    }

    fn head_object<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, LumiResult<Option<RemoteObjectEntry>>> {
        Box::pin(async move {
            validate_object_path(key, false)?;
            head_object(self.request(Method::HEAD, &self.rooted_key(key))?, key).await
        })
    }

    fn list_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFuture<'a, LumiResult<Vec<RemoteObjectEntry>>> {
        Box::pin(async move {
            validate_object_path(prefix, true)?;
            let directory = prefix.rfind('/').map_or("", |i| &prefix[..=i]);
            let peers = directory == "peers/";
            let peer_packs = directory
                .strip_prefix("peers/")
                .and_then(|tail| tail.split_once('/'))
                .is_some_and(|(_, tail)| tail == "packs/");
            let mut budget = MAX_DAV_LIST_REQUESTS;
            let mut entries = BTreeMap::new();
            for entry in self.list_collection(directory, &mut budget).await? {
                if !entry.object.key.starts_with(prefix) {
                    continue;
                }
                if !entry.collection {
                    insert_list_entry(&mut entries, entry.object)?;
                } else if peers || peer_packs {
                    let children = self.list_collection(&entry.object.key, &mut budget).await?;
                    let has_head = children.iter().any(|child| {
                        !child.collection
                            && child.object.key.strip_prefix(entry.object.key.as_str())
                                == Some("head.json")
                    });
                    for child in children {
                        if !child.collection {
                            insert_list_entry(&mut entries, child.object)?;
                        } else if peers
                            && !has_head
                            && child.object.key.strip_prefix(entry.object.key.as_str())
                                == Some("packs/")
                        {
                            // A peer can crash after writing its first pack but before head.json.
                            // Discover it from the actual packs instead of relying on the hint.
                            for pack in self.list_collection(&child.object.key, &mut budget).await?
                            {
                                if !pack.collection {
                                    insert_list_entry(&mut entries, pack.object)?;
                                }
                            }
                        }
                    }
                }
            }
            Ok(entries.into_values().collect())
        })
    }
}

struct S3ObjectStore {
    http: HttpTransport,
    bucket: String,
    signer: S3Signer,
}

fn valid_s3_bucket(bucket: &str) -> bool {
    let bytes = bucket.as_bytes();
    let alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let dotted_decimal = bucket.split('.').count() == 4
        && bucket.split('.').all(|part| {
            !part.is_empty() && part.len() <= 3 && part.bytes().all(|b| b.is_ascii_digit())
        });
    (3..=63).contains(&bytes.len())
        && alphanumeric(bytes[0])
        && alphanumeric(bytes[bytes.len() - 1])
        && bytes.iter().all(|&b| alphanumeric(b) || b".-".contains(&b))
        && !bucket.contains("..")
        && !dotted_decimal
}

impl S3ObjectStore {
    fn new(
        mut http: HttpTransport,
        bucket: &str,
        region: Option<&str>,
        mut creds: ObjectStoreCredentials,
    ) -> LumiResult<Self> {
        if !valid_s3_bucket(bucket) {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Invalid S3 bucket name",
            ));
        }
        // Re-encode the configured path a segment at a time so the same RFC 3986 path goes
        // on the wire and into the signature, even for pre-escaped endpoint paths.
        let segments: Option<Vec<_>> = http
            .endpoint
            .path()
            .split('/')
            .map(|segment| percent_decode(segment).map(|bytes| uri_encode(&bytes, false)))
            .collect();
        http.endpoint
            .set_path(&segments.ok_or_else(invalid_endpoint)?.join("/"));
        let region = region.unwrap_or("us-east-1");
        if region.is_empty()
            || !region
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Invalid S3 region",
            ));
        }
        let access_key = Zeroizing::new(
            creds
                .access_key_or_user
                .take()
                .ok_or_else(invalid_credentials)?,
        );
        let secret = Zeroizing::new(
            creds
                .secret_key_or_password
                .take()
                .ok_or_else(invalid_credentials)?,
        );
        if access_key.is_empty()
            || secret.is_empty()
            || !access_key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err(invalid_credentials());
        }
        Ok(Self {
            http,
            bucket: bucket.to_owned(),
            signer: S3Signer {
                access_key,
                secret,
                region: region.to_owned(),
            },
        })
    }

    fn request(
        &self,
        method: Method,
        key: Option<&str>,
        query: Option<&str>,
        payload: &[u8],
        create_only: bool,
    ) -> LumiResult<RequestBuilder> {
        let path = if let Some(key) = key {
            validate_object_path(key, false)?;
            format!("{}/{}", self.bucket, uri_encode(key.as_bytes(), true))
        } else {
            self.bucket.clone()
        };
        let url = self.http.url(&path, query)?;
        let headers =
            self.signer
                .sign_s3_v4_request(&method, &url, payload, create_only, Utc::now())?;
        Ok(self.http.client.request(method, url).headers(headers))
    }

    async fn put(
        &self,
        key: &str,
        bytes: Vec<u8>,
        mime: &str,
        create_only: bool,
    ) -> LumiResult<bool> {
        let mime = content_type(mime)?;
        // Pre-check for compatibility without dropping the signed conditional header on PUT.
        if create_only && self.head_object(key).await?.is_some() {
            return Ok(false);
        }
        let request = self.request(Method::PUT, Some(key), None, &bytes, create_only)?;
        let status = send(request.header(CONTENT_TYPE, mime).body(bytes))
            .await?
            .status();
        if create_only
            && matches!(
                status,
                StatusCode::PRECONDITION_FAILED | StatusCode::CONFLICT
            )
        {
            return Ok(false);
        }
        check_status(status)?;
        Ok(true)
    }
}

impl ObjectStoreBackend for S3ObjectStore {
    fn kind(&self) -> E2eeBackendKind {
        E2eeBackendKind::S3
    }

    fn get_object<'a>(&'a self, key: &'a str) -> BoxFuture<'a, LumiResult<Option<Vec<u8>>>> {
        Box::pin(async move {
            get_object(self.request(Method::GET, Some(key), None, &[], false)?).await
        })
    }

    fn put_object<'a>(
        &'a self,
        key: &'a str,
        bytes: Vec<u8>,
        content_type: &'a str,
    ) -> BoxFuture<'a, LumiResult<()>> {
        Box::pin(async move { self.put(key, bytes, content_type, false).await.map(|_| ()) })
    }

    fn put_object_if_absent<'a>(
        &'a self,
        key: &'a str,
        bytes: Vec<u8>,
        content_type: &'a str,
    ) -> BoxFuture<'a, LumiResult<bool>> {
        Box::pin(self.put(key, bytes, content_type, true))
    }

    fn head_object<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, LumiResult<Option<RemoteObjectEntry>>> {
        Box::pin(async move {
            head_object(
                self.request(Method::HEAD, Some(key), None, &[], false)?,
                key,
            )
            .await
        })
    }

    fn list_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFuture<'a, LumiResult<Vec<RemoteObjectEntry>>> {
        Box::pin(async move {
            validate_object_path(prefix, true)?;
            let mut entries = BTreeMap::new();
            let mut seen_tokens = BTreeSet::new();
            let mut continuation = None::<String>;
            for _ in 0..MAX_S3_LIST_PAGES {
                let mut params = vec![("list-type", "2"), ("prefix", prefix)];
                if let Some(token) = &continuation {
                    params.push(("continuation-token", token));
                }
                let query = canonical_s3_query(&params);
                let response =
                    send(self.request(Method::GET, None, Some(&query), &[], false)?).await?;
                check_status(response.status())?;
                let page =
                    parse_s3_listing(&read_bounded(response, MAX_LIST_BYTES).await?, prefix)?;
                for entry in page.entries {
                    insert_list_entry(&mut entries, entry)?;
                }
                let Some(next) = page.continuation else {
                    return Ok(entries.into_values().collect());
                };
                if !seen_tokens.insert(next.clone()) {
                    return Err(invalid_listing());
                }
                continuation = Some(next);
            }
            Err(list_limit())
        })
    }
}

fn invalid_credentials() -> LumiError {
    LumiError::new(
        ErrorCode::InvalidCredentials,
        "Invalid or incomplete object store credentials",
    )
}

fn auth_header(value: &str) -> LumiResult<HeaderValue> {
    let mut header = HeaderValue::from_str(value).map_err(|_| invalid_credentials())?;
    header.set_sensitive(true);
    Ok(header)
}

fn canonical_s3_query(pairs: &[(&str, &str)]) -> String {
    let mut pairs: Vec<_> = pairs
        .iter()
        .map(|(key, value)| {
            (
                uri_encode(key.as_bytes(), false),
                uri_encode(value.as_bytes(), false),
            )
        })
        .collect();
    pairs.sort_unstable();
    pairs
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn s3_host(url: &Url) -> &str {
    &url[Position::BeforeHost..Position::AfterPort]
}

fn s3_signed_headers(create_only: bool) -> &'static str {
    if create_only {
        "host;if-none-match;x-amz-content-sha256;x-amz-date"
    } else {
        "host;x-amz-content-sha256;x-amz-date"
    }
}

fn canonical_s3_request(
    method: &Method,
    url: &Url,
    payload_hash: &str,
    amz_date: &str,
    create_only: bool,
) -> String {
    let host = s3_host(url);
    let condition = if create_only { "if-none-match:*\n" } else { "" };
    let signed_headers = s3_signed_headers(create_only);
    format!(
        "{method}\n{}\n{}\nhost:{host}\n{condition}x-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n\n{signed_headers}\n{payload_hash}",
        url.path(),
        url.query().unwrap_or(""),
    )
}

struct S3Signer {
    access_key: Zeroizing<String>,
    secret: Zeroizing<String>,
    region: String,
}

impl S3Signer {
    fn sign_s3_v4_request(
        &self,
        method: &Method,
        url: &Url,
        payload: &[u8],
        create_only: bool,
        now: DateTime<Utc>,
    ) -> LumiResult<HeaderMap> {
        let date = now.format("%Y%m%d").to_string();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let payload_hash = sha256_hex(payload);
        let canonical = canonical_s3_request(method, url, &payload_hash, &amz_date, create_only);
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            sha256_hex(canonical.as_bytes())
        );

        let mut root_key = Zeroizing::new(String::with_capacity(4 + self.secret.len()));
        root_key.push_str("AWS4");
        root_key.push_str(&self.secret);
        let date_key = hmac_sha256(root_key.as_bytes(), date.as_bytes());
        let region_key = hmac_sha256(&date_key[..], self.region.as_bytes());
        let service_key = hmac_sha256(&region_key[..], b"s3");
        let signing_key = hmac_sha256(&service_key[..], b"aws4_request");
        let signature = hex::encode(&hmac_sha256(&signing_key[..], to_sign.as_bytes())[..]);
        let signed = s3_signed_headers(create_only);
        let authorization = Zeroizing::new(format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={signature}",
            self.access_key.as_str(),
        ));
        let mut headers = HeaderMap::new();
        let header = |value: &str| {
            HeaderValue::from_str(value)
                .map_err(|_| LumiError::new(ErrorCode::Internal, "Could not sign S3 request"))
        };
        headers.insert(HOST, header(s3_host(url))?);
        headers.insert("x-amz-content-sha256", header(&payload_hash)?);
        headers.insert("x-amz-date", header(&amz_date)?);
        headers.insert(AUTHORIZATION, auth_header(&authorization)?);
        if create_only {
            headers.insert(IF_NONE_MATCH, HeaderValue::from_static("*"));
        }
        Ok(headers)
    }
}

fn hmac_sha256(key: &[u8], input: &[u8]) -> Zeroizing<[u8; 32]> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts arbitrary key lengths");
    mac.update(input);
    let mut digest = mac.finalize().into_bytes();
    let mut output = Zeroizing::new([0; 32]);
    output.copy_from_slice(&digest);
    digest[..].zeroize();
    output
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum XmlTag {
    Multistatus,
    Response,
    Href,
    Status,
    Propstat,
    Prop,
    ResourceType,
    Collection,
    DavLength,
    DavEtag,
    ListBucketResult,
    Contents,
    Key,
    Size,
    S3Etag,
    IsTruncated,
    NextContinuationToken,
    Other,
}

impl XmlTag {
    fn from_name(name: &[u8]) -> Self {
        match name {
            b"multistatus" => Self::Multistatus,
            b"response" => Self::Response,
            b"href" => Self::Href,
            b"status" => Self::Status,
            b"propstat" => Self::Propstat,
            b"prop" => Self::Prop,
            b"resourcetype" => Self::ResourceType,
            b"collection" => Self::Collection,
            b"getcontentlength" => Self::DavLength,
            b"getetag" => Self::DavEtag,
            b"ListBucketResult" => Self::ListBucketResult,
            b"Contents" => Self::Contents,
            b"Key" => Self::Key,
            b"Size" => Self::Size,
            b"ETag" => Self::S3Etag,
            b"IsTruncated" => Self::IsTruncated,
            b"NextContinuationToken" => Self::NextContinuationToken,
            _ => Self::Other,
        }
    }
}

enum XmlValue<'a> {
    End,
    Text(&'a str),
}

fn invalid_listing() -> LumiError {
    LumiError::new(ErrorCode::ParseFailed, "Invalid object store listing XML")
}

fn list_limit() -> LumiError {
    LumiError::new(
        ErrorCode::FetchFailed,
        "Object store listing exceeded its limits",
    )
}

fn visit_listing_xml(
    xml: &[u8],
    root: XmlTag,
    mut visit: impl FnMut(&[XmlTag], XmlValue<'_>) -> LumiResult<()>,
) -> LumiResult<()> {
    let xml = std::str::from_utf8(xml).map_err(|_| invalid_listing())?;
    // These protocols do not need DTDs. Reject entities and even external-only DTDs before
    // parsing, including internal subsets that contain no ENTITY declaration.
    if xml.contains("<!ENTITY") || xml.contains("<!DOCTYPE") {
        return Err(invalid_listing());
    }
    let mut reader = Reader::from_str(xml);
    let mut path = Vec::new();
    let mut saw_root = false;
    loop {
        let event = reader.read_event().map_err(|_| invalid_listing())?;
        let empty = matches!(event, Event::Empty(_));
        match event {
            Event::Start(element) | Event::Empty(element) => {
                let tag = XmlTag::from_name(element.local_name().as_ref());
                if path.is_empty() {
                    if saw_root || tag != root {
                        return Err(invalid_listing());
                    }
                    saw_root = true;
                }
                if path.len() == 64 {
                    return Err(invalid_listing());
                }
                path.push(tag);
                if empty {
                    visit(&path[1..], XmlValue::End)?;
                    path.pop();
                }
            }
            Event::End(_) => {
                if path.is_empty() {
                    return Err(invalid_listing());
                }
                visit(&path[1..], XmlValue::End)?;
                path.pop();
            }
            Event::Text(text) => {
                if path.is_empty() {
                    if !text.as_ref().iter().all(u8::is_ascii_whitespace) {
                        return Err(invalid_listing());
                    }
                } else {
                    let text = text.unescape().map_err(|_| invalid_listing())?;
                    visit(&path[1..], XmlValue::Text(&text))?;
                }
            }
            Event::CData(text) => {
                if path.is_empty() {
                    return Err(invalid_listing());
                }
                let text = std::str::from_utf8(text.as_ref()).map_err(|_| invalid_listing())?;
                visit(&path[1..], XmlValue::Text(text))?;
            }
            Event::DocType(_) => return Err(invalid_listing()),
            Event::Eof => break,
            _ => (),
        }
    }
    if !saw_root || !path.is_empty() {
        return Err(invalid_listing());
    }
    Ok(())
}

fn insert_list_entry(
    entries: &mut BTreeMap<String, RemoteObjectEntry>,
    entry: RemoteObjectEntry,
) -> LumiResult<()> {
    entries.insert(entry.key.clone(), entry);
    if entries.len() > MAX_LIST_ENTRIES {
        return Err(list_limit());
    }
    Ok(())
}

fn optional_etag(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()
        && trimmed.len() <= MAX_ETAG_BYTES
        && !trimmed.chars().any(char::is_control))
    .then(|| trimmed.to_owned())
}

#[derive(Default)]
struct DavProperties {
    length: String,
    etag: String,
    collection: bool,
}

impl DavProperties {
    fn read(&mut self, path: &[XmlTag], value: XmlValue<'_>) {
        use XmlTag::*;
        match (path, value) {
            ([DavLength], XmlValue::Text(text)) => self.length.push_str(text),
            ([DavEtag], XmlValue::Text(text)) => self.etag.push_str(text),
            ([ResourceType, Collection], XmlValue::End) => self.collection = true,
            _ => (),
        }
    }

    fn merge(&mut self, properties: Self) {
        if !properties.length.is_empty() {
            self.length = properties.length;
        }
        if !properties.etag.is_empty() {
            self.etag = properties.etag;
        }
        self.collection |= properties.collection;
    }
}

struct DavEntry {
    object: RemoteObjectEntry,
    collection: bool,
}

fn dav_success(status: &str) -> bool {
    // Some DAV implementations omit the status when every requested property succeeded.
    status.trim().is_empty()
        || status
            .split_ascii_whitespace()
            .nth(1)
            .and_then(|code| code.parse::<u16>().ok())
            .is_some_and(|code| (200..300).contains(&code))
}

fn decode_dav_path(path: &str) -> Option<String> {
    let segments: Option<Vec<_>> = path
        .split('/')
        .map(|encoded| {
            let segment = String::from_utf8(percent_decode(encoded)?).ok()?;
            (!segment.contains(['/', '\\']) && !segment.chars().any(char::is_control))
                .then_some(segment)
        })
        .collect();
    segments.map(|segments| segments.join("/"))
}

fn dav_child(url: &Url, collection_path: &str, href: &str) -> Option<(String, bool)> {
    let href = href.trim();
    if href.len() > (url.as_str().len() + MAX_KEY_BYTES) * 3
        || href.contains('\\')
        || href.chars().any(char::is_control)
    {
        return None;
    }
    let parsed = url.join(href).ok()?;
    if parsed.origin() != url.origin()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    let path = decode_dav_path(parsed.path())?;
    let child = path.strip_prefix(collection_path)?;
    let name = child.strip_suffix('/').unwrap_or(child);
    // Discard the response for the collection itself, siblings, and unexpected descendants.
    (!name.is_empty() && !name.contains('/')).then(|| (name.to_owned(), child.ends_with('/')))
}

fn parse_dav_listing(xml: &[u8], url: &Url, directory: &str) -> LumiResult<Vec<DavEntry>> {
    use XmlTag::*;
    let collection_path = decode_dav_path(url.path()).ok_or_else(invalid_endpoint)?;
    let mut entries = BTreeMap::new();
    let (mut href, mut status, mut prop_status) = (String::new(), String::new(), String::new());
    let mut props = DavProperties::default();
    let mut propstat = DavProperties::default();
    visit_listing_xml(xml, Multistatus, |path, value| {
        match (path, value) {
            ([Response, Href], XmlValue::Text(text)) => href.push_str(text),
            ([Response, Status], XmlValue::Text(text)) => status.push_str(text),
            ([Response, Propstat, Status], XmlValue::Text(text)) => prop_status.push_str(text),
            ([Response, Propstat, Prop, suffix @ ..], value) => propstat.read(suffix, value),
            ([Response, Prop, suffix @ ..], value) => props.read(suffix, value),
            ([Response, Propstat], XmlValue::End) => {
                let pending = std::mem::take(&mut propstat);
                if dav_success(&prop_status) {
                    props.merge(pending);
                }
                prop_status.clear();
            }
            ([Response], XmlValue::End) => {
                let props = std::mem::take(&mut props);
                if dav_success(&status) {
                    if let Some((child, slash)) = dav_child(url, &collection_path, &href) {
                        let collection = props.collection || slash;
                        let key =
                            format!("{directory}{child}{}", if collection { "/" } else { "" });
                        if valid_object_path(&key, collection) {
                            entries.insert(
                                key.clone(),
                                DavEntry {
                                    object: RemoteObjectEntry {
                                        key,
                                        byte_length: props.length.trim().parse().ok(),
                                        etag: optional_etag(&props.etag),
                                    },
                                    collection,
                                },
                            );
                            if entries.len() > MAX_LIST_ENTRIES {
                                return Err(list_limit());
                            }
                        }
                    }
                }
                href.clear();
                status.clear();
            }
            _ => (),
        }
        Ok(())
    })?;
    Ok(entries.into_values().collect())
}

struct S3Page {
    entries: Vec<RemoteObjectEntry>,
    continuation: Option<String>,
}

fn parse_s3_listing(xml: &[u8], prefix: &str) -> LumiResult<S3Page> {
    use XmlTag::*;
    let mut entries = Vec::new();
    let (mut key, mut size, mut etag) = (String::new(), String::new(), String::new());
    let (mut truncated, mut continuation) = (String::new(), String::new());
    visit_listing_xml(xml, ListBucketResult, |path, value| {
        match (path, value) {
            ([Contents, Key], XmlValue::Text(text)) => key.push_str(text),
            ([Contents, Size], XmlValue::Text(text)) => size.push_str(text),
            ([Contents, S3Etag], XmlValue::Text(text)) => etag.push_str(text),
            ([IsTruncated], XmlValue::Text(text)) => truncated.push_str(text),
            ([NextContinuationToken], XmlValue::Text(text)) => continuation.push_str(text),
            ([Contents], XmlValue::End) => {
                if key.starts_with(prefix) && valid_object_path(&key, false) {
                    entries.push(RemoteObjectEntry {
                        key: std::mem::take(&mut key),
                        byte_length: size.trim().parse().ok(),
                        etag: optional_etag(&etag),
                    });
                    if entries.len() > MAX_LIST_ENTRIES {
                        return Err(list_limit());
                    }
                }
                key.clear();
                size.clear();
                etag.clear();
            }
            _ => (),
        }
        Ok(())
    })?;
    let continuation = match truncated.trim() {
        "true" if !continuation.is_empty() && continuation.len() <= 8192 => Some(continuation),
        "false" | "" => None,
        _ => return Err(invalid_listing()),
    };
    Ok(S3Page {
        entries,
        continuation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDateTime, TimeZone};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    const MIME: &str = "application/octet-stream";
    const S3_ACCESS: &str = "AKIAIOSFODNN7EXAMPLE";
    const S3_SECRET: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";

    fn credentials(access: &str, secret: &str) -> ObjectStoreCredentials {
        ObjectStoreCredentials {
            access_key_or_user: Some(access.to_owned()),
            secret_key_or_password: Some(secret.to_owned()),
        }
    }

    fn example_signer() -> S3Signer {
        S3Signer {
            access_key: Zeroizing::new(S3_ACCESS.to_owned()),
            secret: Zeroizing::new(S3_SECRET.to_owned()),
            region: "us-east-1".to_owned(),
        }
    }

    #[tokio::test]
    async fn memory_crud_and_namespaces() {
        let endpoint = format!("memory://{}", uuid::Uuid::new_v4());
        let build = || {
            build_object_store_backend(
                E2eeBackendKind::Memory,
                &endpoint,
                "shared",
                None,
                ObjectStoreCredentials::default(),
                &SsrfGuard::default(),
                false,
            )
            .unwrap()
        };
        let first = build();
        assert_eq!(first.kind(), E2eeBackendKind::Memory);
        let key = "peers/device/head.json";
        assert_eq!(first.get_object(key).await.unwrap(), None);
        assert_eq!(first.head_object(key).await.unwrap(), None);
        first.put_object(key, vec![0, 1], MIME).await.unwrap();
        drop(first);

        let second = build();
        let header = second.head_object(key).await.unwrap().unwrap();
        assert_eq!(header.byte_length, Some(2));
        assert_eq!(
            second.list_prefix("peers/").await.unwrap(),
            vec![header.clone()]
        );
        assert!(!second
            .put_object_if_absent(key, vec![3], MIME)
            .await
            .unwrap());
        assert_eq!(second.get_object(key).await.unwrap(), Some(vec![0, 1]));
        second.put_object(key, vec![3, 4, 5], MIME).await.unwrap();
        assert_eq!(second.get_object(key).await.unwrap(), Some(vec![3, 4, 5]));

        let remote = memory_store_for_namespace(&endpoint, "shared");
        let prior_etag = second.head_object(key).await.unwrap().unwrap().etag;
        assert!(remote.tamper_bytes(key, |bytes| bytes[0] ^= 1));
        assert_ne!(
            second.head_object(key).await.unwrap().unwrap().etag,
            prior_etag
        );
        assert_eq!(second.get_object(key).await.unwrap(), Some(vec![2, 4, 5]));
        let other = memory_store_for_namespace(&endpoint, "different");
        assert!(other.list_prefix("").await.unwrap().is_empty());
        assert!(remote.delete_object(key));
        assert!(!remote.delete_object(key));
        assert!(second.list_prefix("peers/").await.unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn memory_create_if_absent_has_one_winner() {
        let store = Arc::new(MemoryObjectStore::new());
        let barrier = Arc::new(tokio::sync::Barrier::new(16));
        let mut tasks = Vec::new();
        for byte in 0..16 {
            let (store, barrier) = (store.clone(), barrier.clone());
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                let won = store
                    .put_object_if_absent("vault.2.json", vec![byte], MIME)
                    .await
                    .unwrap();
                (byte, won)
            }));
        }
        let mut winner = Vec::new();
        for task in tasks {
            let (byte, won) = task.await.unwrap();
            if won {
                winner.push(byte);
            }
        }
        assert_eq!(winner.len(), 1);
        assert_eq!(
            store.get_object("vault.2.json").await.unwrap(),
            Some(winner)
        );
    }

    #[test]
    fn rejects_unsafe_keys_buckets_and_endpoints() {
        for key in [
            "../x",
            "a..b",
            "/x",
            "x\\y",
            "x\0y",
            "x\ny",
            "a/./b",
            "a//b",
            &"雪".repeat(171),
        ] {
            assert!(!valid_object_path(key, false));
            assert!(!valid_object_path(key, true));
        }
        assert!(valid_object_path("peers/", true));
        assert!(valid_object_path("peers/a b%+雪.lpk", false));
        for bucket in [
            "a",
            "A-test",
            "a..b",
            "foo/../bar",
            "127.0.0.1",
            "192.168.001.002",
            "abc-",
            "abc_123",
        ] {
            assert!(!valid_s3_bucket(bucket));
        }
        assert!(valid_s3_bucket("abc-01.bucket"));

        let guard = SsrfGuard::new(["127.0.0.1:8888"]);
        assert!(HttpTransport::new("http://127.0.0.1:8888", &guard, false).is_ok());
        assert!(HttpTransport::new("http://127.0.0.1:8889", &guard, true).is_ok());
        for url in [
            "http://127.0.0.1:8889",
            "https://127.0.0.1:8889",
            "http://example.com",
        ] {
            assert_eq!(
                HttpTransport::new(url, &guard, false).err().unwrap().code(),
                ErrorCode::SsrfBlocked
            );
        }
        let userinfo = HttpTransport::new("https://user:redacted@example.com/dav", &guard, true)
            .err()
            .unwrap();
        assert_eq!(userinfo.code(), ErrorCode::SsrfBlocked);
        assert!(!userinfo.to_string().contains("redacted"));
    }

    #[test]
    fn metadata_ip_denylist_applies_even_to_private_and_operator_allowed_endpoints() {
        for host in [
            "169.254.169.254",
            "169.254.1.1",
            "[fe80::1]",
            "[fd00:ec2::254]",
            "[64:ff9b::a9fe:a9fe]",
            "[::ffff:169.254.169.254]",
        ] {
            let url = format!("http://{host}:8080");
            let guard = SsrfGuard::new([format!("{host}:8080")]);
            for allow_private in [false, true] {
                assert_eq!(
                    HttpTransport::new(&url, &guard, allow_private)
                        .err()
                        .unwrap()
                        .code(),
                    ErrorCode::SsrfBlocked,
                );
                // The DNS connector uses this same IP gate for every returned record.
                assert!(ensure_address(
                    host.trim_matches(['[', ']']).parse().unwrap(),
                    allow_private
                )
                .is_err());
            }
        }
        assert!(ensure_address("10.0.0.2".parse().unwrap(), false).is_err());
        assert!(ensure_address("10.0.0.2".parse().unwrap(), true).is_ok());
    }

    #[tokio::test]
    async fn dns_resolver_rejects_blocked_addresses_before_connecting() {
        let mut resolver = ObjectStoreEndpointPolicy {
            guard: SsrfGuard::default(),
            allow_private: false,
        };
        let loopback = "127.0.0.1".parse::<Name>().unwrap();
        assert!(resolver
            .resolve(loopback)
            .await
            .err()
            .unwrap()
            .is::<BlockedAddress>());

        resolver.allow_private = true;
        let metadata = "169.254.169.254".parse::<Name>().unwrap();
        assert!(resolver
            .resolve(metadata)
            .await
            .err()
            .unwrap()
            .is::<BlockedAddress>());
        let loopback = "127.0.0.1".parse::<Name>().unwrap();
        assert!(resolver
            .resolve(loopback)
            .await
            .unwrap()
            .all(|addr| addr.ip().is_loopback()));
    }

    #[test]
    fn aws_s3_sigv4_known_answer() {
        // AWS S3 Signature Calculations: "GET Bucket Lifecycle" request example.
        let url = Url::parse("https://examplebucket.s3.amazonaws.com/?lifecycle=").unwrap();
        let date = Utc.with_ymd_and_hms(2013, 5, 24, 0, 0, 0).unwrap();
        let canonical = canonical_s3_request(
            &Method::GET,
            &url,
            &sha256_hex(b""),
            "20130524T000000Z",
            false,
        );
        assert_eq!(
            sha256_hex(canonical.as_bytes()),
            "9766c798316ff2757b517bc739a67f6213b4ab36dd5da2f94eaebf79c77395ca"
        );
        let headers = example_signer()
            .sign_s3_v4_request(&Method::GET, &url, b"", false, date)
            .unwrap();
        assert!(headers[AUTHORIZATION].is_sensitive());
        assert_eq!(
            headers[AUTHORIZATION],
            concat!(
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, ",
            "SignedHeaders=host;x-amz-content-sha256;x-amz-date, ",
            "Signature=fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543",
        )
        );
        let query = canonical_s3_query(&[
            ("prefix", "a b/"),
            ("list-type", "2"),
            ("continuation-token", "+/="),
        ]);
        assert_eq!(
            query,
            "continuation-token=%2B%2F%3D&list-type=2&prefix=a%20b%2F"
        );
        let path = uri_encode(b"/gateway/my-bucket/a b+\xe9\x9b\xaa.bin", true);
        let url = Url::parse(&format!("https://example.com:9000{path}?{query}")).unwrap();
        let signed = example_signer()
            .sign_s3_v4_request(&Method::PUT, &url, b"payload", true, date)
            .unwrap();
        assert_eq!(signed[HOST], "example.com:9000");
        assert_eq!(signed[IF_NONE_MATCH], "*");
        assert_eq!(
            signed[AUTHORIZATION],
            concat!(
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, ",
            "SignedHeaders=host;if-none-match;x-amz-content-sha256;x-amz-date, ",
            "Signature=3e688d9ab73856776ea61d6fcda71e52fa0e2c0b18ad26537dc93c2fc271dbab",
        )
        );
    }

    struct MockRequest {
        method: String,
        target: String,
        headers: BTreeMap<String, String>,
        body: Vec<u8>,
    }

    impl MockRequest {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers.get(name).map(String::as_str)
        }
    }

    struct MockResponse {
        status: u16,
        headers: BTreeMap<&'static str, String>,
        body: Vec<u8>,
    }

    impl MockResponse {
        fn new(status: u16, body: impl AsRef<[u8]>) -> Self {
            Self {
                status,
                headers: BTreeMap::new(),
                body: body.as_ref().to_vec(),
            }
        }

        fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
            self.headers.insert(name, value.into());
            self
        }
    }

    struct MockServer {
        url: String,
        guard: SsrfGuard,
        task: tokio::task::JoinHandle<()>,
    }

    impl MockServer {
        async fn start(
            mut respond: impl FnMut(MockRequest) -> MockResponse + Send + 'static,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let task = tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let mut stream = BufReader::new(stream);
                    let mut line = String::new();
                    if stream.read_line(&mut line).await.unwrap() == 0 {
                        continue;
                    }
                    let mut start = line.split_ascii_whitespace();
                    let method = start.next().unwrap().to_owned();
                    let target = start.next().unwrap().to_owned();
                    let mut headers = BTreeMap::new();
                    loop {
                        line.clear();
                        if stream.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                            break;
                        }
                        let (name, value) = line.split_once(':').unwrap();
                        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
                    }
                    let length = headers
                        .get("content-length")
                        .map_or(0, |n| n.parse().unwrap());
                    let mut body = vec![0; length];
                    stream.read_exact(&mut body).await.unwrap();
                    let is_head = method == "HEAD";
                    let mut reply = respond(MockRequest {
                        method,
                        target,
                        headers,
                        body,
                    });
                    if !reply.headers.contains_key("Transfer-Encoding") {
                        reply
                            .headers
                            .entry("Content-Length")
                            .or_insert_with(|| reply.body.len().to_string());
                    }
                    let mut head =
                        format!("HTTP/1.1 {} Mock\r\nConnection: close\r\n", reply.status);
                    for (name, value) in reply.headers {
                        head.push_str(&format!("{name}: {value}\r\n"));
                    }
                    head.push_str("\r\n");
                    let conn = stream.get_mut();
                    if conn.write_all(head.as_bytes()).await.is_ok() && !is_head {
                        let _ = conn.write_all(&reply.body).await;
                    }
                }
            });
            Self {
                url: format!("http://{address}"),
                guard: SsrfGuard::new([address.to_string()]),
                task,
            }
        }

        fn open(
            &self,
            kind: E2eeBackendKind,
            path: &str,
            root: &str,
            creds: ObjectStoreCredentials,
        ) -> Arc<dyn ObjectStoreBackend> {
            build_object_store_backend(
                kind,
                &format!("{}{path}", self.url),
                root,
                None,
                creds,
                &self.guard,
                false,
            )
            .unwrap()
        }
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    #[tokio::test]
    async fn webdav_mock_crud_listing_and_no_redirect() {
        const HEAD: &str = "peers/one/head.json";
        const HEAD_PATH: &str = "/dav/backup/peers/one/head.json";
        const PACK: &str = "peers/two/packs/first +雪.lpk";
        const PACK_HREF: &str = "/dav/backup/peers/two/packs/first%20%2b%E9%9B%AA.lpk";
        let mut directories = BTreeSet::from(["/dav".to_owned()]);
        let mut objects = BTreeMap::new();
        let server = MockServer::start(move |request| {
            assert_eq!(request.header("authorization"), Some("Basic dTpw"));
            match (request.method.as_str(), request.target.as_str()) {
                ("MKCOL", path) => {
                    assert!(directories.contains(path.rsplit_once('/').unwrap().0));
                    if directories.insert(path.to_owned()) {
                        MockResponse::new(201, [])
                    } else if path == "/dav/backup" {
                        MockResponse::new(301, []).header("Location", "/must-not-follow")
                    } else {
                        MockResponse::new(405, [])
                    }
                }
                ("PUT", "/dav/backup/vault.9.json") => {
                    assert_eq!(request.header("if-none-match"), Some("*"));
                    MockResponse::new(412, [])
                }
                ("PUT", path) => {
                    assert!(directories.contains(path.rsplit_once('/').unwrap().0));
                    // Simulate a legacy DAV provider ignoring If-None-Match for these objects.
                    objects.insert(path.to_owned(), request.body);
                    MockResponse::new(201, [])
                }
                ("GET", "/dav/backup/redirect") => MockResponse::new(307, "do-not-echo")
                    .header("Location", "/must-not-follow"),
                ("GET", "/must-not-follow") => MockResponse::new(200, "followed redirect"),
                ("HEAD" | "GET", path) => objects.get(path).map_or_else(
                    || MockResponse::new(404, []),
                    |bytes| MockResponse::new(200, bytes).header("ETag", "\"dav-tag\""),
                ),
                ("PROPFIND", path) => {
                    assert_eq!(request.header("depth"), Some("1"));
                    let host = request.header("host").unwrap();
                    let entries = match path {
                        "/dav/backup/peers/" => format!(r#"
                            <D:response><D:href>{path}</D:href></D:response>
                            <D:response><D:href>http://{host}{path}one/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>
                            <D:response><D:href>{path}two</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>
                            <D:response><D:href>https://example.invalid{path}outside/</D:href></D:response>
                            <D:response><D:href>{path}encoded%2Fseparator</D:href></D:response>"#),
                        "/dav/backup/peers/one/" => format!(r#"
                            <response xmlns="DAV:"><href>{HEAD_PATH}</href>
                                <propstat><prop><getcontentlength>3</getcontentlength><getetag>&quot;dav-tag&quot;</getetag></prop><status>HTTP/1.1 200 OK</status></propstat>
                                <propstat><prop><getcontentlength>99</getcontentlength></prop><status>HTTP/1.1 404 Not Found</status></propstat>
                            </response>"#),
                        "/dav/backup/peers/two/" => format!(r#"<D:response><D:href>{path}packs/</D:href></D:response>"#),
                        "/dav/backup/peers/two/packs/" => format!(r#"<D:response><D:href>{PACK_HREF}</D:href></D:response>"#),
                        "/dav/backup/bomb/" => return MockResponse::new(207, r#"<!DOCTYPE multistatus [<!ENTITY rejected "literal">]><multistatus/>"#),
                        _ => panic!("unexpected DAV collection: {path}"),
                    };
                    MockResponse::new(207, format!(r#"<D:multistatus xmlns:D="DAV:">{entries}</D:multistatus>"#))
                }
                _ => panic!("unexpected DAV request: {} {}", request.method, request.target),
            }
        }).await;
        let store = server.open(
            E2eeBackendKind::WebDav,
            "/dav/",
            "/backup/",
            credentials("u", "p"),
        );
        assert_eq!(store.kind(), E2eeBackendKind::WebDav);
        assert_eq!(store.get_object(HEAD).await.unwrap(), None);
        store.put_object(HEAD, b"DAV".to_vec(), MIME).await.unwrap();
        assert!(store
            .put_object_if_absent(PACK, b"pack".to_vec(), MIME)
            .await
            .unwrap());
        assert!(!store
            .put_object_if_absent(HEAD, b"overwrite".to_vec(), MIME)
            .await
            .unwrap());
        assert!(!store
            .put_object_if_absent("vault.9.json", vec![9], MIME)
            .await
            .unwrap());
        assert_eq!(
            store.get_object(HEAD).await.unwrap().as_deref(),
            Some(b"DAV".as_slice())
        );
        let entries = store.list_prefix("peers/").await.unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0], store.head_object(HEAD).await.unwrap().unwrap());
        assert_eq!(entries[1].key, PACK);
        assert_eq!(
            store.list_prefix("peers/two/packs/").await.unwrap()[0].key,
            PACK
        );
        let err = store.get_object("redirect").await.unwrap_err();
        assert_eq!(err.to_string(), "Object store returned HTTP 307");
        assert_eq!(
            store.list_prefix("bomb/").await.unwrap_err().code(),
            ErrorCode::ParseFailed
        );
    }

    #[tokio::test]
    async fn s3_mock_preserves_paginated_query_path_and_signed_headers() {
        const KEY: &str = "peers/a b+.lpk";
        const PATH: &str = "/api%20v1/bucket/peers/a%20b%2B.lpk";
        let mut body: Option<Vec<u8>> = None;
        let server = MockServer::start(move |request| {
            let host = request.header("host").unwrap();
            let url = Url::parse(&format!("http://{host}{}", request.target)).unwrap();
            let method = Method::from_bytes(request.method.as_bytes()).unwrap();
            let date = NaiveDateTime::parse_from_str(request.header("x-amz-date").unwrap(), "%Y%m%dT%H%M%SZ").unwrap().and_utc();
            let create = request.header("if-none-match") == Some("*");
            let expected = example_signer().sign_s3_v4_request(&method, &url, &request.body, create, date).unwrap();
            for (name, value) in &expected {
                assert_eq!(request.header(name.as_str()), Some(value.to_str().unwrap()));
            }
            match (request.method.as_str(), request.target.as_str()) {
                ("GET", "/api%20v1/bucket?list-type=2&prefix=peers%2F") => MockResponse::new(200, r#"
                    <ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
                    <IsTruncated>true</IsTruncated><NextContinuationToken>+/=&amp;&lt;</NextContinuationToken>
                    <Contents><Key>peers/z.lpk</Key><Size>3</Size><ETag>&quot;z&quot;</ETag></Contents>
                    </ListBucketResult>"#),
                ("GET", "/api%20v1/bucket?continuation-token=%2B%2F%3D%26%3C&list-type=2&prefix=peers%2F") => MockResponse::new(200, r#"
                    <s:ListBucketResult xmlns:s="http://s3.amazonaws.com/doc/2006-03-01/">
                    <s:IsTruncated>false</s:IsTruncated>
                    <s:Contents><s:Key>peers/a b+.lpk</s:Key><s:Size>2</s:Size><s:ETag>&quot;a&quot;</s:ETag></s:Contents>
                    <s:Contents><s:Key>not-peers/ignore</s:Key></s:Contents>
                    </s:ListBucketResult>"#),
                ("HEAD" | "GET", PATH) => body.as_ref().map_or_else(
                    || MockResponse::new(404, []),
                    |bytes| MockResponse::new(200, bytes).header("ETag", "\"a\""),
                ),
                ("HEAD", "/api%20v1/bucket/vault.9.json" | "/api%20v1/bucket/vault.10.json") => MockResponse::new(404, []),
                ("PUT", "/api%20v1/bucket/vault.9.json") => {
                    assert!(create);
                    MockResponse::new(409, [])
                }
                ("PUT", "/api%20v1/bucket/vault.10.json") => {
                    assert!(create);
                    MockResponse::new(412, [])
                }
                ("PUT", PATH) => {
                    assert_eq!(create, body.is_none());
                    assert_eq!(request.header("content-type"), Some(MIME));
                    body = Some(request.body);
                    MockResponse::new(200, [])
                }
                _ => panic!("unexpected S3 request: {} {}", request.method, request.target),
            }
        }).await;
        let store = server.open(
            E2eeBackendKind::S3,
            "/api%20v1/",
            "bucket",
            credentials(S3_ACCESS, S3_SECRET),
        );
        assert_eq!(store.kind(), E2eeBackendKind::S3);
        assert!(store
            .put_object_if_absent(KEY, vec![1, 2], MIME)
            .await
            .unwrap());
        assert!(!store
            .put_object_if_absent(KEY, vec![3], MIME)
            .await
            .unwrap());
        assert!(!store
            .put_object_if_absent("vault.9.json", vec![9], MIME)
            .await
            .unwrap());
        assert!(!store
            .put_object_if_absent("vault.10.json", vec![10], MIME)
            .await
            .unwrap());
        assert_eq!(store.get_object(KEY).await.unwrap(), Some(vec![1, 2]));
        let entries = store.list_prefix("peers/").await.unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0], store.head_object(KEY).await.unwrap().unwrap());
        assert_eq!(entries[1].key, "peers/z.lpk");
        store.put_object(KEY, vec![3], MIME).await.unwrap();
        assert_eq!(store.get_object(KEY).await.unwrap(), Some(vec![3]));
    }

    #[tokio::test]
    async fn response_caps_check_content_length_and_streamed_bytes() {
        let server = MockServer::start(|request| match request.target.as_str() {
            "/large-object" => MockResponse::new(200, [])
                .header("Content-Length", (MAX_OBJECT_BYTES + 1).to_string()),
            "/large-list/" => MockResponse::new(207, [])
                .header("Content-Length", (MAX_LIST_BYTES + 1).to_string()),
            "/chunked" => MockResponse::new(200, b"3\r\nabc\r\n3\r\ndef\r\n0\r\n\r\n")
                .header("Transfer-Encoding", "chunked"),
            _ => unreachable!(),
        })
        .await;
        let store = server.open(
            E2eeBackendKind::WebDav,
            "",
            "",
            ObjectStoreCredentials::default(),
        );
        assert_eq!(
            store.get_object("large-object").await.unwrap_err().code(),
            ErrorCode::FetchFailed
        );
        assert_eq!(
            store.list_prefix("large-list/").await.unwrap_err().code(),
            ErrorCode::FetchFailed
        );
        let transport = HttpTransport::new(&server.url, &server.guard, false).unwrap();
        let response = send(
            transport
                .client
                .get(transport.url("chunked", None).unwrap()),
        )
        .await
        .unwrap();
        assert!(response.content_length().is_none());
        assert!(read_bounded(response, 5)
            .await
            .unwrap_err()
            .to_string()
            .contains("exceeds 5 bytes"));
    }
}
