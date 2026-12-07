use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};

use ipnet::{Ipv4Net, Ipv6Net};
use url::Url;

use crate::error::{ErrorCode, LumiError, LumiResult};

/// Enforces LumiRSS server-side URL fetching invariant:
/// - `http` / `https` schemes only
/// - Rejects embedded userinfo (`user:pass@host`)
/// - Rejects loopback, private, link-local, cloud-metadata, CGNAT, multicast, and unspecified IPs
///   unless the exact lowercased host is present in the operator's explicit allow-list.
#[derive(Debug, Clone, Default)]
pub struct SsrfGuard {
    allowed_hosts: HashSet<String>,
}

impl SsrfGuard {
    pub fn new<I, S>(allowed_hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            allowed_hosts: allowed_hosts
                .into_iter()
                .map(|s| s.into().trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
        }
    }

    pub fn validate_url(&self, raw_url: &str) -> LumiResult<Url> {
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

        let host_str = parsed
            .host_str()
            .ok_or_else(|| LumiError::new(ErrorCode::ValidationFailed, "URL is missing host"))?
            .trim_end_matches('.')
            .to_ascii_lowercase();

        if self.allowed_hosts.contains(&host_str) {
            return Ok(parsed);
        }

        if host_str == "localhost"
            || host_str.ends_with(".localhost")
            || host_str.ends_with(".local")
            || host_str.ends_with(".internal")
        {
            return Err(LumiError::new(
                ErrorCode::SsrfBlocked,
                format!("Blocked local/internal host '{host_str}'"),
            ));
        }

        let clean_ip_candidate = host_str
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(&host_str);

        if let Ok(ip) = clean_ip_candidate.parse::<IpAddr>() {
            Self::ensure_public_ip(ip)?;
            return Ok(parsed);
        }

        let port = parsed.port_or_known_default().unwrap_or(80);
        let addrs: Vec<_> = (host_str.as_str(), port)
            .to_socket_addrs()
            .map_err(|err| {
                LumiError::retryable(
                    ErrorCode::ValidationFailed,
                    format!("Unable to resolve host '{host_str}': {err}"),
                )
            })?
            .collect();

        if addrs.is_empty() {
            return Err(LumiError::new(
                ErrorCode::SsrfBlocked,
                format!("Host '{host_str}' resolved to zero addresses"),
            ));
        }

        for sock in addrs {
            Self::ensure_public_ip(sock.ip())?;
        }

        Ok(parsed)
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
                if let Some(mapped_v4) = v6.to_ipv4_mapped() {
                    if is_reserved_v4(mapped_v4) {
                        return Err(LumiError::new(
                            ErrorCode::SsrfBlocked,
                            format!("Blocked IPv4-mapped reserved IPv6 address {v6}"),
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

fn is_reserved_v4(ip: Ipv4Addr) -> bool {
    let blocked: [Ipv4Net; 11] = [
        "0.0.0.0/8".parse().expect("valid cidr"),
        "10.0.0.0/8".parse().expect("valid cidr"),
        "100.64.0.0/10".parse().expect("valid cidr"),
        "127.0.0.0/8".parse().expect("valid cidr"),
        "169.254.0.0/16".parse().expect("valid cidr"),
        "172.16.0.0/12".parse().expect("valid cidr"),
        "192.0.0.0/24".parse().expect("valid cidr"),
        "192.0.2.0/24".parse().expect("valid cidr"),
        "192.168.0.0/16".parse().expect("valid cidr"),
        "198.18.0.0/15".parse().expect("valid cidr"),
        "224.0.0.0/3".parse().expect("valid cidr"),
    ];
    blocked.iter().any(|net| net.contains(&ip))
}

fn is_reserved_v6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return true;
    }
    let blocked: [Ipv6Net; 3] = [
        "fc00::/7".parse().expect("valid cidr"),
        "fe80::/10".parse().expect("valid cidr"),
        "2001:db8::/32".parse().expect("valid cidr"),
    ];
    blocked.iter().any(|net| net.contains(&ip))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_non_http_and_reserved_addresses() {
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
                .validate_url("https://localhost/rss")
                .unwrap_err()
                .code(),
            ErrorCode::SsrfBlocked
        );
    }

    #[test]
    fn permits_public_ip_and_explicit_allowlist_host() {
        let guard = SsrfGuard::new(["rsshub.internal"]);
        assert!(guard.validate_url("https://1.1.1.1/feed.xml").is_ok());
        assert!(guard
            .validate_url("http://rsshub.internal:1200/github/issue")
            .is_ok());
    }
}
