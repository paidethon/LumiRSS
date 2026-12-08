use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};

use ipnet::{Ipv4Net, Ipv6Net};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use url::Url;

use crate::error::{ErrorCode, LumiError, LumiResult, PUBLIC_SSRF_BLOCKED_MESSAGE};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DnsIpPolicy {
    PublicOnly,
    NonPublicOnly,
    PermitPrivateAndPublicNonMetadata,
}

/// Returns true for cloud metadata, link-local, and transition tunnel addresses that must
/// always be rejected even when private/local endpoints are permitted (e.g. local Ollama).
pub fn is_metadata_ip(ip: IpAddr) -> bool {
    fn blocked_v4(v4: Ipv4Addr) -> bool {
        let octs = v4.octets();
        v4.is_link_local()
            || v4 == Ipv4Addr::new(100, 100, 100, 200)
            || (octs[0] == 192 && octs[1] == 88 && octs[2] == 99)
    }
    match ip {
        IpAddr::V4(v4) => blocked_v4(v4),
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            let nat64_v4 = (segs[..6] == [0x0064, 0xff9b, 0, 0, 0, 0]).then(|| {
                let [a, b] = segs[6].to_be_bytes();
                let [c, d] = segs[7].to_be_bytes();
                Ipv4Addr::new(a, b, c, d)
            });
            let compat_v4 =
                (segs[..6] == [0, 0, 0, 0, 0, 0] && !v6.is_unspecified() && !v6.is_loopback())
                    .then(|| {
                        let [a, b] = segs[6].to_be_bytes();
                        let [c, d] = segs[7].to_be_bytes();
                        Ipv4Addr::new(a, b, c, d)
                    });
            v6.is_unicast_link_local()
                || v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)
                || v6.to_ipv4_mapped().is_some_and(blocked_v4)
                || compat_v4.is_some_and(blocked_v4)
                || nat64_v4.is_some_and(blocked_v4)
                || segs[..3] == [0x0064, 0xff9b, 1]
                || segs[0] == 0x2002
                || segs[..2] == [0x2001, 0]
        }
    }
}

/// Explicit positive allowlist for strictly local/private endpoints (used for ungranted local
/// Ollama with `DnsIpPolicy::NonPublicOnly`):
/// - IPv4 loopback `127.0.0.0/8`
/// - RFC 1918 `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`
/// - RFC 6598 CGNAT `100.64.0.0/10` (excluding `100.100.100.200` metadata)
/// - IPv6 loopback `::1` and ULA `fc00::/7` (excluding `fd00:ec2::254` metadata)
/// - IPv4-mapped IPv6 `::ffff:a.b.c.d` where `a.b.c.d` satisfies the IPv4 allowlist
///
/// Explicitly excludes metadata (`169.254.0.0/16`, `100.100.100.200`, `fe80::/10`,
/// `fd00:ec2::254`), `192.88.99.0/24` 6to4 relay, `2002::/16` 6to4, `2001::/32` Teredo,
/// NAT64 (`64:ff9b::/96`, `64:ff9b:1::/48`), unspecified, multicast, documentation, and public IPs.
pub fn is_strictly_local_or_private_ip(ip: IpAddr) -> bool {
    if is_metadata_ip(ip) {
        return false;
    }
    fn allow_v4(v4: Ipv4Addr) -> bool {
        let [a, b, ..] = v4.octets();
        a == 127
            || a == 10
            || (a == 172 && (16..=31).contains(&b))
            || (a == 192 && b == 168)
            || (a == 100 && (64..=127).contains(&b))
    }
    match ip {
        IpAddr::V4(v4) => allow_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return allow_v4(mapped);
            }
            v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00
        }
    }
}

pub fn validate_ip_for_dns_policy(ip: IpAddr, policy: DnsIpPolicy) -> LumiResult<()> {
    if is_metadata_ip(ip) {
        return Err(LumiError::new(
            ErrorCode::SsrfBlocked,
            PUBLIC_SSRF_BLOCKED_MESSAGE,
        ));
    }
    match policy {
        DnsIpPolicy::PublicOnly => SsrfGuard::ensure_public_ip(ip)
            .map_err(|_| LumiError::new(ErrorCode::SsrfBlocked, PUBLIC_SSRF_BLOCKED_MESSAGE)),
        DnsIpPolicy::NonPublicOnly => {
            if is_strictly_local_or_private_ip(ip) {
                Ok(())
            } else {
                Err(LumiError::new(
                    ErrorCode::SsrfBlocked,
                    PUBLIC_SSRF_BLOCKED_MESSAGE,
                ))
            }
        }
        DnsIpPolicy::PermitPrivateAndPublicNonMetadata => Ok(()),
    }
}

/// Connect-time tri-mode DNS resolver enforcing SSRF and egress IP policies during the single
/// socket connection lookup (eliminating DNS-rebinding TOCTOU windows).
#[derive(Debug, Clone)]
pub struct SsrfSafeDnsResolver {
    expected_host: Option<String>,
    policy: DnsIpPolicy,
}

impl SsrfSafeDnsResolver {
    pub fn new(expected_host: Option<String>, policy: DnsIpPolicy) -> Self {
        Self {
            expected_host: expected_host.map(|h| normalize_host_str(&h)),
            policy,
        }
    }

    pub fn public_only() -> Self {
        Self {
            expected_host: None,
            policy: DnsIpPolicy::PublicOnly,
        }
    }
}

impl Resolve for SsrfSafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host_ok = match &self.expected_host {
            Some(expected) => expected == &normalize_host_str(name.as_str()),
            None => true,
        };
        let policy = self.policy;
        Box::pin(async move {
            if !host_ok {
                return Err(
                    LumiError::new(ErrorCode::SsrfBlocked, PUBLIC_SSRF_BLOCKED_MESSAGE).into(),
                );
            }
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            if addrs.is_empty() {
                return Err(LumiError::retryable(
                    ErrorCode::FetchFailed,
                    "Host resolved to zero addresses",
                )
                .into());
            }
            for addr in &addrs {
                validate_ip_for_dns_policy(addr.ip(), policy)?;
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AllowlistPolicy {
    #[default]
    PermitOperatorAllowlist,
    PublicOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct AllowRule {
    host: String,
    port: Option<u16>,
}

#[derive(Debug, Clone)]
pub struct ValidatedUrlSyntax {
    pub url: Url,
    pub host: String,
    pub port: u16,
    pub is_allowlisted: bool,
    pub is_ip_literal: bool,
}

/// Enforces LumiRSS URL fetching invariant:
/// - `http` / `https` schemes only
/// - Rejects embedded userinfo (`user:pass@host`)
/// - Rejects loopback, private, link-local, cloud-metadata, CGNAT, NAT64, 6to4, Teredo,
///   multicast, and unspecified IPs unless explicitly matched by the operator's allow-list.
#[derive(Debug, Clone, Default)]
pub struct SsrfGuard {
    allowed_rules: HashSet<AllowRule>,
}

impl SsrfGuard {
    pub fn new<I, S>(allowed_entries: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut allowed_rules = HashSet::new();
        for entry in allowed_entries {
            if let Some(rule) = parse_allow_rule(&entry.into()) {
                allowed_rules.insert(rule);
            }
        }
        Self { allowed_rules }
    }

    pub fn is_allowlisted(&self, host: &str, port: u16) -> bool {
        let normalized = normalize_host_str(host);
        self.allowed_rules.contains(&AllowRule {
            host: normalized.clone(),
            port: Some(port),
        }) || self.allowed_rules.contains(&AllowRule {
            host: normalized,
            port: None,
        })
    }

    pub fn is_host_in_allowlist(&self, host: &str) -> bool {
        let normalized = normalize_host_str(host);
        self.allowed_rules.iter().any(|r| r.host == normalized)
    }

    pub fn is_host_allowlisted_without_port_restriction(&self, host: &str) -> bool {
        let normalized = normalize_host_str(host);
        self.allowed_rules.contains(&AllowRule {
            host: normalized,
            port: None,
        })
    }

    /// Non-blocking syntax, scheme, credential, local-suffix, and literal-IP validation.
    /// Safe to invoke directly on async Tokio workers without blocking DNS syscalls.
    pub fn validate_url_syntax(&self, raw_url: &str) -> LumiResult<ValidatedUrlSyntax> {
        self.validate_url_syntax_with_policy(raw_url, AllowlistPolicy::PermitOperatorAllowlist)
    }

    /// Policy-aware URL syntax validation. When `policy == AllowlistPolicy::PublicOnly`,
    /// operator allow-list entries are NOT honored (defeating confused-deputy SSRF from
    /// untrusted third-party HTML/Feed links into allow-listed internal services).
    pub fn validate_url_syntax_with_policy(
        &self,
        raw_url: &str,
        policy: AllowlistPolicy,
    ) -> LumiResult<ValidatedUrlSyntax> {
        let parsed = Url::parse(raw_url.trim()).map_err(|err| {
            LumiError::new(ErrorCode::ValidationFailed, format!("Invalid URL: {err}"))
        })?;

        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(LumiError::new(
                ErrorCode::SsrfBlocked,
                format!(
                    "Unsupported URL scheme '{}': only http/https allowed",
                    parsed.scheme()
                ),
            ));
        }

        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(LumiError::new(
                ErrorCode::SsrfBlocked,
                "Credentials in URL are forbidden",
            ));
        }

        let raw_host = parsed
            .host_str()
            .ok_or_else(|| LumiError::new(ErrorCode::ValidationFailed, "URL is missing host"))?;
        let host = normalize_host_str(raw_host);
        if host.is_empty() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "URL host cannot be empty",
            ));
        }

        let port = parsed.port_or_known_default().unwrap_or(80);
        let is_ip_literal = host.parse::<IpAddr>().is_ok();

        if policy == AllowlistPolicy::PermitOperatorAllowlist && self.is_allowlisted(&host, port) {
            return Ok(ValidatedUrlSyntax {
                url: parsed,
                host,
                port,
                is_allowlisted: true,
                is_ip_literal,
            });
        }

        // Fail-closed on port mismatch or PublicOnly policy against allow-listed internal hosts:
        if self.is_host_in_allowlist(&host) {
            return Err(LumiError::new(
                ErrorCode::SsrfBlocked,
                format!("Host '{host}' is restricted by allow-list policy; port {port} is blocked"),
            ));
        }

        if is_blocked_hostname(&host) {
            return Err(LumiError::new(
                ErrorCode::SsrfBlocked,
                format!("Blocked local/internal host '{host}'"),
            ));
        }

        if let Ok(ip) = host.parse::<IpAddr>() {
            Self::ensure_public_ip(ip)?;
            return Ok(ValidatedUrlSyntax {
                url: parsed,
                host,
                port,
                is_allowlisted: false,
                is_ip_literal: true,
            });
        }

        Ok(ValidatedUrlSyntax {
            url: parsed,
            host,
            port,
            is_allowlisted: false,
            is_ip_literal: false,
        })
    }

    /// Synchronous full URL + DNS resolution validation (for non-async callers and unit tests).
    /// Async HTTP fetching should use `validate_url_syntax` + `SsrfSafeDnsResolver` so DNS happens
    /// once at socket connect time with zero TOCTOU window and zero Tokio worker blocking.
    pub fn validate_url(&self, raw_url: &str) -> LumiResult<Url> {
        let checked = self.validate_url_syntax(raw_url)?;
        if checked.is_allowlisted || checked.is_ip_literal {
            return Ok(checked.url);
        }

        let addrs: Vec<_> = (checked.host.as_str(), checked.port)
            .to_socket_addrs()
            .map_err(|err| {
                LumiError::retryable(
                    ErrorCode::ValidationFailed,
                    format!("Unable to resolve host '{}': {err}", checked.host),
                )
            })?
            .collect();

        if addrs.is_empty() {
            return Err(LumiError::new(
                ErrorCode::SsrfBlocked,
                format!("Host '{}' resolved to zero addresses", checked.host),
            ));
        }

        for sock in addrs {
            Self::ensure_public_ip(sock.ip())?;
        }

        Ok(checked.url)
    }

    pub fn ensure_public_ip(ip: IpAddr) -> LumiResult<()> {
        match ip {
            IpAddr::V4(v4) => {
                if is_reserved_v4(v4) {
                    return Err(LumiError::new(
                        ErrorCode::SsrfBlocked,
                        format!("Blocked private/reserved IPv4 address {v4}"),
                    ));
                }
            }
            IpAddr::V6(v6) => {
                if let Some(embedded_v4) = extract_embedded_v4(v6) {
                    if is_reserved_v4(embedded_v4) {
                        return Err(LumiError::new(
                            ErrorCode::SsrfBlocked,
                            format!(
                                "Blocked IPv6 address {v6} embedding private/reserved IPv4 {embedded_v4}"
                            ),
                        ));
                    }
                }
                if is_reserved_v6(v6) {
                    return Err(LumiError::new(
                        ErrorCode::SsrfBlocked,
                        format!("Blocked private/reserved IPv6 address {v6}"),
                    ));
                }
            }
        }
        Ok(())
    }
}

pub fn normalize_host_str(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('.');
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    unbracketed.to_ascii_lowercase()
}

fn is_blocked_hostname(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host == "home.arpa"
        || host.ends_with(".home.arpa")
}

fn parse_allow_rule(raw: &str) -> Option<AllowRule> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some((v6_part, tail)) = rest.split_once(']') {
            let host = normalize_host_str(v6_part);
            if host.is_empty() {
                return None;
            }
            let port = tail.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
            return Some(AllowRule { host, port });
        }
    }

    // Distinguish `host:port` from unbracketed IPv6 literal (which contains multiple `:`)
    if trimmed.matches(':').count() == 1 {
        if let Some((h, p_str)) = trimmed.rsplit_once(':') {
            if let Ok(port) = p_str.parse::<u16>() {
                let host = normalize_host_str(h);
                if !host.is_empty() {
                    return Some(AllowRule {
                        host,
                        port: Some(port),
                    });
                }
            }
        }
    }

    let host = normalize_host_str(trimmed);
    if host.is_empty() {
        None
    } else {
        Some(AllowRule { host, port: None })
    }
}

fn extract_embedded_v4(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return Some(mapped);
    }

    let segs = v6.segments();

    // Well-known NAT64 (64:ff9b::/96) & Local-Use NAT64 (64:ff9b:1::/48)
    let is_nat64_well_known = segs[0] == 0x0064
        && segs[1] == 0xff9b
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0
        && segs[5] == 0;
    let is_nat64_local = segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001;
    if is_nat64_well_known || is_nat64_local {
        let [a, b] = segs[6].to_be_bytes();
        let [c, d] = segs[7].to_be_bytes();
        return Some(Ipv4Addr::new(a, b, c, d));
    }

    // 6to4 (2002::/16) embeds IPv4 in bits 16..48
    if segs[0] == 0x2002 {
        let [a, b] = segs[1].to_be_bytes();
        let [c, d] = segs[2].to_be_bytes();
        return Some(Ipv4Addr::new(a, b, c, d));
    }

    // Deprecated IPv4-compatible IPv6 (::w.x.y.z, excluding :: and ::1)
    if segs[0..6] == [0, 0, 0, 0, 0, 0] && !v6.is_unspecified() && !v6.is_loopback() {
        let [a, b] = segs[6].to_be_bytes();
        let [c, d] = segs[7].to_be_bytes();
        return Some(Ipv4Addr::new(a, b, c, d));
    }

    None
}

fn is_reserved_v4(ip: Ipv4Addr) -> bool {
    let blocked: [Ipv4Net; 14] = [
        "0.0.0.0/8".parse().expect("valid cidr"),
        "10.0.0.0/8".parse().expect("valid cidr"),
        "100.64.0.0/10".parse().expect("valid cidr"),
        "127.0.0.0/8".parse().expect("valid cidr"),
        "169.254.0.0/16".parse().expect("valid cidr"),
        "172.16.0.0/12".parse().expect("valid cidr"),
        "192.0.0.0/24".parse().expect("valid cidr"),
        "192.0.2.0/24".parse().expect("valid cidr"),
        "192.88.99.0/24".parse().expect("valid cidr"),
        "192.168.0.0/16".parse().expect("valid cidr"),
        "198.18.0.0/15".parse().expect("valid cidr"),
        "198.51.100.0/24".parse().expect("valid cidr"),
        "203.0.113.0/24".parse().expect("valid cidr"),
        "224.0.0.0/3".parse().expect("valid cidr"),
    ];
    blocked.iter().any(|net| net.contains(&ip))
}

fn is_reserved_v6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return true;
    }
    // Note: Well-known NAT64 (`64:ff9b::/96`) is inspected via `extract_embedded_v4` +
    // `is_reserved_v4` so embedded private/metadata targets (`64:ff9b::a9fe:a9fe`) are blocked
    // while public IPv4 targets in IPv6-only DNS64 networks remain reachable. Local-use NAT64
    // (`64:ff9b:1::/48`) is blocked unconditionally.
    let blocked: [Ipv6Net; 8] = [
        "64:ff9b:1::/48".parse().expect("valid cidr"),
        "100::/64".parse().expect("valid cidr"),
        "2001::/32".parse().expect("valid cidr"),
        "2001:10::/28".parse().expect("valid cidr"),
        "2001:db8::/32".parse().expect("valid cidr"),
        "fc00::/7".parse().expect("valid cidr"),
        "fe80::/10".parse().expect("valid cidr"),
        "fec0::/10".parse().expect("valid cidr"),
    ];
    blocked.iter().any(|net| net.contains(&ip))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_non_http_and_reserved_addresses_including_nat64_and_6to4() {
        let guard = SsrfGuard::default();
        assert_eq!(
            guard.validate_url("file:///etc/passwd").unwrap_err().code(),
            ErrorCode::SsrfBlocked
        );
        assert_eq!(
            guard
                .validate_url("http://127.0.0.1:8080/feed.xml")
                .unwrap_err()
                .code(),
            ErrorCode::SsrfBlocked
        );
        assert_eq!(
            guard
                .validate_url("http://169.254.169.254/latest/meta-data")
                .unwrap_err()
                .code(),
            ErrorCode::SsrfBlocked
        );
        assert_eq!(
            guard
                .validate_url("http://10.1.2.3/rss")
                .unwrap_err()
                .code(),
            ErrorCode::SsrfBlocked
        );
        assert_eq!(
            guard
                .validate_url("http://[::1]:1200/rss")
                .unwrap_err()
                .code(),
            ErrorCode::SsrfBlocked
        );
        assert_eq!(
            guard
                .validate_url("http://[64:ff9b::a9fe:a9fe]/latest/meta-data")
                .unwrap_err()
                .code(),
            ErrorCode::SsrfBlocked
        );
        assert_eq!(
            guard
                .validate_url("http://[2002:7f00:0001::1]/rss")
                .unwrap_err()
                .code(),
            ErrorCode::SsrfBlocked
        );
        assert_eq!(
            guard
                .validate_url("https://localhost/rss")
                .unwrap_err()
                .code(),
            ErrorCode::SsrfBlocked
        );
    }

    #[test]
    fn permits_public_ip_and_port_scoped_allowlist() {
        let guard = SsrfGuard::new(["rsshub.internal", "rsshub-docker:1200", "127.0.0.1:19191"]);
        assert!(guard.validate_url("https://1.1.1.1/feed.xml").is_ok());
        assert!(guard
            .validate_url("https://[64:ff9b::101:101]/feed.xml")
            .is_ok());
        assert!(guard
            .validate_url("http://rsshub.internal:1200/github/issue")
            .is_ok());
        assert!(guard
            .validate_url_syntax("http://rsshub-docker:1200/github/issue")
            .is_ok());
        // Unapproved port on hostname allow-list entry MUST fail-closed with SsrfBlocked!
        assert_eq!(
            guard
                .validate_url_syntax("http://rsshub-docker:6379/redis")
                .unwrap_err()
                .code(),
            ErrorCode::SsrfBlocked
        );
        assert!(guard
            .validate_url("http://127.0.0.1:19191/test-feed.xml")
            .is_ok());
        assert_eq!(
            guard
                .validate_url("http://127.0.0.1:22/ssh")
                .unwrap_err()
                .code(),
            ErrorCode::SsrfBlocked
        );
    }

    #[test]
    fn enforces_tri_mode_dns_ip_policy_and_metadata_exclusions() {
        assert!(is_metadata_ip("169.254.169.254".parse().unwrap()));
        assert!(is_metadata_ip("100.100.100.200".parse().unwrap()));
        assert!(is_metadata_ip("192.88.99.1".parse().unwrap()));
        assert!(is_metadata_ip("fe80::1".parse().unwrap()));
        assert!(is_metadata_ip("fd00:ec2::254".parse().unwrap()));
        assert!(is_metadata_ip("64:ff9b::a9fe:a9fe".parse().unwrap()));
        assert!(is_metadata_ip("64:ff9b:1::1".parse().unwrap()));
        assert!(is_metadata_ip("2002:0a00:0001::1".parse().unwrap()));
        assert!(is_metadata_ip("2001::1".parse().unwrap()));
        assert!(is_metadata_ip("::ffff:169.254.169.254".parse().unwrap()));

        for private_ip in [
            "127.0.0.1",
            "10.0.0.5",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.10",
            "100.64.0.1",
            "100.127.255.254",
            "::1",
            "fc00::1",
            "fd12:3456::1",
            "::ffff:127.0.0.1",
            "::ffff:10.1.2.3",
        ] {
            let ip: IpAddr = private_ip.parse().unwrap();
            assert!(is_strictly_local_or_private_ip(ip), "{private_ip}");
            assert!(validate_ip_for_dns_policy(ip, DnsIpPolicy::NonPublicOnly).is_ok());
            assert!(
                validate_ip_for_dns_policy(ip, DnsIpPolicy::PermitPrivateAndPublicNonMetadata)
                    .is_ok()
            );
            assert!(validate_ip_for_dns_policy(ip, DnsIpPolicy::PublicOnly).is_err());
        }

        for excluded in [
            "1.1.1.1",
            "8.8.8.8",
            "0.0.0.0",
            "::",
            "169.254.169.254",
            "100.100.100.200",
            "192.88.99.1",
            "fe80::1",
            "fd00:ec2::254",
            "64:ff9b::10.0.0.1",
            "64:ff9b:1::1",
            "2002:0a00:0001::1",
            "2001::1",
            "::ffff:1.1.1.1",
            "::ffff:100.100.100.200",
            "192.0.2.1",
            "172.15.255.255",
            "172.32.0.1",
        ] {
            let ip: IpAddr = excluded.parse().unwrap();
            assert!(!is_strictly_local_or_private_ip(ip), "{excluded}");
            assert!(validate_ip_for_dns_policy(ip, DnsIpPolicy::NonPublicOnly).is_err());
        }

        let public_ip: IpAddr = "1.1.1.1".parse().unwrap();
        assert!(validate_ip_for_dns_policy(public_ip, DnsIpPolicy::PublicOnly).is_ok());
        assert!(validate_ip_for_dns_policy(
            public_ip,
            DnsIpPolicy::PermitPrivateAndPublicNonMetadata
        )
        .is_ok());
        let meta_ip: IpAddr = "169.254.169.254".parse().unwrap();
        assert!(validate_ip_for_dns_policy(
            meta_ip,
            DnsIpPolicy::PermitPrivateAndPublicNonMetadata
        )
        .is_err());
    }
}
