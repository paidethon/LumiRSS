//! SSRF guard, IPv6 translation, and SafeHttpFetcher transport matrix.
//!
//! Reserved addresses are rejected before a socket is opened. Operator allow-list
//! entries are exact `(host, port)` matches, and `AllowlistPolicy::PublicOnly`
//! ignores them. Redirect hops are re-validated, conditional validators stay on
//! the original origin, and stored SSRF failures use the public message.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lumi_core::discovery::DiscoveryOptions;
use lumi_core::error::{ErrorCode, LumiError, PUBLIC_SSRF_BLOCKED_MESSAGE};
use lumi_core::fetcher::{FetchConditionalHeaders, FetchConfig, FetchOutcome, SafeHttpFetcher};
use lumi_core::ingest::IngestionCoordinator;
use lumi_core::models::{
    DocumentKind, DomainCommand, EventActor, OpmlImportRequest, RefreshOutcomeKind,
    RefreshSourcesRequest, SiteDiscoverRequest, SourceKind, SubscribeSourceRequest, ViewMode,
};
use lumi_core::net::{AllowlistPolicy, SsrfGuard};
use lumi_core::UserStore;
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

const SECRET_ETAG: &str = "origin-a-secret";
const LAST_MODIFIED: &str = "Wed, 21 Oct 2015 07:28:00 GMT";
const OVERSIZE_LIMIT: usize = 1024;
const OVERSIZE_DECLARED_LEN: usize = 1_048_576;
const OVERSIZE_CHUNK: usize = 8 * 1024;

const LEAK_MARKERS: &[&str] = &[
    "10.23.45.67",
    "10.8.8.8",
    "169.254.169.254",
    "127.0.0.1",
    "192.168.1.50",
    "192.168.1.1",
    "::1",
    "fd12:3456",
    "admin:secret",
    "a9fe:a9fe",
    "2002:7f00",
];

const V4_CASES: &[(&str, Ipv4Addr, bool)] = &[
    ("0.0.0.0/8 first", Ipv4Addr::new(0, 0, 0, 0), true),
    ("0.0.0.0/8 last", Ipv4Addr::new(0, 255, 255, 255), true),
    ("10.0.0.0/8 first", Ipv4Addr::new(10, 0, 0, 0), true),
    ("10.0.0.0/8 sample", Ipv4Addr::new(10, 23, 45, 67), true),
    ("10.0.0.0/8 last", Ipv4Addr::new(10, 255, 255, 255), true),
    ("100.64.0.0/10 first", Ipv4Addr::new(100, 64, 0, 0), true),
    (
        "100.64.0.0/10 last",
        Ipv4Addr::new(100, 127, 255, 255),
        true,
    ),
    ("127.0.0.0/8 loopback", Ipv4Addr::new(127, 0, 0, 1), true),
    ("127.0.0.0/8 last", Ipv4Addr::new(127, 255, 255, 255), true),
    ("169.254.0.0/16 first", Ipv4Addr::new(169, 254, 0, 1), true),
    (
        "169.254.0.0/16 metadata",
        Ipv4Addr::new(169, 254, 169, 254),
        true,
    ),
    ("172.16.0.0/12 first", Ipv4Addr::new(172, 16, 0, 1), true),
    ("172.16.0.0/12 last", Ipv4Addr::new(172, 31, 255, 255), true),
    ("192.0.0.0/24 first", Ipv4Addr::new(192, 0, 0, 1), true),
    ("192.0.0.0/24 last", Ipv4Addr::new(192, 0, 0, 255), true),
    ("192.0.2.0/24 test-net-1", Ipv4Addr::new(192, 0, 2, 1), true),
    (
        "192.88.99.0/24 6to4 anycast",
        Ipv4Addr::new(192, 88, 99, 1),
        true,
    ),
    ("192.168.0.0/16 first", Ipv4Addr::new(192, 168, 0, 1), true),
    ("192.168.0.0/16 lan", Ipv4Addr::new(192, 168, 1, 1), true),
    (
        "192.168.0.0/16 last",
        Ipv4Addr::new(192, 168, 255, 255),
        true,
    ),
    ("198.18.0.0/15 first", Ipv4Addr::new(198, 18, 0, 1), true),
    ("198.18.0.0/15 last", Ipv4Addr::new(198, 19, 255, 255), true),
    (
        "198.51.100.0/24 test-net-2",
        Ipv4Addr::new(198, 51, 100, 23),
        true,
    ),
    (
        "203.0.113.0/24 test-net-3",
        Ipv4Addr::new(203, 0, 113, 10),
        true,
    ),
    ("224.0.0.0/4 first", Ipv4Addr::new(224, 0, 0, 1), true),
    ("224.0.0.0/4 last", Ipv4Addr::new(239, 255, 255, 255), true),
    ("240.0.0.0/4 first", Ipv4Addr::new(240, 0, 0, 1), true),
    ("240.0.0.0/4 high", Ipv4Addr::new(255, 255, 255, 254), true),
    (
        "255.255.255.255 broadcast",
        Ipv4Addr::new(255, 255, 255, 255),
        true,
    ),
    ("public resolver", Ipv4Addr::new(1, 1, 1, 1), false),
    ("public dns", Ipv4Addr::new(8, 8, 8, 8), false),
    ("below 10/8", Ipv4Addr::new(9, 255, 255, 255), false),
    ("above 10/8", Ipv4Addr::new(11, 0, 0, 1), false),
    ("below cgnat", Ipv4Addr::new(100, 63, 255, 255), false),
    ("above cgnat", Ipv4Addr::new(100, 128, 0, 1), false),
    ("below loopback", Ipv4Addr::new(126, 255, 255, 255), false),
    ("above loopback", Ipv4Addr::new(128, 0, 0, 1), false),
    ("below link-local", Ipv4Addr::new(169, 253, 255, 255), false),
    ("above link-local", Ipv4Addr::new(169, 255, 0, 1), false),
    ("below 172.16/12", Ipv4Addr::new(172, 15, 255, 255), false),
    ("above 172.16/12", Ipv4Addr::new(172, 32, 0, 1), false),
    (
        "between ietf and test-net-1",
        Ipv4Addr::new(192, 0, 1, 1),
        false,
    ),
    ("above test-net-1", Ipv4Addr::new(192, 0, 3, 1), false),
    ("below 6to4 anycast", Ipv4Addr::new(192, 88, 98, 1), false),
    ("above 6to4 anycast", Ipv4Addr::new(192, 88, 100, 1), false),
    ("below 192.168/16", Ipv4Addr::new(192, 167, 255, 255), false),
    ("above 192.168/16", Ipv4Addr::new(192, 169, 0, 1), false),
    ("below benchmark", Ipv4Addr::new(198, 17, 255, 255), false),
    ("above benchmark", Ipv4Addr::new(198, 20, 0, 1), false),
    ("below test-net-2", Ipv4Addr::new(198, 51, 99, 255), false),
    ("above test-net-2", Ipv4Addr::new(198, 51, 101, 1), false),
    ("below test-net-3", Ipv4Addr::new(203, 0, 112, 255), false),
    ("above test-net-3", Ipv4Addr::new(203, 0, 114, 1), false),
    (
        "last unicast before multicast",
        Ipv4Addr::new(223, 255, 255, 255),
        false,
    ),
];

const BLOCKED_HOST_URLS: &[&str] = &[
    "http://[::]/reserved",
    "http://[::1]/rss",
    "http://[0:0:0:0:0:0:0:1]/rss",
    "http://[fc00::1]/ula",
    "http://[fd12:3456::1]/ula",
    "http://[FD12:3456::1]/ula",
    "http://[fe80::1]/link",
    "http://[ff02::1]/multicast",
    "http://[::ffff:127.0.0.1]/",
    "http://[::ffff:169.254.169.254]/latest/meta-data",
    "http://[::ffff:192.168.1.1]/lan",
    "http://[64:ff9b:1::1]/nat64",
    "http://[64:ff9b:1::101:101]/nat64",
    "http://[64:ff9b::a9fe:a9fe]/latest/meta-data",
    "http://[2002:7f00:0001::1]/rss",
    "http://[2002:c0a8:0101::1]/rss",
    "http://[2001:0000:4136:e378:8000:63bf:3f57:fefe]/tunnel",
    "http://[2001:db8::1]/doc",
    "http://[100::1]/discard",
    "http://[2001:10::1]/orchid",
    "http://[fec0::1]/site",
    "http://localhost/rss",
    "http://localhost./rss",
    "http://LOCALHOST./rss",
    "http://foo.localhost/rss",
    "http://foo.localhost./rss",
    "http://bar.foo.localhost/rss",
    "http://printer.local/rss",
    "http://printer.local./rss",
    "http://home.arpa/rss",
    "http://nas.home.arpa./rss",
    "http://svc.internal/rss",
];

const ALLOWED_HOST_URLS: &[&str] = &[
    "https://1.1.1.1/feed.xml",
    "https://8.8.8.8/feed.xml",
    "http://[64:ff9b::101:101]/feed",
    "http://[2002:0101:0101::1]/feed",
    "http://[::ffff:1.1.1.1]/feed",
    "http://[2606:4700:4700::1111]/dns-query",
];

fn parse_ip(raw: &str) -> IpAddr {
    raw.parse().unwrap_or_else(|_| panic!("invalid ip {raw}"))
}

fn parse_v6(raw: &str) -> Ipv6Addr {
    raw.parse().unwrap_or_else(|_| panic!("invalid ipv6 {raw}"))
}

fn expect_ip(label: &str, ip: IpAddr, blocked: bool) {
    match SsrfGuard::ensure_public_ip(ip) {
        Err(err) => {
            assert!(blocked, "{label} {ip} unexpectedly blocked: {err}");
            assert_eq!(err.code(), ErrorCode::SsrfBlocked, "{label}");
        }
        Ok(()) => assert!(!blocked, "{label} {ip} unexpectedly allowed"),
    }
}

fn expect_guard(guard: &SsrfGuard, policy: AllowlistPolicy, label: &str, url: &str, blocked: bool) {
    match guard.validate_url_syntax_with_policy(url, policy) {
        Err(err) => {
            assert!(blocked, "{label} {url} blocked under {policy:?}: {err}");
            assert_eq!(err.code(), ErrorCode::SsrfBlocked, "{label} {policy:?}");
        }
        Ok(_) => assert!(!blocked, "{label} {url} allowed under {policy:?}"),
    }
}

fn expect_syntax(label: &str, url: &str, blocked: bool) {
    let guard = SsrfGuard::default();
    expect_guard(
        &guard,
        AllowlistPolicy::PermitOperatorAllowlist,
        label,
        url,
        blocked,
    );
    expect_guard(&guard, AllowlistPolicy::PublicOnly, label, url, blocked);
}

fn blocked_message(ip: IpAddr) -> String {
    match SsrfGuard::ensure_public_ip(ip) {
        Err(err) => {
            assert_eq!(err.code(), ErrorCode::SsrfBlocked, "{ip}");
            err.to_string()
        }
        Ok(()) => panic!("{ip} should be blocked"),
    }
}

fn nat64(third: u16, v4: Ipv4Addr) -> Ipv6Addr {
    let octets = v4.octets();
    Ipv6Addr::new(
        0x0064,
        0xff9b,
        third,
        0,
        0,
        0,
        u16::from_be_bytes([octets[0], octets[1]]),
        u16::from_be_bytes([octets[2], octets[3]]),
    )
}

fn sixto4(v4: Ipv4Addr) -> Ipv6Addr {
    let octets = v4.octets();
    Ipv6Addr::new(
        0x2002,
        u16::from_be_bytes([octets[0], octets[1]]),
        u16::from_be_bytes([octets[2], octets[3]]),
        0,
        0,
        0,
        0,
        1,
    )
}

/// Teredo client addresses are stored XOR 0xffffffff in the last 32 bits.
fn teredo_hiding(client: Ipv4Addr) -> Ipv6Addr {
    let hidden = u32::from(client) ^ u32::MAX;
    let bytes = hidden.to_be_bytes();
    Ipv6Addr::new(
        0x2001,
        0x0000,
        0x4136,
        0xe378,
        0x8000,
        0x63bf,
        u16::from_be_bytes([bytes[0], bytes[1]]),
        u16::from_be_bytes([bytes[2], bytes[3]]),
    )
}

fn teredo_client_tail(addr: Ipv6Addr) -> Ipv4Addr {
    let octets = addr.octets();
    let tail: [u8; 4] = octets[12..16].try_into().expect("teredo tail");
    Ipv4Addr::from(u32::from_be_bytes(tail))
}

fn assert_no_endpoint_leak(text: &str) {
    for marker in LEAK_MARKERS {
        assert!(!text.contains(marker), "{text} leaked {marker}");
    }
}

fn assert_public_payload(err: &LumiError) {
    assert_eq!(err.code(), ErrorCode::SsrfBlocked);
    let payload = err.to_payload();
    assert_eq!(payload.code, ErrorCode::SsrfBlocked);
    assert_eq!(payload.message, PUBLIC_SSRF_BLOCKED_MESSAGE);
    assert!(!payload.retryable);
    assert_no_endpoint_leak(&payload.message);
}

#[test]
fn reserved_ipv4_cidr_matrix() {
    for &(label, ip, blocked) in V4_CASES {
        expect_ip(label, IpAddr::V4(ip), blocked);
        let url = format!("http://{ip}/reserved");
        expect_syntax(label, &url, blocked);
    }
    expect_syntax(
        "metadata-path",
        "http://169.254.169.254/latest/meta-data",
        true,
    );
    expect_syntax("file", "file:///etc/passwd", true);
    expect_syntax("ftp", "ftp://1.1.1.1/feed.xml", true);
    expect_syntax("gopher", "gopher://8.8.8.8/1", true);
    expect_syntax("javascript", "javascript:alert(1)", true);
}

#[test]
fn ipv6_translation_hostname_and_userinfo_matrix() {
    let loopback_v4 = Ipv4Addr::new(127, 0, 0, 1);
    let metadata = Ipv4Addr::new(169, 254, 169, 254);
    let lan = Ipv4Addr::new(192, 168, 1, 1);
    let public = Ipv4Addr::new(1, 1, 1, 1);
    let dns = Ipv4Addr::new(8, 8, 8, 8);

    assert_eq!(loopback_v4.to_ipv6_mapped(), parse_v6("::ffff:127.0.0.1"));
    assert_eq!(
        metadata.to_ipv6_mapped(),
        parse_v6("::ffff:169.254.169.254")
    );
    assert_eq!(nat64(0, metadata), parse_v6("64:ff9b::a9fe:a9fe"));
    assert_eq!(nat64(0, public), parse_v6("64:ff9b::101:101"));
    assert_eq!(
        nat64(1, Ipv4Addr::new(0, 0, 0, 1)),
        parse_v6("64:ff9b:1::1")
    );
    assert_eq!(nat64(1, public), parse_v6("64:ff9b:1::101:101"));
    assert_eq!(sixto4(loopback_v4), parse_v6("2002:7f00:0001::1"));
    assert_eq!(sixto4(lan), parse_v6("2002:c0a8:0101::1"));
    assert_eq!(
        teredo_hiding(lan),
        parse_v6("2001:0000:4136:e378:8000:63bf:3f57:fefe")
    );

    let mapped_loop = blocked_message(IpAddr::V6(loopback_v4.to_ipv6_mapped()));
    assert!(mapped_loop.contains("127.0.0.1"), "{mapped_loop}");
    assert!(mapped_loop.contains("embedding"), "{mapped_loop}");
    let mapped_meta = blocked_message(IpAddr::V6(metadata.to_ipv6_mapped()));
    assert!(mapped_meta.contains("169.254.169.254"), "{mapped_meta}");

    let wk_meta = blocked_message(IpAddr::V6(nat64(0, metadata)));
    assert!(wk_meta.contains("169.254.169.254"), "{wk_meta}");
    assert!(wk_meta.contains("embedding"), "{wk_meta}");
    expect_ip(
        "well-known-nat64-public",
        IpAddr::V6(nat64(0, public)),
        false,
    );

    let local_public = blocked_message(IpAddr::V6(nat64(1, public)));
    assert!(local_public.contains("IPv6"), "{local_public}");
    assert!(!local_public.contains("embedding"), "{local_public}");
    expect_ip(
        "local-nat64-unspec",
        IpAddr::V6(nat64(1, Ipv4Addr::new(0, 0, 0, 1))),
        true,
    );

    let six_loop = blocked_message(IpAddr::V6(sixto4(loopback_v4)));
    assert!(six_loop.contains("127.0.0.1"), "{six_loop}");
    assert!(six_loop.contains("embedding"), "{six_loop}");
    let six_lan = blocked_message(IpAddr::V6(sixto4(lan)));
    assert!(six_lan.contains("192.168.1.1"), "{six_lan}");
    expect_ip("6to4-public", IpAddr::V6(sixto4(public)), false);
    expect_ip("mapped-public", IpAddr::V6(public.to_ipv6_mapped()), false);

    let teredo_lan = teredo_hiding(lan);
    assert_ne!(teredo_client_tail(teredo_lan), lan);
    assert_eq!(
        teredo_client_tail(teredo_lan),
        Ipv4Addr::from(u32::from(lan) ^ u32::MAX)
    );
    let teredo_lan_msg = blocked_message(IpAddr::V6(teredo_lan));
    assert!(teredo_lan_msg.contains("2001"), "{teredo_lan_msg}");
    assert!(!teredo_lan_msg.contains("192.168.1.1"), "{teredo_lan_msg}");

    let teredo_meta = teredo_hiding(metadata);
    assert_ne!(teredo_client_tail(teredo_meta), metadata);
    expect_ip("teredo-metadata", IpAddr::V6(teredo_meta), true);
    let teredo_loop = teredo_hiding(loopback_v4);
    assert_ne!(teredo_client_tail(teredo_loop), loopback_v4);
    expect_ip("teredo-loopback", IpAddr::V6(teredo_loop), true);
    let teredo_ten = teredo_hiding(Ipv4Addr::new(10, 23, 45, 67));
    assert_ne!(
        teredo_client_tail(teredo_ten),
        Ipv4Addr::new(10, 23, 45, 67)
    );
    expect_ip("teredo-10", IpAddr::V6(teredo_ten), true);
    let teredo_public = teredo_hiding(dns);
    assert_ne!(teredo_client_tail(teredo_public), dns);
    let teredo_public_msg = blocked_message(IpAddr::V6(teredo_public));
    assert!(teredo_public_msg.contains("2001"), "{teredo_public_msg}");
    assert!(
        !teredo_public_msg.contains("8.8.8.8"),
        "{teredo_public_msg}"
    );

    let compatible = Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0xc0a8, 0x0101);
    let compatible_msg = blocked_message(IpAddr::V6(compatible));
    assert!(compatible_msg.contains("192.168.1.1"), "{compatible_msg}");
    assert!(compatible_msg.contains("embedding"), "{compatible_msg}");

    for ip in [
        parse_ip("::"),
        parse_ip("::1"),
        parse_ip("fc00::1"),
        parse_ip("fd12:3456::1"),
        parse_ip("fe80::1"),
        parse_ip("ff02::1"),
        parse_ip("100::1"),
        parse_ip("2001:10::1"),
        parse_ip("2001:db8::1"),
        parse_ip("fec0::1"),
    ] {
        expect_ip("reserved-v6", ip, true);
    }
    expect_ip("public-v6", parse_ip("2606:4700:4700::1111"), false);

    for url in BLOCKED_HOST_URLS {
        expect_syntax(url, url, true);
    }
    for url in ALLOWED_HOST_URLS {
        expect_syntax(url, url, false);
    }

    for url in [
        "https://admin:secret@1.1.1.1/feed",
        "http://admin:secret@[64:ff9b::101:101]/feed",
    ] {
        let err = SsrfGuard::default()
            .validate_url_syntax(url)
            .expect_err("userinfo must be rejected");
        assert_eq!(err.code(), ErrorCode::SsrfBlocked, "{url}");
        assert!(err.to_string().contains("Credential"), "{err}");
    }
}

#[test]
fn allowlist_is_port_scoped_and_public_only_ignores_it() {
    let guard = SsrfGuard::new(["127.0.0.1:19191", "rsshub.internal:1200"]);
    assert!(guard.is_allowlisted("127.0.0.1", 19191));
    assert!(guard.is_allowlisted("127.0.0.1.", 19191));
    assert!(!guard.is_allowlisted("127.0.0.1", 22));
    assert!(!guard.is_allowlisted("127.0.0.1", 80));
    assert!(guard.is_allowlisted("rsshub.internal", 1200));
    assert!(guard.is_allowlisted("RSSHUB.INTERNAL", 1200));
    assert!(guard.is_allowlisted("rsshub.internal.", 1200));
    assert!(!guard.is_allowlisted("rsshub.internal", 6379));
    assert!(guard.is_host_in_allowlist("127.0.0.1"));
    assert!(guard.is_host_in_allowlist("rsshub.internal"));
    assert!(!guard.is_host_allowlisted_without_port_restriction("127.0.0.1"));
    assert!(!guard.is_host_allowlisted_without_port_restriction("rsshub.internal"));

    let loopback = guard
        .validate_url_syntax("http://127.0.0.1:19191/feed.xml")
        .expect("port 19191");
    assert!(loopback.is_allowlisted);
    assert!(loopback.is_ip_literal);
    assert_eq!(loopback.host, "127.0.0.1");
    assert_eq!(loopback.port, 19191);
    assert!(guard
        .validate_url("http://127.0.0.1:19191/feed.xml")
        .is_ok());

    let rsshub = guard
        .validate_url_syntax("http://rsshub.internal:1200/github/issue")
        .expect("port 1200");
    assert!(rsshub.is_allowlisted);
    assert!(!rsshub.is_ip_literal);
    assert_eq!(rsshub.host, "rsshub.internal");
    assert_eq!(rsshub.port, 1200);
    assert!(guard
        .validate_url("http://RSSHUB.INTERNAL:1200/github/issue")
        .is_ok());
    assert!(guard
        .validate_url_syntax("http://rsshub.internal.:1200/github/issue")
        .is_ok());

    for (label, url) in [
        ("ssh", "http://127.0.0.1:22/ssh"),
        ("loopback-80", "http://127.0.0.1/feed"),
        ("redis", "http://rsshub.internal:6379/redis"),
        ("rsshub-80", "http://rsshub.internal/feed"),
        ("rsshub-1201", "http://rsshub.internal:1201/feed"),
    ] {
        expect_guard(
            &guard,
            AllowlistPolicy::PermitOperatorAllowlist,
            label,
            url,
            true,
        );
    }

    let ssh = guard
        .validate_url("http://127.0.0.1:22/ssh")
        .expect_err("ssh");
    assert_eq!(ssh.code(), ErrorCode::SsrfBlocked);
    assert!(ssh.to_string().contains("port 22"), "{ssh}");
    let redis = guard
        .validate_url("http://rsshub.internal:6379/redis")
        .expect_err("redis");
    assert_eq!(redis.code(), ErrorCode::SsrfBlocked);
    assert!(redis.to_string().contains("6379"), "{redis}");

    let userinfo = guard
        .validate_url_syntax("http://admin:secret@127.0.0.1:19191/feed")
        .expect_err("userinfo");
    assert_eq!(userinfo.code(), ErrorCode::SsrfBlocked);
    assert!(userinfo.to_string().contains("Credential"), "{userinfo}");

    for url in [
        "http://127.0.0.1:19191/feed.xml",
        "http://rsshub.internal:1200/github/issue",
    ] {
        expect_guard(
            &guard,
            AllowlistPolicy::PublicOnly,
            "public-only",
            url,
            true,
        );
    }
    let public_only = guard
        .validate_url_syntax_with_policy(
            "http://127.0.0.1:19191/feed.xml",
            AllowlistPolicy::PublicOnly,
        )
        .expect_err("public only");
    assert!(public_only.to_string().contains("19191"), "{public_only}");
    assert!(
        public_only.to_string().contains("127.0.0.1"),
        "{public_only}"
    );

    let public_ip = guard
        .validate_url_syntax_with_policy("https://1.1.1.1/feed.xml", AllowlistPolicy::PublicOnly)
        .expect("public ip");
    assert!(!public_ip.is_allowlisted);
    assert!(public_ip.is_ip_literal);
    expect_guard(
        &guard,
        AllowlistPolicy::PublicOnly,
        "nat64-public",
        "http://[64:ff9b::101:101]/feed",
        false,
    );
    expect_guard(
        &guard,
        AllowlistPolicy::PermitOperatorAllowlist,
        "metadata-still-blocked",
        "http://169.254.169.254/latest/meta-data",
        true,
    );

    let any_port = SsrfGuard::new(["10.8.8.8"]);
    assert!(any_port.is_host_allowlisted_without_port_restriction("10.8.8.8"));
    assert!(any_port.is_allowlisted("10.8.8.8", 9));
    assert!(any_port.is_allowlisted("10.8.8.8", 443));
    expect_guard(
        &any_port,
        AllowlistPolicy::PermitOperatorAllowlist,
        "any-port-9",
        "http://10.8.8.8:9/",
        false,
    );
    expect_guard(
        &any_port,
        AllowlistPolicy::PermitOperatorAllowlist,
        "any-port-443",
        "http://10.8.8.8:443/",
        false,
    );
    expect_guard(
        &any_port,
        AllowlistPolicy::PublicOnly,
        "any-port-public-only",
        "http://10.8.8.8:9/",
        true,
    );
    expect_ip(
        "allowlist-does-not-make-ip-public",
        IpAddr::V4(Ipv4Addr::new(10, 8, 8, 8)),
        true,
    );
}

#[test]
fn public_ssrf_payload_hides_private_address() {
    let leaked = LumiError::new(ErrorCode::SsrfBlocked, "Blocked private IP 10.23.45.67");
    assert_public_payload(&leaked);
    assert!(leaked.to_string().contains("10.23.45.67"));

    let retryable = LumiError::retryable(ErrorCode::SsrfBlocked, "Blocked private IP 10.23.45.67");
    assert_eq!(retryable.to_payload().message, PUBLIC_SSRF_BLOCKED_MESSAGE);
    assert!(retryable.to_payload().retryable);
    assert_no_endpoint_leak(&retryable.to_payload().message);

    let plain = LumiError::new(ErrorCode::FetchFailed, "Blocked private IP 10.23.45.67");
    assert_eq!(plain.to_payload().message, "Blocked private IP 10.23.45.67");
}

fn matrix_config() -> FetchConfig {
    let mut config = FetchConfig::default();
    assert_eq!(config.max_redirects, 5);
    assert!(!config.allow_https_to_http_downgrade);
    config.connect_timeout = Duration::from_secs(2);
    config.chunk_read_timeout = Duration::from_secs(2);
    config.total_timeout = Duration::from_secs(8);
    config.global_concurrency = 8;
    config.per_host_concurrency = 4;
    config
}

struct OversizeFlags {
    declared_closed: AtomicBool,
    declared_body_bytes: AtomicUsize,
    chunked_closed: AtomicBool,
    chunked_extra_bytes: AtomicUsize,
    finished: AtomicUsize,
}

impl OversizeFlags {
    fn new() -> Self {
        Self {
            declared_closed: AtomicBool::new(false),
            declared_body_bytes: AtomicUsize::new(0),
            chunked_closed: AtomicBool::new(false),
            chunked_extra_bytes: AtomicUsize::new(0),
            finished: AtomicUsize::new(0),
        }
    }
}

#[derive(Clone)]
struct Shared {
    hits: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
    oversize: Arc<OversizeFlags>,
}

fn shared() -> Shared {
    Shared {
        hits: Arc::new(AtomicUsize::new(0)),
        requests: Arc::new(Mutex::new(Vec::new())),
        oversize: Arc::new(OversizeFlags::new()),
    }
}

struct Probe {
    addr: SocketAddr,
    shared: Shared,
    task: JoinHandle<()>,
}

impl Probe {
    fn hits(&self) -> usize {
        self.shared.hits.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<String> {
        self.shared.requests.lock().expect("request log").clone()
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn oversize(&self) -> &OversizeFlags {
        &self.shared.oversize
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct RedirectTargets {
    kept: String,
    beta_landed: String,
    forbidden: String,
    metadata: String,
    mapped_metadata: String,
    nat64_metadata: String,
    sixto4: String,
    teredo: String,
    userinfo: String,
    localhost_dot: String,
    v6_loopback: String,
    rfc1918: String,
}

struct FeedPages {
    feed_xml: String,
    article_html: String,
}

#[derive(Clone)]
enum Router {
    Alpha(Arc<RedirectTargets>),
    Beta,
    Sink,
    Feed(Arc<FeedPages>),
}

enum AlphaAction {
    Bytes(Vec<u8>),
    DeclaredOversize,
    ChunkedOversize,
}

struct MatrixWorld {
    alpha: Probe,
    beta: Probe,
    forbidden: Probe,
    metadata: Option<Probe>,
    v6: Option<Probe>,
}

impl MatrixWorld {
    async fn bind() -> Self {
        let alpha_listener = TcpListener::bind("127.0.0.1:0").await.expect("alpha");
        let beta_listener = TcpListener::bind("127.0.0.1:0").await.expect("beta");
        let forbidden_listener = TcpListener::bind("127.0.0.1:0").await.expect("forbidden");
        let alpha_addr = alpha_listener.local_addr().expect("alpha addr");
        let beta_addr = beta_listener.local_addr().expect("beta addr");
        let forbidden_addr = forbidden_listener.local_addr().expect("forbidden addr");
        let metadata = try_bind_sink("169.254.169.254:80").await;
        let v6 = try_bind_sink("[::1]:0").await;
        let v6_loopback = v6
            .as_ref()
            .map(|probe| format!("http://{}/v6-sink", probe.addr))
            .unwrap_or_else(|| "http://[::1]/v6-sink".to_string());
        let teredo = teredo_hiding(Ipv4Addr::new(10, 23, 45, 67));
        let targets = Arc::new(RedirectTargets {
            kept: format!("http://{alpha_addr}/kept"),
            beta_landed: format!("http://{beta_addr}/landed"),
            forbidden: format!("http://{forbidden_addr}/secret"),
            metadata: "http://169.254.169.254/latest/meta-data".to_string(),
            mapped_metadata: "http://[::ffff:169.254.169.254]/latest/meta-data".to_string(),
            nat64_metadata: "http://[64:ff9b::a9fe:a9fe]/latest/meta-data".to_string(),
            sixto4: "http://[2002:7f00:0001::1]/rss".to_string(),
            teredo: format!("http://[{teredo}]/tunnel"),
            userinfo: format!("http://admin:secret@{alpha_addr}/credential-landed"),
            localhost_dot: "http://foo.localhost./secret".to_string(),
            v6_loopback,
            rfc1918: "http://10.23.45.67/feed.xml".to_string(),
        });
        let alpha = start_probe(alpha_listener, Router::Alpha(targets), shared());
        let beta = start_probe(beta_listener, Router::Beta, shared());
        let forbidden = start_probe(forbidden_listener, Router::Sink, shared());
        Self {
            alpha,
            beta,
            forbidden,
            metadata,
            v6,
        }
    }
}

fn start_probe(listener: TcpListener, router: Router, shared: Shared) -> Probe {
    let addr = listener.local_addr().expect("listener addr");
    let probe_shared = shared.clone();
    let task = tokio::spawn(async move {
        loop {
            let accepted = listener.accept().await;
            let Ok((stream, _)) = accepted else {
                break;
            };
            let router = router.clone();
            let shared = shared.clone();
            let join = tokio::spawn(handle_client(stream, router, shared));
            drop(join);
        }
    });
    Probe {
        addr,
        shared: probe_shared,
        task,
    }
}

async fn try_bind_sink(addr: &str) -> Option<Probe> {
    let listener = TcpListener::bind(addr).await.ok()?;
    Some(start_probe(listener, Router::Sink, shared()))
}

fn optional_hits(probe: &Option<Probe>) -> usize {
    probe.as_ref().map(Probe::hits).unwrap_or(0)
}

async fn handle_client(mut stream: TcpStream, router: Router, shared: Shared) {
    let _ = stream.set_nodelay(true);
    let raw = read_request(&mut stream).await;
    if raw.is_empty() {
        return;
    }
    let path = request_target(&raw).to_string();
    let _previous_hits = shared.hits.fetch_add(1, Ordering::SeqCst);
    shared.requests.lock().expect("request log").push(raw);
    match &router {
        Router::Alpha(targets) => match alpha_response(&path, targets) {
            AlphaAction::Bytes(bytes) => send_all(&mut stream, &bytes).await,
            AlphaAction::DeclaredOversize => serve_declared(&mut stream, &shared.oversize).await,
            AlphaAction::ChunkedOversize => serve_chunked(&mut stream, &shared.oversize).await,
        },
        Router::Beta => {
            let bytes = beta_response(&path);
            send_all(&mut stream, &bytes).await;
        }
        Router::Sink => send_all(&mut stream, &ok_text("SINK_HIT")).await,
        Router::Feed(pages) => {
            let bytes = feed_response(&path, pages);
            send_all(&mut stream, &bytes).await;
        }
    }
}

async fn read_request(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    while let Ok(read) = stream.read(&mut tmp).await {
        if read == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..read]);
        if buf.windows(4).any(|window| window == b"\r\n\r\n") || buf.len() > 16_384 {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn request_target(raw: &str) -> &str {
    let line = raw.lines().next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let _method = parts.next();
    let target = parts.next().unwrap_or("/");
    let no_query = target.split('?').next().unwrap_or("/");
    if let Some(scheme_end) = no_query.find("://") {
        let after_scheme = &no_query[scheme_end + 3..];
        match after_scheme.find('/') {
            Some(index) => &after_scheme[index..],
            None => "/",
        }
    } else {
        no_query
    }
}

fn requests_for<'a>(requests: &'a [String], path: &str) -> Vec<&'a str> {
    requests
        .iter()
        .filter(|raw| request_target(raw) == path)
        .map(String::as_str)
        .collect()
}

fn contains_ci(raw: &str, needle: &str) -> bool {
    raw.to_ascii_lowercase()
        .contains(&needle.to_ascii_lowercase())
}

fn http_bytes(status: u16, reason: &str, extra: &[(&str, &str)], body: &str) -> Vec<u8> {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in extra {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    head.push_str(body);
    head.into_bytes()
}

fn redirect(location: &str) -> Vec<u8> {
    http_bytes(302, "Found", &[("Location", location)], "")
}

fn ok_text(body: &str) -> Vec<u8> {
    http_bytes(200, "OK", &[("Content-Type", "text/plain")], body)
}

fn hop_bytes(family: &str, raw: &str, redirect_while_below: usize, marker: &str) -> Vec<u8> {
    let Ok(step) = raw.parse::<usize>() else {
        return http_bytes(404, "Not Found", &[], "bad hop");
    };
    if step < redirect_while_below {
        let next = step + 1;
        redirect(&format!("/{family}/{next}"))
    } else {
        ok_text(marker)
    }
}

fn alpha_response(path: &str, targets: &RedirectTargets) -> AlphaAction {
    if let Some(rest) = path.strip_prefix("/hop5/") {
        return AlphaAction::Bytes(hop_bytes("hop5", rest, 5, "FIVE_HOP_OK"));
    }
    if let Some(rest) = path.strip_prefix("/hop6/") {
        return AlphaAction::Bytes(hop_bytes("hop6", rest, 6, "SIX_HOP_UNREACHABLE"));
    }
    match path {
        "/keep" => AlphaAction::Bytes(redirect(&targets.kept)),
        "/kept" => AlphaAction::Bytes(ok_text("KEPT_OK")),
        "/strip" => AlphaAction::Bytes(redirect(&targets.beta_landed)),
        "/to-forbidden" => AlphaAction::Bytes(redirect(&targets.forbidden)),
        "/to-metadata" => AlphaAction::Bytes(redirect(&targets.metadata)),
        "/to-mapped" => AlphaAction::Bytes(redirect(&targets.mapped_metadata)),
        "/to-nat64" => AlphaAction::Bytes(redirect(&targets.nat64_metadata)),
        "/to-6to4" => AlphaAction::Bytes(redirect(&targets.sixto4)),
        "/to-teredo" => AlphaAction::Bytes(redirect(&targets.teredo)),
        "/to-userinfo" => AlphaAction::Bytes(redirect(&targets.userinfo)),
        "/to-localhost" => AlphaAction::Bytes(redirect(&targets.localhost_dot)),
        "/to-v6" => AlphaAction::Bytes(redirect(&targets.v6_loopback)),
        "/to-rfc1918" => AlphaAction::Bytes(redirect(&targets.rfc1918)),
        "/oversize-declared" => AlphaAction::DeclaredOversize,
        "/oversize-chunked" => AlphaAction::ChunkedOversize,
        _ => AlphaAction::Bytes(http_bytes(404, "Not Found", &[], "missing")),
    }
}

fn beta_response(path: &str) -> Vec<u8> {
    if path == "/landed" {
        ok_text("LANDED_OK")
    } else {
        http_bytes(404, "Not Found", &[], "missing")
    }
}

fn feed_response(path: &str, pages: &FeedPages) -> Vec<u8> {
    match path {
        "/feed.xml" => http_bytes(
            200,
            "OK",
            &[("Content-Type", "application/rss+xml")],
            &pages.feed_xml,
        ),
        "/article" => http_bytes(
            200,
            "OK",
            &[("Content-Type", "text/html; charset=utf-8")],
            &pages.article_html,
        ),
        _ => http_bytes(404, "Not Found", &[], "missing"),
    }
}

async fn send_all(stream: &mut TcpStream, bytes: &[u8]) {
    if stream.write_all(bytes).await.is_ok() {
        let _ = stream.flush().await;
    }
}

async fn client_closed(stream: &mut TcpStream) -> bool {
    let mut buf = [0u8; 64];
    matches!(
        tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await,
        Ok(Ok(0)) | Ok(Err(_))
    )
}

async fn write_until_stall(stream: &mut TcpStream, total: usize, chunk: usize) -> usize {
    let payload = vec![b'Z'; chunk];
    let mut sent = 0usize;
    while sent < total {
        let size = chunk.min(total - sent);
        let write = stream.write_all(&payload[..size]);
        match tokio::time::timeout(Duration::from_millis(200), write).await {
            Ok(Ok(())) => sent += size,
            _ => break,
        }
    }
    sent
}

async fn write_declared_headers(stream: &mut TcpStream) -> std::io::Result<()> {
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {OVERSIZE_DECLARED_LEN}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(header.as_bytes()).await?;
    stream.flush().await
}

async fn write_chunked_prefix(stream: &mut TcpStream) -> std::io::Result<()> {
    let header = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n";
    stream.write_all(header.as_bytes()).await?;
    let chunk = vec![b'A'; OVERSIZE_CHUNK];
    let size = format!("{:x}\r\n", chunk.len());
    stream.write_all(size.as_bytes()).await?;
    stream.write_all(&chunk).await?;
    stream.write_all(b"\r\n").await?;
    stream.flush().await
}

async fn serve_declared(stream: &mut TcpStream, flags: &OversizeFlags) {
    if write_declared_headers(stream).await.is_ok() {
        let closed = client_closed(stream).await;
        let body_bytes = if closed {
            0
        } else {
            write_until_stall(stream, OVERSIZE_DECLARED_LEN, 16 * 1024).await
        };
        flags.declared_closed.store(closed, Ordering::SeqCst);
        flags
            .declared_body_bytes
            .store(body_bytes, Ordering::SeqCst);
    }
    let _finished = flags.finished.fetch_add(1, Ordering::SeqCst);
}

async fn serve_chunked(stream: &mut TcpStream, flags: &OversizeFlags) {
    if write_chunked_prefix(stream).await.is_ok() {
        let closed = client_closed(stream).await;
        let extra = if closed {
            0
        } else {
            write_until_stall(stream, OVERSIZE_DECLARED_LEN, 16 * 1024).await
        };
        flags.chunked_closed.store(closed, Ordering::SeqCst);
        flags.chunked_extra_bytes.store(extra, Ordering::SeqCst);
    }
    let _finished = flags.finished.fetch_add(1, Ordering::SeqCst);
}

async fn wait_oversize(flags: &OversizeFlags) {
    for _ in 0..200 {
        if flags.finished.load(Ordering::SeqCst) >= 2 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!(
        "oversize handlers unfinished ({})",
        flags.finished.load(Ordering::SeqCst)
    );
}

struct FetchedText {
    path: String,
    body: String,
}

async fn fetch_text(
    fetcher: &SafeHttpFetcher,
    url: &str,
    conditional: &FetchConditionalHeaders,
) -> FetchedText {
    match fetcher
        .fetch_with_limit(url, conditional, 64 * 1024, "*/*")
        .await
    {
        Ok(FetchOutcome::Fetched {
            final_url,
            body,
            status,
            ..
        }) => {
            assert_eq!(status, 200, "{url}");
            FetchedText {
                path: final_url.path().to_string(),
                body: String::from_utf8(body).unwrap_or_else(|_| panic!("{url} body")),
            }
        }
        Ok(FetchOutcome::NotModified { .. }) => panic!("{url} returned 304"),
        Err(err) => panic!("{url} failed: {:?} {}", err.code, err.message),
    }
}

async fn fetch_ssrf_message(fetcher: &SafeHttpFetcher, url: &str) -> String {
    let conditional = FetchConditionalHeaders::default();
    match fetcher
        .fetch_with_limit(url, &conditional, 64 * 1024, "*/*")
        .await
    {
        Err(err) => {
            assert_eq!(err.code, ErrorCode::SsrfBlocked, "{url} {}", err.message);
            err.message
        }
        Ok(_) => panic!("{url} was fetched"),
    }
}

fn assert_forwarded(requests: &[String], path: &str, forwarded: bool) {
    let matched = requests_for(requests, path);
    assert_eq!(matched.len(), 1, "{path}");
    let raw = matched[0];
    for needle in [
        "if-none-match",
        "if-modified-since",
        SECRET_ETAG,
        "21 oct 2015",
    ] {
        assert_eq!(
            contains_ci(raw, needle),
            forwarded,
            "{path} forwarded={forwarded} needle={needle}\n{raw}"
        );
    }
}

fn matrix_fetcher(ports: &[u16]) -> SafeHttpFetcher {
    let entries: Vec<String> = ports
        .iter()
        .map(|port| format!("127.0.0.1:{port}"))
        .collect();
    SafeHttpFetcher::new(SsrfGuard::new(entries), matrix_config()).expect("fetcher")
}

#[tokio::test]
async fn fetcher_redirect_hop_header_and_size_matrix() {
    let world = MatrixWorld::bind().await;
    let fetcher = matrix_fetcher(&[world.alpha.addr.port(), world.beta.addr.port()]);
    assert_eq!(fetcher.config().max_redirects, 5);
    assert!(!fetcher.config().allow_https_to_http_downgrade);
    assert_five_and_six_hops(&fetcher, &world).await;
    assert_conditional_header_isolation(&fetcher, &world).await;
    assert_blocked_redirects(&fetcher, &world).await;
    assert_oversize_aborts(&fetcher, &world).await;
}

async fn assert_five_and_six_hops(fetcher: &SafeHttpFetcher, world: &MatrixWorld) {
    let conditional = FetchConditionalHeaders::default();
    let five = fetch_text(fetcher, &world.alpha.url("/hop5/0"), &conditional).await;
    assert_eq!(five.path, "/hop5/5");
    assert_eq!(five.body, "FIVE_HOP_OK");

    let six_url = world.alpha.url("/hop6/0");
    let err = fetcher
        .fetch_with_limit(&six_url, &conditional, 64 * 1024, "*/*")
        .await
        .expect_err("6 hop chain must fail");
    assert_eq!(err.code, ErrorCode::FetchFailed);
    assert_eq!(err.message, "Exceeded maximum redirect hops (5)");
    assert!(!err.retryable);
    assert_eq!(err.http_status, Some(302));

    let log = world.alpha.requests();
    for step in 0..=5 {
        assert_eq!(requests_for(&log, &format!("/hop5/{step}")).len(), 1);
        assert_eq!(requests_for(&log, &format!("/hop6/{step}")).len(), 1);
    }
    assert!(requests_for(&log, "/hop5/6").is_empty());
    assert!(requests_for(&log, "/hop6/6").is_empty());
}

async fn assert_conditional_header_isolation(fetcher: &SafeHttpFetcher, world: &MatrixWorld) {
    let conditional = FetchConditionalHeaders {
        etag: Some(format!("W/\"{SECRET_ETAG}\"")),
        last_modified: Some(LAST_MODIFIED.to_string()),
    };
    let kept = fetch_text(fetcher, &world.alpha.url("/keep"), &conditional).await;
    assert_eq!(kept.path, "/kept");
    assert_eq!(kept.body, "KEPT_OK");
    let landed = fetch_text(fetcher, &world.alpha.url("/strip"), &conditional).await;
    assert_eq!(landed.path, "/landed");
    assert_eq!(landed.body, "LANDED_OK");

    let alpha_log = world.alpha.requests();
    assert_forwarded(&alpha_log, "/keep", true);
    assert_forwarded(&alpha_log, "/kept", true);
    assert_forwarded(&alpha_log, "/strip", true);
    let beta_log = world.beta.requests();
    assert_eq!(beta_log.len(), 1);
    assert_forwarded(&beta_log, "/landed", false);
    for raw in &beta_log {
        assert!(!contains_ci(raw, SECRET_ETAG), "{raw}");
        assert!(!contains_ci(raw, "if-none-match"), "{raw}");
        assert!(!contains_ci(raw, "if-modified-since"), "{raw}");
        assert!(!contains_ci(raw, "21 oct 2015"), "{raw}");
    }
}

async fn assert_blocked_redirects(fetcher: &SafeHttpFetcher, world: &MatrixWorld) {
    let metadata_before = optional_hits(&world.metadata);
    let v6_before = optional_hits(&world.v6);
    let forbidden_port = world.forbidden.addr.port().to_string();
    let cases = [
        ("/to-forbidden", forbidden_port),
        ("/to-metadata", "169.254.169.254".to_string()),
        ("/to-mapped", "169.254.169.254".to_string()),
        ("/to-nat64", "169.254.169.254".to_string()),
        ("/to-6to4", "127.0.0.1".to_string()),
        ("/to-teredo", "2001".to_string()),
        ("/to-userinfo", "Credential".to_string()),
        ("/to-localhost", "foo.localhost".to_string()),
        ("/to-v6", "::1".to_string()),
        ("/to-rfc1918", "10.23.45.67".to_string()),
    ];
    for (path, needle) in cases {
        let message = fetch_ssrf_message(fetcher, &world.alpha.url(path)).await;
        assert!(
            message.contains(&needle),
            "{path} message {message} missing {needle}"
        );
    }
    assert_eq!(world.forbidden.hits(), 0);
    assert_eq!(optional_hits(&world.metadata), metadata_before);
    assert_eq!(optional_hits(&world.v6), v6_before);
    let log = world.alpha.requests();
    assert!(requests_for(&log, "/credential-landed").is_empty());
}

async fn assert_oversize_aborts(fetcher: &SafeHttpFetcher, world: &MatrixWorld) {
    let conditional = FetchConditionalHeaders::default();
    let declared_limit = format!(
        "Content-Length ({OVERSIZE_DECLARED_LEN} bytes) exceeds limit ({OVERSIZE_LIMIT} bytes)"
    );
    let declared = fetcher
        .fetch_with_limit(
            &world.alpha.url("/oversize-declared"),
            &conditional,
            OVERSIZE_LIMIT,
            "*/*",
        )
        .await
        .expect_err("declared length");
    assert_eq!(declared.code, ErrorCode::FetchFailed);
    assert!(!declared.retryable);
    assert!(
        declared.message.contains(&declared_limit),
        "{}",
        declared.message
    );

    let chunked = fetcher
        .fetch_with_limit(
            &world.alpha.url("/oversize-chunked"),
            &conditional,
            OVERSIZE_LIMIT,
            "*/*",
        )
        .await
        .expect_err("chunked body");
    assert_eq!(chunked.code, ErrorCode::FetchFailed);
    assert_eq!(
        chunked.message,
        format!("Decompressed response body exceeded maximum limit of {OVERSIZE_LIMIT} bytes")
    );

    wait_oversize(world.alpha.oversize()).await;
    let flags = world.alpha.oversize();
    let declared_closed = flags.declared_closed.load(Ordering::SeqCst);
    let declared_body = flags.declared_body_bytes.load(Ordering::SeqCst);
    let chunked_closed = flags.chunked_closed.load(Ordering::SeqCst);
    let chunked_extra = flags.chunked_extra_bytes.load(Ordering::SeqCst);
    assert!(
        declared_closed && declared_body == 0,
        "declared oversize closed={declared_closed} body={declared_body}"
    );
    assert!(
        chunked_closed && chunked_extra == 0,
        "chunked oversize closed={chunked_closed} extra={chunked_extra}"
    );
}

fn loopback_feed(origin: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Loopback Feed</title><link>{origin}/</link>
<item><title>Loopback Story</title><link>{origin}/article</link>
<guid isPermaLink="false">loopback-story</guid>
<pubDate>Mon, 15 Jan 2024 12:00:00 GMT</pubDate>
<description>Local story</description></item></channel></rss>"#
    )
}

async fn spawn_feed_origin() -> Probe {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("feed listener");
    let addr = listener.local_addr().expect("feed addr");
    let origin = format!("http://{addr}");
    let pages = Arc::new(FeedPages {
        feed_xml: loopback_feed(&origin),
        article_html: "<!DOCTYPE html><html><head><title>Loopback Story</title></head><body><p>Full text body</p></body></html>"
            .to_string(),
    });
    start_probe(listener, Router::Feed(pages), shared())
}

fn assert_feed_untouched(origin: &Probe, feed_hits: usize) {
    assert_eq!(
        requests_for(&origin.requests(), "/feed.xml").len(),
        feed_hits
    );
    assert!(requests_for(&origin.requests(), "/article").is_empty());
}

fn assert_snapshot_errors_are_public(store: &UserStore) {
    let snap = store.snapshot().expect("snapshot");
    assert!(!snap.sources.is_empty());
    for source in &snap.sources {
        let status = source
            .fetch_status
            .as_ref()
            .unwrap_or_else(|| panic!("missing fetch status for {}", source.title));
        let err = status
            .last_error
            .as_deref()
            .unwrap_or_else(|| panic!("missing last_error for {}", source.title));
        assert_eq!(err, PUBLIC_SSRF_BLOCKED_MESSAGE, "{}", source.title);
        assert_no_endpoint_leak(err);
    }
}

fn blocked_opml(feed_url: &str) -> (String, Vec<String>) {
    let rows = [
        ("Allowlisted Loopback", feed_url),
        ("Rfc1918 Ten", "http://10.23.45.67/feed.xml"),
        ("Cloud Metadata", "http://169.254.169.254/latest/meta-data"),
        ("Loopback V6", "http://[::1]/feed.xml"),
        ("Ula Prefix", "http://[fd12:3456::1]/feed.xml"),
        ("Rfc1918 Sixteen", "http://192.168.1.50/rss"),
    ];
    let mut body = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<opml version="2.0"><head><title>Matrix</title></head><body>"#,
    );
    let mut expected = Vec::new();
    for (title, url) in rows {
        body.push_str(&format!(
            r#"<outline type="rss" text="{title}" title="{title}" xmlUrl="{url}"/>"#
        ));
        expected.push(format!("{title}: {PUBLIC_SSRF_BLOCKED_MESSAGE}"));
    }
    body.push_str("</body></opml>");
    (body, expected)
}

async fn subscribe_permit(
    coordinator: &Arc<IngestionCoordinator>,
    store: &Arc<UserStore>,
    feed_url: &str,
) {
    let response = coordinator
        .subscribe_and_fetch_with_policy(
            "matrix",
            Arc::clone(store),
            SubscribeSourceRequest {
                feed_url: feed_url.to_string(),
                title: Some("Allowlisted Loopback".into()),
                folder: Some("Security".into()),
                view_mode: Some(ViewMode::Article),
            },
            AllowlistPolicy::PermitOperatorAllowlist,
        )
        .await
        .expect("allow-listed port subscribes");
    assert!(response.refresh.error.is_none());
    let snap = store.snapshot().expect("snapshot");
    let source = snap
        .sources
        .iter()
        .find(|source| source.id == response.source.id)
        .expect("source");
    assert!(source
        .fetch_status
        .as_ref()
        .and_then(|status| status.last_error.as_deref())
        .is_none());
    assert!(snap
        .documents
        .iter()
        .any(|doc| doc.title == "Loopback Story"));
}

async fn reject_subscribe_public_only(
    coordinator: &Arc<IngestionCoordinator>,
    store: &Arc<UserStore>,
    feed_url: &str,
    origin: &Probe,
    feed_hits: usize,
) {
    let private_err = coordinator
        .subscribe_and_fetch_with_policy(
            "matrix",
            Arc::clone(store),
            SubscribeSourceRequest {
                feed_url: "http://10.23.45.67/feed.xml".to_string(),
                title: Some("Rfc1918".into()),
                folder: None,
                view_mode: None,
            },
            AllowlistPolicy::PublicOnly,
        )
        .await
        .expect_err("public-only private feed");
    assert_public_payload(&private_err);
    assert!(private_err.to_string().contains("10.23.45.67"));

    let allow_err = coordinator
        .subscribe_and_fetch_with_policy(
            "matrix",
            Arc::clone(store),
            SubscribeSourceRequest {
                feed_url: feed_url.to_string(),
                title: None,
                folder: None,
                view_mode: None,
            },
            AllowlistPolicy::PublicOnly,
        )
        .await
        .expect_err("public-only allow-listed feed");
    assert_public_payload(&allow_err);
    assert!(allow_err.to_string().contains("127.0.0.1"));
    assert_feed_untouched(origin, feed_hits);
    assert_eq!(store.snapshot().expect("snap").sources.len(), 1);
}

fn seed_private_story(store: &UserStore) {
    store
        .commit_events(
            EventActor::User,
            &[
                DomainCommand::UpsertSource {
                    id: "src_private_ten".to_string(),
                    kind: SourceKind::Rss,
                    title: "Rfc1918 Ten".to_string(),
                    site_url: None,
                    feed_url: Some("http://10.23.45.67/feed.xml".to_string()),
                },
                DomainCommand::UpsertSubscription {
                    id: "sub_private_ten".to_string(),
                    source_id: "src_private_ten".to_string(),
                    folder: "Security".to_string(),
                    title_override: None,
                    view_mode: ViewMode::Article,
                    is_muted: false,
                    is_paused: false,
                    sort_order: 2,
                },
                DomainCommand::IngestDocument {
                    id: "doc_private_story".to_string(),
                    source_id: Some("src_private_ten".to_string()),
                    kind: DocumentKind::StreamItem,
                    canonical_url: Some("http://10.23.45.67/private-story".to_string()),
                    title: "Private Story".to_string(),
                    author: None,
                    summary: "Hidden story".to_string(),
                    content_html: "<p>Hidden story</p>".to_string(),
                    plain_text: "Hidden story".to_string(),
                    published_at: 1_700_000_000_000,
                    published_at_estimated: None,
                    attachments: None,
                    thread_parent_id: None,
                },
            ],
        )
        .expect("seed private story");
}

async fn refresh_public_only(coordinator: &Arc<IngestionCoordinator>, store: &Arc<UserStore>) {
    let refresh = coordinator
        .refresh_sources_with_policy(
            "matrix",
            Arc::clone(store),
            RefreshSourcesRequest {
                source_ids: None,
                force: true,
            },
            AllowlistPolicy::PublicOnly,
        )
        .await
        .expect("refresh");
    assert_eq!(refresh.outcomes.len(), 2);
    assert_eq!(refresh.total_ingested, 0);
    for outcome in &refresh.outcomes {
        assert_eq!(outcome.outcome, RefreshOutcomeKind::Failed);
        assert_eq!(outcome.ingested_count, 0);
        let err = outcome.error.as_deref().expect("refresh error");
        assert_eq!(err, PUBLIC_SSRF_BLOCKED_MESSAGE);
        assert_no_endpoint_leak(err);
    }
    assert_snapshot_errors_are_public(store);
}

async fn discover_public_only(coordinator: &Arc<IngestionCoordinator>, origin: &Probe) {
    let targets = [
        origin.url("/article"),
        "http://10.23.45.67/private-story".to_string(),
        "http://169.254.169.254/latest/meta-data".to_string(),
    ];
    for url in targets {
        let discovered = coordinator
            .discover_site_with_policy(
                SiteDiscoverRequest {
                    url: url.clone(),
                    rsshub_base_url: Some("http://169.254.169.254/rsshub".to_string()),
                },
                DiscoveryOptions::default(),
                AllowlistPolicy::PublicOnly,
            )
            .await;
        let err = match discovered {
            Err(err) => err,
            Ok(_) => panic!("discovery should block {url}"),
        };
        assert_public_payload(&err);
        if url.contains("10.23.45.67") {
            assert!(err.to_string().contains("10.23.45.67"));
        }
        if url.contains("169.254.169.254") {
            assert!(err.to_string().contains("169.254.169.254"));
        }
        if url.contains("127.0.0.1") {
            assert!(err.to_string().contains("127.0.0.1"));
        }
    }
}

async fn extract_public_only(coordinator: &Arc<IngestionCoordinator>, store: &Arc<UserStore>) {
    let snap = store.snapshot().expect("snapshot");
    let local = snap
        .documents
        .iter()
        .find(|doc| doc.title == "Loopback Story")
        .expect("local document");
    let canonical = local.canonical_url.as_deref().expect("canonical");
    assert!(canonical.contains("127.0.0.1"), "{canonical}");
    assert!(canonical.contains("/article"), "{canonical}");

    let local_err = coordinator
        .extract_document_full_text_with_policy(
            Arc::clone(store),
            &local.id,
            AllowlistPolicy::PublicOnly,
        )
        .await
        .expect_err("extract allow-listed origin");
    assert_public_payload(&local_err);
    assert!(local_err.to_string().contains("127.0.0.1"));

    let private_err = coordinator
        .extract_document_full_text_with_policy(
            Arc::clone(store),
            "doc_private_story",
            AllowlistPolicy::PublicOnly,
        )
        .await
        .expect_err("extract private canonical");
    assert_public_payload(&private_err);
    assert!(private_err.to_string().contains("10.23.45.67"));

    let after = store.snapshot().expect("snapshot");
    for title in ["Loopback Story", "Private Story"] {
        let doc = after
            .documents
            .iter()
            .find(|doc| doc.title == title)
            .unwrap_or_else(|| panic!("missing {title}"));
        assert!(!doc.has_extracted_content, "{title}");
    }
}

async fn import_blocked_opml(
    coordinator: &Arc<IngestionCoordinator>,
    store: &Arc<UserStore>,
    feed_url: &str,
) {
    let (opml_xml, expected) = blocked_opml(feed_url);
    let imported = coordinator
        .import_opml_with_policy(
            "matrix",
            Arc::clone(store),
            OpmlImportRequest {
                opml_xml,
                default_folder: Some("Imports".to_string()),
                refresh_after_import: true,
            },
            AllowlistPolicy::PublicOnly,
        )
        .await
        .expect("opml");
    assert_eq!(imported.imported_sources, 0);
    assert_eq!(imported.ingested_documents, 0);
    assert_eq!(imported.skipped_invalid, expected.len());
    assert_eq!(imported.errors, expected);
    for err in &imported.errors {
        assert_no_endpoint_leak(err);
    }
    assert_eq!(store.snapshot().expect("snap").sources.len(), 2);
}

#[tokio::test]
async fn ingest_surfaces_store_public_ssrf_message_only() {
    let origin = spawn_feed_origin().await;
    let dir = tempdir().expect("tempdir");
    let store =
        Arc::new(UserStore::open_empty(dir.path().join("ssrf-matrix.sqlite")).expect("store"));
    let coordinator = IngestionCoordinator::new(
        SsrfGuard::new([format!("127.0.0.1:{}", origin.addr.port())]),
        matrix_config(),
    )
    .expect("coordinator");
    let feed_url = origin.url("/feed.xml");

    subscribe_permit(&coordinator, &store, &feed_url).await;
    let feed_hits = requests_for(&origin.requests(), "/feed.xml").len();
    assert!(feed_hits >= 1);
    assert!(requests_for(&origin.requests(), "/article").is_empty());

    reject_subscribe_public_only(&coordinator, &store, &feed_url, &origin, feed_hits).await;
    seed_private_story(&store);
    refresh_public_only(&coordinator, &store).await;
    assert_feed_untouched(&origin, feed_hits);

    discover_public_only(&coordinator, &origin).await;
    assert_feed_untouched(&origin, feed_hits);

    extract_public_only(&coordinator, &store).await;
    assert_feed_untouched(&origin, feed_hits);

    import_blocked_opml(&coordinator, &store, &feed_url).await;
    assert_feed_untouched(&origin, feed_hits);
    assert_snapshot_errors_are_public(&store);
}
