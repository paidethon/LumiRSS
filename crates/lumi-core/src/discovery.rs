//! Site discovery for feeds, CMS heuristics, JSON-LD capture, and fixed RSSHub bridges.
//!
//! Secondary HTTP probes honor the operator allow-list only when that probe shares the
//! initial hop's origin. Every other probe is public-only, so an untrusted page cannot
//! steer discovery into an allow-listed internal service. RSSHub candidates are built
//! from fixed route templates with validated path segments and are not fetched here.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use scraper::{ElementRef, Html, Selector};
use serde_json::Value;
use sha2::{Digest, Sha256};
use url::Url;

use crate::db::user::CandidateFeedDocument;
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::feed::{normalize_feed_url, parse_feed, ParsedFeed};
use crate::fetcher::{
    FetchConditionalHeaders, FetchFailure, FetchOutcome, SafeHttpFetcher, DEFAULT_ARTICLE_MAX_BYTES,
};
use crate::models::{
    DiscoveryCandidate, DiscoveryMethod, MediaKind, SiteCaptureRule, SiteCatalogEntry,
    SiteDiscoverRequest, SiteDiscoverResponse, SourceKind, ViewMode,
};
use crate::net::{AllowlistPolicy, SsrfGuard, ValidatedUrlSyntax};

pub const MAX_DISCOVERY_FETCHES_TOTAL: usize = 8;

const DISCOVERY_DEADLINE: Duration = Duration::from_secs(20);
const DISCOVERY_PROBE_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_JSON_LD_BLOCKS: usize = 16;
const MAX_JSON_LD_BYTES: usize = 256 * 1024;
const JSON_LD_MAX_DEPTH: usize = 8;
const JSON_LD_MAX_NODES: usize = 512;
const MAX_ALTERNATE_LINKS: usize = 24;
const MAX_LABEL_CHARS: usize = 300;
const MAX_DESCRIPTION_CHARS: usize = 500;
const MAX_FEED_URL_CHARS: usize = 2048;
const ALTERNATE_CONFIDENCE: f64 = 0.95;
const CMS_PLATFORM_CONFIDENCE: f64 = 0.84;
const CMS_GENERATOR_CONFIDENCE: f64 = 0.80;
const JSON_LD_LIST_CONFIDENCE: f64 = 0.81;
const JSON_LD_ARTICLES_CONFIDENCE: f64 = 0.77;
const CATALOG_CONFIDENCE: f64 = 0.88;
const HEURISTIC_CONFIDENCE: f64 = 0.72;
const RSSHUB_CONFIDENCE: f64 = 0.70;
const DISCOVERY_ACCEPT: &str = concat!(
    "text/html, application/xhtml+xml, application/rss+xml, ",
    "application/atom+xml, application/feed+json, application/json, ",
    "application/xml, text/xml, */*;q=0.5"
);

const GITHUB_NON_USER_ROOTS: &[&str] = &[
    "about",
    "account",
    "apps",
    "codespaces",
    "collections",
    "contact",
    "customer-stories",
    "education",
    "enterprise",
    "events",
    "explore",
    "features",
    "git-guides",
    "github-copilot",
    "gitignore",
    "issues",
    "join",
    "login",
    "logout",
    "marketplace",
    "new",
    "nonprofit",
    "notifications",
    "open-source",
    "orgs",
    "organizations",
    "pricing",
    "pull",
    "pulls",
    "readme",
    "search",
    "security",
    "sessions",
    "settings",
    "signup",
    "site",
    "solutions",
    "sponsors",
    "team",
    "topics",
    "trending",
    "users",
    "watching",
];

const TELEGRAM_RESERVED: &[&str] = &[
    "addstickers",
    "bg",
    "c",
    "contact",
    "faq",
    "iv",
    "joinchat",
    "login",
    "proxy",
    "s",
    "setlanguage",
    "share",
    "socks",
];

#[derive(Debug, Clone, Default)]
pub struct DiscoveryOptions {
    pub configured_rsshub_base_url: Option<String>,
    pub allow_client_rsshub_override: bool,
}

/// Discover feeds and capture rules for `req.url`.
///
/// The initial response is returned as a direct feed when it parses as one. Otherwise
/// HTML signals are extracted, the highest-confidence feed URLs are probed within
/// [`MAX_DISCOVERY_FETCHES_TOTAL`], and an optional RSSHub bridge is appended.
pub async fn discover_site(
    fetcher: &SafeHttpFetcher,
    req: &SiteDiscoverRequest,
    opts: &DiscoveryOptions,
) -> LumiResult<SiteDiscoverResponse> {
    discover_site_with_policy(fetcher, req, opts, AllowlistPolicy::PermitOperatorAllowlist).await
}

pub async fn discover_site_with_policy(
    fetcher: &SafeHttpFetcher,
    req: &SiteDiscoverRequest,
    opts: &DiscoveryOptions,
    policy: AllowlistPolicy,
) -> LumiResult<SiteDiscoverResponse> {
    let normalized = normalize_feed_url(&req.url)?;
    let hop0 = fetcher
        .guard()
        .validate_url_syntax_with_policy(&normalized, policy)?;
    let pending = discover_within_budget(fetcher, req, opts, &normalized, &hop0, policy);
    match tokio::time::timeout(DISCOVERY_DEADLINE, pending).await {
        Ok(result) => result,
        Err(_) => {
            let mut fallback = Vec::new();
            append_rsshub_candidates(fetcher, req, opts, &hop0.url, policy, &mut fallback);
            if !fallback.is_empty() {
                return Ok(SiteDiscoverResponse {
                    normalized_site_url: normalized,
                    page_title: None,
                    candidates: finalize_candidates(fallback),
                });
            }
            Err(LumiError::retryable(
                ErrorCode::FetchFailed,
                "Site discovery exceeded the 20s time budget",
            ))
        }
    }
}

/// Extract discovery candidates from an already-fetched HTML document.
pub fn extract_html_discovery_signals(
    raw_html: &str,
    page_url: &Url,
) -> LumiResult<Vec<DiscoveryCandidate>> {
    if !matches!(page_url.scheme(), "http" | "https") {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Discovery page URL must use http or https",
        ));
    }
    let document = Html::parse_document(raw_html);
    let link_base = resolution_base(&document, page_url);
    let mut candidates = Vec::new();
    collect_alternate_links(&document, page_url, &link_base, &mut candidates);
    collect_cms_candidates(&document, page_url, &mut candidates);
    if let Some(candidate) = json_ld_candidate(&document, page_url) {
        candidates.push(candidate);
    }
    append_capture_candidates(&mut candidates, raw_html, page_url);
    Ok(candidates)
}

/// Build RSSHub bridge candidates from fixed route templates.
///
/// `rsshub_base_url` is syntax-checked with the operator allow-list. Path segments taken
/// from `page_url` must match `^[A-Za-z0-9_.-]{1,64}$` and must not be `.` or `..`.
/// The page URL is never copied into `/transform/*` or a query string.
pub fn build_rsshub_bridge_candidates(
    page_url: &Url,
    rsshub_base_url: &str,
    guard: &SsrfGuard,
) -> LumiResult<Vec<DiscoveryCandidate>> {
    build_rsshub_bridge_candidates_with_policy(
        page_url,
        rsshub_base_url,
        guard,
        AllowlistPolicy::PermitOperatorAllowlist,
    )
}

pub fn build_rsshub_bridge_candidates_with_policy(
    page_url: &Url,
    rsshub_base_url: &str,
    guard: &SsrfGuard,
    policy: AllowlistPolicy,
) -> LumiResult<Vec<DiscoveryCandidate>> {
    let validated = guard.validate_url_syntax_with_policy(rsshub_base_url, policy)?;
    let mut candidates = Vec::new();
    for route in rsshub_routes(page_url) {
        let Some(feed_url) = join_rsshub_route(&validated.url, &route.route) else {
            continue;
        };
        if guard
            .validate_url_syntax_with_policy(&feed_url, policy)
            .is_err()
        {
            continue;
        }
        candidates.push(rsshub_candidate(route, feed_url, page_url));
    }
    Ok(candidates)
}

async fn discover_within_budget(
    fetcher: &SafeHttpFetcher,
    req: &SiteDiscoverRequest,
    opts: &DiscoveryOptions,
    normalized: &str,
    hop0: &ValidatedUrlSyntax,
    caller_policy: AllowlistPolicy,
) -> LumiResult<SiteDiscoverResponse> {
    let mut fetches = 0usize;
    let outcome = match discovery_fetch(fetcher, caller_policy, normalized, &mut fetches).await {
        Ok(outcome) => outcome,
        Err(err) if err.code() == ErrorCode::FetchFailed => {
            let mut fallback = Vec::new();
            append_rsshub_candidates(fetcher, req, opts, &hop0.url, caller_policy, &mut fallback);
            if !fallback.is_empty() {
                return Ok(SiteDiscoverResponse {
                    normalized_site_url: normalized.to_string(),
                    page_title: None,
                    candidates: finalize_candidates(fallback),
                });
            }
            return Err(err);
        }
        Err(err) => return Err(err),
    };
    let (final_url, body) = fetched_document(outcome)?;
    if let Some(response) = direct_feed_response(normalized, &final_url, &body) {
        return Ok(response);
    }

    let html = String::from_utf8_lossy(&body);
    let page_title = page_title_from_html(&html);
    let mut candidates = extract_html_discovery_signals(&html, &final_url)?;
    retain_probeable_links(&mut candidates, fetcher.guard(), hop0, caller_policy);
    candidates = dedup_candidates(candidates);
    let indexes = ranked_feed_indexes(&candidates);
    probe_feed_indexes(
        fetcher,
        hop0,
        caller_policy,
        &mut fetches,
        &mut candidates,
        indexes,
    )
    .await;
    append_rsshub_candidates(
        fetcher,
        req,
        opts,
        &final_url,
        caller_policy,
        &mut candidates,
    );

    Ok(SiteDiscoverResponse {
        normalized_site_url: normalized.to_string(),
        page_title,
        candidates: finalize_candidates(candidates),
    })
}

fn select_rsshub_base<'a>(
    req: &'a SiteDiscoverRequest,
    opts: &'a DiscoveryOptions,
) -> Option<&'a str> {
    let configured = trimmed_option(opts.configured_rsshub_base_url.as_deref());
    let client = trimmed_option(req.rsshub_base_url.as_deref());
    if opts.allow_client_rsshub_override {
        client.or(configured)
    } else {
        configured
    }
}

fn trimmed_option(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

async fn discovery_fetch(
    fetcher: &SafeHttpFetcher,
    policy: AllowlistPolicy,
    url: &str,
    fetches: &mut usize,
) -> LumiResult<FetchOutcome> {
    if *fetches >= MAX_DISCOVERY_FETCHES_TOTAL {
        return Err(LumiError::new(
            ErrorCode::FetchFailed,
            "Discovery HTTP fetch budget exhausted",
        ));
    }
    *fetches += 1;
    match tokio::time::timeout(
        DISCOVERY_PROBE_TIMEOUT,
        fetcher.fetch_with_limit_and_policy(
            url,
            &FetchConditionalHeaders::default(),
            DEFAULT_ARTICLE_MAX_BYTES,
            DISCOVERY_ACCEPT,
            policy,
        ),
    )
    .await
    {
        Ok(res) => res.map_err(FetchFailure::into_lumi_error),
        Err(_) => Err(LumiError::retryable(
            ErrorCode::FetchFailed,
            "Discovery HTTP probe timed out",
        )),
    }
}

fn fetched_document(outcome: FetchOutcome) -> LumiResult<(Url, Vec<u8>)> {
    match outcome {
        FetchOutcome::Fetched {
            final_url, body, ..
        } => Ok((final_url, body)),
        FetchOutcome::NotModified { .. } => Err(LumiError::new(
            ErrorCode::FetchFailed,
            "Discovery received HTTP 304 without a document body",
        )),
    }
}

fn direct_feed_response(
    normalized: &str,
    final_url: &Url,
    body: &[u8],
) -> Option<SiteDiscoverResponse> {
    let parsed = parse_feed(body, Some(final_url), "discovery", now_ms()).ok()?;
    let page_title = parsed.title.clone();
    Some(SiteDiscoverResponse {
        normalized_site_url: normalized.to_string(),
        page_title,
        candidates: vec![direct_candidate(normalized, final_url, &parsed)],
    })
}

fn direct_candidate(normalized: &str, final_url: &Url, parsed: &ParsedFeed) -> DiscoveryCandidate {
    let title = parsed
        .title
        .clone()
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| host_key(final_url));
    let sample_count = parsed.entries.len();
    CandidateDraft {
        method: DiscoveryMethod::DirectFeed,
        title,
        description: format!(
            "Live {} feed ({} entries)",
            source_kind_label(parsed.kind),
            sample_count
        ),
        confidence: 1.0,
        view_mode: recommend_view_mode(&parsed.entries),
        kind: parsed.kind,
        feed_url: Some(final_url.to_string()),
        site_url: parsed
            .site_url
            .clone()
            .or_else(|| Some(normalized.to_string())),
        capture_rule: None,
        catalog_id: None,
        sample_count,
        id_key: final_url.to_string(),
    }
    .build()
}

/// Prefer timed media, then a gallery-sized image set, then threaded posts.
fn recommend_view_mode(entries: &[CandidateFeedDocument]) -> ViewMode {
    let mut images = 0usize;
    let mut timed_media = false;
    let mut threaded = false;
    for entry in entries {
        if entry
            .thread_parent_id
            .as_deref()
            .is_some_and(|parent| !parent.is_empty())
        {
            threaded = true;
        }
        for attachment in &entry.attachments {
            match attachment.kind {
                MediaKind::Audio | MediaKind::Video | MediaKind::HlsStream => timed_media = true,
                MediaKind::Image => images = images.saturating_add(1),
                MediaKind::Attachment => {}
            }
        }
    }
    if timed_media {
        ViewMode::Media
    } else if images >= 3 {
        ViewMode::Gallery
    } else if threaded {
        ViewMode::Social
    } else {
        ViewMode::Article
    }
}

fn page_title_from_html(raw_html: &str) -> Option<String> {
    let document = Html::parse_document(raw_html);
    let selector = must_selector("title");
    let text = document
        .select(&selector)
        .next()?
        .text()
        .collect::<String>();
    polish_label_text(&text)
}

fn retain_probeable_links(
    candidates: &mut Vec<DiscoveryCandidate>,
    guard: &SsrfGuard,
    hop0: &ValidatedUrlSyntax,
    caller_policy: AllowlistPolicy,
) {
    candidates.retain(|candidate| match candidate.method {
        DiscoveryMethod::HtmlAlternateLink | DiscoveryMethod::CmsHeuristic => {
            candidate.feed_url.as_deref().is_some_and(|feed_url| {
                let policy = probe_policy(hop0, caller_policy, feed_url);
                guard
                    .validate_url_syntax_with_policy(feed_url, policy)
                    .is_ok()
            })
        }
        _ => true,
    });
}

/// Allow-list entries apply only when the caller itself holds `PermitOperatorAllowlist`
/// AND the probe shares `hop0`'s allow-listed origin.
fn probe_policy(
    hop0: &ValidatedUrlSyntax,
    caller_policy: AllowlistPolicy,
    probe_url: &str,
) -> AllowlistPolicy {
    if caller_policy != AllowlistPolicy::PermitOperatorAllowlist {
        return AllowlistPolicy::PublicOnly;
    }
    match Url::parse(probe_url) {
        Ok(url) if hop0.is_allowlisted && url.origin() == hop0.url.origin() => {
            AllowlistPolicy::PermitOperatorAllowlist
        }
        _ => AllowlistPolicy::PublicOnly,
    }
}

fn ranked_feed_indexes(candidates: &[DiscoveryCandidate]) -> Vec<usize> {
    let mut indexes: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| {
            matches!(
                candidate.method,
                DiscoveryMethod::HtmlAlternateLink | DiscoveryMethod::CmsHeuristic
            ) && candidate.feed_url.is_some()
        })
        .map(|(idx, _)| idx)
        .collect();
    indexes.sort_by(|&left, &right| {
        candidates[right]
            .confidence
            .total_cmp(&candidates[left].confidence)
            .then(left.cmp(&right))
    });
    indexes
}

async fn probe_feed_indexes(
    fetcher: &SafeHttpFetcher,
    hop0: &ValidatedUrlSyntax,
    caller_policy: AllowlistPolicy,
    fetches: &mut usize,
    candidates: &mut Vec<DiscoveryCandidate>,
    indexes: Vec<usize>,
) {
    let mut reject = Vec::new();
    for idx in indexes {
        if *fetches >= MAX_DISCOVERY_FETCHES_TOTAL {
            break;
        }
        let Some(feed_url) = candidates.get(idx).and_then(|cand| cand.feed_url.clone()) else {
            continue;
        };
        let policy = probe_policy(hop0, caller_policy, &feed_url);
        if fetcher
            .guard()
            .validate_url_syntax_with_policy(&feed_url, policy)
            .is_err()
        {
            reject.push(idx);
            continue;
        }
        *fetches += 1;
        match fetch_feed_document(fetcher, &feed_url, policy).await {
            Some((parsed, final_url)) => {
                if let Some(candidate) = candidates.get_mut(idx) {
                    apply_verified(candidate, &parsed, &final_url);
                }
            }
            None => reject.push(idx),
        }
    }
    reject.sort_unstable();
    reject.dedup();
    for idx in reject.into_iter().rev() {
        if idx < candidates.len() {
            candidates.remove(idx);
        }
    }
}

async fn fetch_feed_document(
    fetcher: &SafeHttpFetcher,
    feed_url: &str,
    policy: AllowlistPolicy,
) -> Option<(ParsedFeed, Url)> {
    let outcome = fetcher
        .fetch_with_limit_and_policy(
            feed_url,
            &FetchConditionalHeaders::default(),
            DEFAULT_ARTICLE_MAX_BYTES,
            DISCOVERY_ACCEPT,
            policy,
        )
        .await
        .ok()?;
    let FetchOutcome::Fetched {
        final_url, body, ..
    } = outcome
    else {
        return None;
    };
    let parsed = parse_feed(&body, Some(&final_url), "discovery", now_ms()).ok()?;
    Some((parsed, final_url))
}

fn apply_verified(candidate: &mut DiscoveryCandidate, parsed: &ParsedFeed, final_url: &Url) {
    if let Some(title) = parsed.title.as_deref().filter(|title| !title.is_empty()) {
        candidate.title = limit_chars(title, MAX_LABEL_CHARS);
    }
    candidate.source_kind = parsed.kind;
    candidate.sample_count = parsed.entries.len();
    candidate.recommended_view_mode = recommend_view_mode(&parsed.entries);
    candidate.feed_url = Some(final_url.to_string());
    candidate.description = format!(
        "Verified {} feed ({} entries)",
        source_kind_label(parsed.kind),
        parsed.entries.len()
    );
}

fn append_rsshub_candidates(
    fetcher: &SafeHttpFetcher,
    req: &SiteDiscoverRequest,
    opts: &DiscoveryOptions,
    page_url: &Url,
    caller_policy: AllowlistPolicy,
    candidates: &mut Vec<DiscoveryCandidate>,
) {
    let Some(base) = select_rsshub_base(req, opts) else {
        return;
    };
    match build_rsshub_bridge_candidates_with_policy(page_url, base, fetcher.guard(), caller_policy)
    {
        Ok(extra) => candidates.extend(extra),
        Err(err) => {
            tracing::debug!(%err, "skipping RSSHub bridge candidates");
        }
    }
}

fn finalize_candidates(mut candidates: Vec<DiscoveryCandidate>) -> Vec<DiscoveryCandidate> {
    for candidate in &mut candidates {
        candidate.confidence = clamp_confidence(candidate.confidence);
    }
    let mut candidates = dedup_candidates(candidates);
    sort_candidates(&mut candidates);
    candidates
}

fn dedup_candidates(candidates: Vec<DiscoveryCandidate>) -> Vec<DiscoveryCandidate> {
    let mut index_by_key: HashMap<String, usize> = HashMap::new();
    let mut deduped: Vec<DiscoveryCandidate> = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let key = candidate_dedup_key(&candidate);
        if let Some(&idx) = index_by_key.get(&key) {
            if candidate.confidence > deduped[idx].confidence {
                deduped[idx] = candidate;
            }
            continue;
        }
        index_by_key.insert(key, deduped.len());
        deduped.push(candidate);
    }
    deduped
}

fn candidate_dedup_key(candidate: &DiscoveryCandidate) -> String {
    if let Some(feed) = candidate.feed_url.as_deref() {
        return format!("feed:{}", feed_identity(feed));
    }
    if let Some(catalog_id) = candidate.catalog_id.as_deref() {
        return format!("catalog:{catalog_id}");
    }
    if let Some(rule) = candidate.capture_rule.as_ref() {
        return format!(
            "rule:{}:{}:{}:{}",
            method_key(candidate.method),
            rule.list_url,
            rule.item_selector,
            rule.use_json_ld
        );
    }
    format!(
        "other:{}:{}:{}",
        method_key(candidate.method),
        candidate.title,
        candidate.description
    )
}

fn sort_candidates(candidates: &mut [DiscoveryCandidate]) {
    candidates.sort_by(|left, right| {
        right
            .confidence
            .total_cmp(&left.confidence)
            .then_with(|| left.title.cmp(&right.title))
            .then_with(|| left.feed_url.cmp(&right.feed_url))
            .then_with(|| left.id.cmp(&right.id))
    });
}

fn clamp_confidence(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn resolution_base(document: &Html, page_url: &Url) -> Url {
    let selector = must_selector("base");
    let Some(element) = document.select(&selector).next() else {
        return page_url.clone();
    };
    let Some(href) = element.value().attr("href") else {
        return page_url.clone();
    };
    resolve_http_url(href, page_url)
        .and_then(|resolved| Url::parse(&resolved).ok())
        .unwrap_or_else(|| page_url.clone())
}

fn collect_alternate_links(
    document: &Html,
    page_url: &Url,
    link_base: &Url,
    candidates: &mut Vec<DiscoveryCandidate>,
) {
    let selector = must_selector("link");
    let mut found = 0usize;
    for element in document.select(&selector) {
        if found >= MAX_ALTERNATE_LINKS {
            break;
        }
        if push_alternate_link(element, page_url, link_base, candidates) {
            found += 1;
        }
    }
}

fn push_alternate_link(
    element: ElementRef<'_>,
    page_url: &Url,
    link_base: &Url,
    candidates: &mut Vec<DiscoveryCandidate>,
) -> bool {
    let rel = element.value().attr("rel").unwrap_or("");
    if !rel_has_alternate(rel) {
        return false;
    }
    let href = element.value().attr("href").unwrap_or("").trim();
    if href.is_empty() {
        return false;
    }
    let Some(feed_url) = resolve_http_url(href, link_base) else {
        return false;
    };
    if feed_url.len() > MAX_FEED_URL_CHARS || same_document(page_url, &feed_url) {
        return false;
    }
    let Some(kind) = classify_feed_link(element.value().attr("type"), &feed_url) else {
        return false;
    };
    let title = element
        .value()
        .attr("title")
        .and_then(polish_label_text)
        .unwrap_or_else(|| default_feed_title(kind).to_string());
    let id_key = feed_url.clone();
    candidates.push(
        CandidateDraft {
            method: DiscoveryMethod::HtmlAlternateLink,
            title,
            description: "HTML rel=alternate feed link".to_string(),
            confidence: ALTERNATE_CONFIDENCE,
            view_mode: ViewMode::Article,
            kind,
            feed_url: Some(feed_url),
            site_url: Some(page_url.to_string()),
            capture_rule: None,
            catalog_id: None,
            sample_count: 0,
            id_key,
        }
        .build(),
    );
    true
}

fn rel_has_alternate(rel: &str) -> bool {
    rel.split_whitespace()
        .any(|token| token.eq_ignore_ascii_case("alternate"))
}

fn classify_feed_link(type_attr: Option<&str>, feed_url: &str) -> Option<SourceKind> {
    let parsed = Url::parse(feed_url).ok()?;
    mime_feed_kind(type_attr.unwrap_or("")).or_else(|| href_feed_kind(&parsed))
}

fn mime_feed_kind(type_attr: &str) -> Option<SourceKind> {
    let mime = type_attr
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        "application/rss+xml" | "application/rdf+xml" | "text/rss" => Some(SourceKind::Rss),
        "application/atom+xml" => Some(SourceKind::Atom),
        "application/feed+json" => Some(SourceKind::JsonFeed),
        _ => None,
    }
}

fn href_feed_kind(url: &Url) -> Option<SourceKind> {
    let path = url.path().to_ascii_lowercase();
    let file = path
        .rsplit('/')
        .find(|segment| !segment.is_empty())
        .unwrap_or("");
    if file == "feed.json" || file.ends_with(".jsonfeed") {
        return Some(SourceKind::JsonFeed);
    }
    if file.ends_with(".atom") {
        return Some(SourceKind::Atom);
    }
    if file.ends_with(".rss") || file.ends_with(".rdf") || file == "feed.xml" {
        return Some(SourceKind::Rss);
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed == "/feed" || trimmed.ends_with("/feed") {
        Some(SourceKind::Rss)
    } else {
        None
    }
}

fn default_feed_title(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::Atom => "Atom feed",
        SourceKind::JsonFeed => "JSON Feed",
        _ => "RSS feed",
    }
}

fn collect_cms_candidates(
    document: &Html,
    page_url: &Url,
    candidates: &mut Vec<DiscoveryCandidate>,
) {
    let mut hints = platform_hints(page_url);
    for hint in generator_hints(document, page_url) {
        if hints
            .iter()
            .any(|existing| existing.feed_url == hint.feed_url)
        {
            continue;
        }
        hints.push(hint);
    }
    for hint in hints {
        candidates.push(hint_to_candidate(hint, page_url));
    }
}

fn platform_hints(page_url: &Url) -> Vec<FeedHint> {
    let mut hints = Vec::new();
    hints.extend(github_hints(page_url));
    hints.extend(reddit_hints(page_url));
    hints.extend(youtube_hints(page_url));
    hints.extend(hosted_cms_hints(page_url));
    hints
}

fn github_hints(page_url: &Url) -> Vec<FeedHint> {
    match github_path(page_url) {
        Some((owner, None)) => vec![feed_hint(
            format!("GitHub activity for {owner}"),
            "GitHub public user activity Atom feed",
            CMS_PLATFORM_CONFIDENCE,
            ViewMode::Social,
            SourceKind::Atom,
            format!("https://github.com/{owner}.atom"),
        )],
        Some((owner, Some(repo))) => {
            let root = format!("https://github.com/{owner}/{repo}");
            vec![
                feed_hint(
                    "GitHub releases",
                    "GitHub repository releases Atom feed",
                    CMS_PLATFORM_CONFIDENCE,
                    ViewMode::Article,
                    SourceKind::Atom,
                    format!("{root}/releases.atom"),
                ),
                feed_hint(
                    "GitHub commits",
                    "GitHub repository commits Atom feed",
                    CMS_PLATFORM_CONFIDENCE,
                    ViewMode::Article,
                    SourceKind::Atom,
                    format!("{root}/commits.atom"),
                ),
                feed_hint(
                    "GitHub discussions",
                    "GitHub repository discussions Atom feed",
                    CMS_PLATFORM_CONFIDENCE,
                    ViewMode::Article,
                    SourceKind::Atom,
                    format!("{root}/discussions.atom"),
                ),
            ]
        }
        None => Vec::new(),
    }
}

fn reddit_hints(page_url: &Url) -> Vec<FeedHint> {
    let Some(sub) = reddit_sub(page_url) else {
        return Vec::new();
    };
    vec![feed_hint(
        format!("Reddit r/{sub}"),
        "Subreddit RSS feed",
        CMS_PLATFORM_CONFIDENCE,
        ViewMode::Social,
        SourceKind::Rss,
        format!("https://www.reddit.com/r/{sub}/.rss"),
    )]
}

fn youtube_hints(page_url: &Url) -> Vec<FeedHint> {
    let Some(channel_id) = youtube_channel_id(page_url) else {
        return Vec::new();
    };
    vec![feed_hint(
        "YouTube channel",
        format!("YouTube uploads feed for channel {channel_id}"),
        CMS_PLATFORM_CONFIDENCE,
        ViewMode::Media,
        SourceKind::Atom,
        format!("https://www.youtube.com/feeds/videos.xml?channel_id={channel_id}"),
    )]
}

fn hosted_cms_hints(page_url: &Url) -> Vec<FeedHint> {
    let host = host_key(page_url);
    let scheme = page_url.scheme();
    let mut hints = Vec::new();
    if let Some(sub) = subdomain_label(&host, ".substack.com") {
        if let Ok(canon) = Url::parse(&format!("{scheme}://{sub}.substack.com/")) {
            push_root_feed(
                &mut hints,
                &canon,
                &RootFeed {
                    path: "feed",
                    title: "Substack feed",
                    description: "Substack publication feed",
                    confidence: CMS_PLATFORM_CONFIDENCE,
                    kind: SourceKind::Rss,
                },
            );
        }
    }
    if let Some(sub) = subdomain_label(&host, ".wordpress.com") {
        if let Ok(canon) = Url::parse(&format!("{scheme}://{sub}.wordpress.com/")) {
            push_root_feed(
                &mut hints,
                &canon,
                &RootFeed {
                    path: "feed/",
                    title: "WordPress.com feed",
                    description: "WordPress.com site feed",
                    confidence: CMS_PLATFORM_CONFIDENCE,
                    kind: SourceKind::Rss,
                },
            );
        }
    }
    if let Some(sub) = subdomain_label(&host, ".ghost.io") {
        if let Ok(canon) = Url::parse(&format!("{scheme}://{sub}.ghost.io/")) {
            push_root_feed(
                &mut hints,
                &canon,
                &RootFeed {
                    path: "rss/",
                    title: "Ghost feed",
                    description: "Ghost hosted site feed",
                    confidence: CMS_PLATFORM_CONFIDENCE,
                    kind: SourceKind::Rss,
                },
            );
        }
    }
    hints
}

fn generator_hints(document: &Html, page_url: &Url) -> Vec<FeedHint> {
    let tokens = generator_tokens(document);
    if tokens.is_empty() {
        return Vec::new();
    }
    let mut hints = Vec::new();
    if contains_cms_token(&tokens, "wordpress") {
        push_root_feed(
            &mut hints,
            page_url,
            &RootFeed {
                path: "feed/",
                title: "WordPress feed",
                description: "WordPress generator feed",
                confidence: CMS_GENERATOR_CONFIDENCE,
                kind: SourceKind::Rss,
            },
        );
    }
    if contains_cms_token(&tokens, "ghost") {
        push_root_feed(
            &mut hints,
            page_url,
            &RootFeed {
                path: "rss/",
                title: "Ghost feed",
                description: "Ghost generator feed",
                confidence: CMS_GENERATOR_CONFIDENCE,
                kind: SourceKind::Rss,
            },
        );
    }
    if contains_cms_token(&tokens, "substack") {
        push_root_feed(
            &mut hints,
            page_url,
            &RootFeed {
                path: "feed",
                title: "Substack feed",
                description: "Substack generator feed",
                confidence: CMS_GENERATOR_CONFIDENCE,
                kind: SourceKind::Rss,
            },
        );
    }
    if contains_cms_token(&tokens, "hugo") || contains_cms_token(&tokens, "jekyll") {
        push_static_feeds(
            &mut hints,
            page_url,
            &[
                ("index.xml", "Hugo/Jekyll index feed", SourceKind::Rss),
                ("atom.xml", "Hugo/Jekyll Atom feed", SourceKind::Atom),
                ("feed.xml", "Hugo/Jekyll feed", SourceKind::Rss),
                ("feed.json", "Hugo/Jekyll JSON feed", SourceKind::JsonFeed),
            ],
        );
    }
    if contains_cms_token(&tokens, "hexo") {
        push_root_feed(
            &mut hints,
            page_url,
            &RootFeed {
                path: "atom.xml",
                title: "Hexo feed",
                description: "Hexo generator feed",
                confidence: CMS_GENERATOR_CONFIDENCE,
                kind: SourceKind::Atom,
            },
        );
    }
    if contains_cms_token(&tokens, "docusaurus") {
        push_static_feeds(
            &mut hints,
            page_url,
            &[
                ("blog/rss.xml", "Docusaurus RSS feed", SourceKind::Rss),
                ("blog/atom.xml", "Docusaurus Atom feed", SourceKind::Atom),
            ],
        );
    }
    hints
}

fn push_static_feeds(
    hints: &mut Vec<FeedHint>,
    page_url: &Url,
    feeds: &[(&str, &str, SourceKind)],
) {
    for (path, title, kind) in feeds {
        push_root_feed(
            hints,
            page_url,
            &RootFeed {
                path,
                title,
                description: "Static-site generator feed",
                confidence: CMS_GENERATOR_CONFIDENCE,
                kind: *kind,
            },
        );
    }
}

fn generator_tokens(document: &Html) -> String {
    let selector = must_selector("meta");
    let mut combined = String::new();
    for element in document.select(&selector) {
        let name = element.value().attr("name").unwrap_or("");
        if !name.eq_ignore_ascii_case("generator") {
            continue;
        }
        let Some(content) = element.value().attr("content") else {
            continue;
        };
        if !combined.is_empty() {
            combined.push(' ');
        }
        combined.push_str(&content.to_ascii_lowercase());
    }
    combined
}

fn contains_cms_token(haystack: &str, needle: &str) -> bool {
    haystack
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .any(|part| part == needle)
}

fn push_root_feed(hints: &mut Vec<FeedHint>, page_url: &Url, feed: &RootFeed<'_>) {
    let Some(feed_url) = join_site_path(page_url, feed.path) else {
        return;
    };
    if hints.iter().any(|existing| existing.feed_url == feed_url) {
        return;
    }
    hints.push(feed_hint(
        feed.title,
        feed.description,
        feed.confidence,
        ViewMode::Article,
        feed.kind,
        feed_url,
    ));
}

struct RootFeed<'a> {
    path: &'a str,
    title: &'a str,
    description: &'a str,
    confidence: f64,
    kind: SourceKind,
}

fn json_ld_candidate(document: &Html, page_url: &Url) -> Option<DiscoveryCandidate> {
    let stats = collect_json_ld_stats(document);
    if stats.item_list_entries == 0 && stats.article_nodes < 2 {
        return None;
    }
    let open_graph = read_open_graph(document);
    let sample_count = stats.item_list_entries.max(stats.article_nodes);
    let confidence = if stats.item_list_entries > 0 {
        JSON_LD_LIST_CONFIDENCE
    } else {
        JSON_LD_ARTICLES_CONFIDENCE
    };
    let view_mode = view_mode_from_open_graph(&open_graph);
    let title = open_graph
        .title
        .unwrap_or_else(|| "Structured list".to_string());
    Some(
        CandidateDraft {
            method: DiscoveryMethod::JsonLd,
            title,
            description: format!("JSON-LD describes {sample_count} items on this page"),
            confidence,
            view_mode,
            kind: SourceKind::WebCapture,
            feed_url: None,
            site_url: Some(page_url.to_string()),
            capture_rule: Some(json_ld_capture_rule(page_url)),
            catalog_id: None,
            sample_count,
            id_key: page_url.to_string(),
        }
        .build(),
    )
}

fn collect_json_ld_stats(document: &Html) -> JsonLdStats {
    let selector = must_selector("script");
    let mut stats = JsonLdStats::default();
    let mut seen = 0usize;
    for element in document.select(&selector) {
        if !is_json_ld_script(element.value().attr("type").unwrap_or("")) {
            continue;
        }
        if seen >= MAX_JSON_LD_BLOCKS {
            break;
        }
        seen += 1;
        let text = element.text().collect::<String>();
        if text.len() > MAX_JSON_LD_BYTES {
            continue;
        }
        let trimmed = strip_json_ld_wrappers(&text);
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        walk_json_ld(&value, &mut stats, 0);
    }
    stats
}

fn is_json_ld_script(type_attr: &str) -> bool {
    type_attr
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .eq_ignore_ascii_case("application/ld+json")
}

fn strip_json_ld_wrappers(raw: &str) -> &str {
    let mut trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("<!--") {
        trimmed = rest.trim();
    }
    if let Some(rest) = trimmed.strip_suffix("-->") {
        trimmed = rest.trim();
    }
    trimmed
}

#[derive(Default)]
struct JsonLdStats {
    item_list_entries: usize,
    article_nodes: usize,
    nodes_visited: usize,
}

fn walk_json_ld(value: &Value, stats: &mut JsonLdStats, depth: usize) {
    if depth > JSON_LD_MAX_DEPTH || stats.nodes_visited >= JSON_LD_MAX_NODES {
        return;
    }
    stats.nodes_visited += 1;
    match value {
        Value::Array(items) => {
            for item in items {
                walk_json_ld(item, stats, depth + 1);
            }
        }
        Value::Object(map) => walk_json_ld_object(map, stats, depth),
        _ => {}
    }
}

fn walk_json_ld_object(
    map: &serde_json::Map<String, Value>,
    stats: &mut JsonLdStats,
    depth: usize,
) {
    let types = object_type_names(map);
    if types
        .iter()
        .any(|name| name.eq_ignore_ascii_case("ItemList"))
    {
        stats.item_list_entries = stats
            .item_list_entries
            .saturating_add(count_item_list_elements(map.get("itemListElement")));
    }
    if types.iter().any(|name| is_article_type(name)) {
        stats.article_nodes = stats.article_nodes.saturating_add(1);
    }
    if let Some(graph) = map.get("@graph") {
        walk_json_ld(graph, stats, depth + 1);
    }
    for (key, child) in map {
        if key.starts_with('@') || !matches!(child, Value::Object(_) | Value::Array(_)) {
            continue;
        }
        walk_json_ld(child, stats, depth + 1);
    }
}

fn object_type_names(map: &serde_json::Map<String, Value>) -> Vec<String> {
    match map.get("@type") {
        Some(Value::String(value)) => vec![normalized_type_name(value)],
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(normalized_type_name)
            .filter(|name| !name.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn normalized_type_name(raw: &str) -> String {
    raw.trim()
        .rsplit(['/', '#', ':'])
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

fn is_article_type(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "article" | "newsarticle" | "blogposting"
    )
}

fn count_item_list_elements(value: Option<&Value>) -> usize {
    match value {
        Some(Value::Array(items)) => items.len().min(500),
        Some(Value::Object(_)) => 1,
        _ => 0,
    }
}

struct OpenGraph {
    title: Option<String>,
    og_type: Option<String>,
    image_count: usize,
}

fn read_open_graph(document: &Html) -> OpenGraph {
    let selector = must_selector("meta");
    let mut graph = OpenGraph {
        title: None,
        og_type: None,
        image_count: 0,
    };
    for element in document.select(&selector) {
        let key = element
            .value()
            .attr("property")
            .or_else(|| element.value().attr("name"))
            .unwrap_or("")
            .trim();
        let content = element.value().attr("content").unwrap_or("").trim();
        if content.is_empty() || key.is_empty() {
            continue;
        }
        if key.eq_ignore_ascii_case("og:title") && graph.title.is_none() {
            graph.title = polish_label_text(content);
        } else if key.eq_ignore_ascii_case("og:type") && graph.og_type.is_none() {
            graph.og_type = Some(content.to_string());
        } else if is_og_image_key(key) {
            graph.image_count = graph.image_count.saturating_add(1);
        }
    }
    graph
}

fn is_og_image_key(key: &str) -> bool {
    key.eq_ignore_ascii_case("og:image") || key.eq_ignore_ascii_case("og:image:url")
}

fn view_mode_from_open_graph(graph: &OpenGraph) -> ViewMode {
    let kind = graph.og_type.as_deref().unwrap_or("").to_ascii_lowercase();
    if kind.starts_with("video") {
        ViewMode::Media
    } else if graph.image_count >= 3 {
        ViewMode::Gallery
    } else {
        ViewMode::Article
    }
}

fn json_ld_capture_rule(page_url: &Url) -> SiteCaptureRule {
    SiteCaptureRule {
        list_url: page_url.to_string(),
        item_selector: "article, main li, .post, .item".to_string(),
        title_selector: None,
        title_attr: None,
        link_selector: None,
        link_attr: None,
        summary_selector: None,
        summary_attr: None,
        content_selector: None,
        author_selector: None,
        author_attr: None,
        published_selector: None,
        published_attr: None,
        image_selector: None,
        image_attr: None,
        media_selector: None,
        media_attr: None,
        thread_parent_selector: None,
        thread_parent_attr: None,
        use_json_ld: true,
        max_items: 30,
    }
}

fn append_capture_candidates(
    candidates: &mut Vec<DiscoveryCandidate>,
    raw_html: &str,
    page_url: &Url,
) {
    for entry in crate::capture::match_site_catalog(page_url) {
        candidates.push(catalog_candidate(entry, page_url));
    }
    if let Some((rule, count, view_mode)) =
        crate::capture::synthesize_heuristic_capture_rule(raw_html, page_url)
    {
        candidates.push(heuristic_candidate(rule, count, view_mode, page_url));
    }
}

fn catalog_candidate(entry: SiteCatalogEntry, page_url: &Url) -> DiscoveryCandidate {
    let id_key = entry.id.clone();
    let title = if entry.name.trim().is_empty() {
        entry.id.clone()
    } else {
        entry.name
    };
    let description = if entry.description.trim().is_empty() {
        format!("Catalog pattern {}", entry.domain_pattern)
    } else {
        entry.description
    };
    CandidateDraft {
        method: DiscoveryMethod::SiteCatalog,
        title,
        description,
        confidence: CATALOG_CONFIDENCE,
        view_mode: entry.recommended_view_mode,
        kind: SourceKind::WebCapture,
        feed_url: None,
        site_url: Some(page_url.to_string()),
        capture_rule: Some(entry.default_rule),
        catalog_id: Some(entry.id),
        sample_count: 0,
        id_key,
    }
    .build()
}

fn heuristic_candidate(
    rule: SiteCaptureRule,
    count: usize,
    view_mode: ViewMode,
    page_url: &Url,
) -> DiscoveryCandidate {
    let id_key = format!("{}|{}", rule.list_url, rule.item_selector);
    CandidateDraft {
        method: DiscoveryMethod::DeclarativeHeuristic,
        title: "Heuristic capture".to_string(),
        description: format!("Declarative selectors matched {count} sample items"),
        confidence: HEURISTIC_CONFIDENCE,
        view_mode,
        kind: SourceKind::WebCapture,
        feed_url: None,
        site_url: Some(page_url.to_string()),
        capture_rule: Some(rule),
        catalog_id: None,
        sample_count: count,
        id_key,
    }
    .build()
}

struct RssHubRoute {
    title: String,
    description: String,
    view_mode: ViewMode,
    route: String,
}

fn rsshub_routes(page_url: &Url) -> Vec<RssHubRoute> {
    let mut routes = Vec::new();
    if let Some((owner, Some(repo))) = github_path(page_url) {
        routes.push(rsshub_route(
            "RSSHub GitHub issues",
            &format!("github/issue/{owner}/{repo}"),
            ViewMode::Article,
        ));
        routes.push(rsshub_route(
            "RSSHub GitHub pull requests",
            &format!("github/pull/{owner}/{repo}"),
            ViewMode::Article,
        ));
    }
    if let Some(sub) = reddit_sub(page_url) {
        routes.push(rsshub_route(
            &format!("RSSHub Reddit r/{sub}"),
            &format!("reddit/subreddit/{sub}"),
            ViewMode::Social,
        ));
    }
    if let Some(slug) = telegram_slug(page_url) {
        routes.push(rsshub_route(
            &format!("RSSHub Telegram {slug}"),
            &format!("telegram/channel/{slug}"),
            ViewMode::Social,
        ));
    }
    if let Some(uid) = bilibili_uid(page_url) {
        routes.push(rsshub_route(
            &format!("RSSHub Bilibili {uid}"),
            &format!("bilibili/user/video/{uid}"),
            ViewMode::Media,
        ));
    }
    routes
}

fn rsshub_route(title: &str, route: &str, view_mode: ViewMode) -> RssHubRoute {
    RssHubRoute {
        title: title.to_string(),
        description: format!("Fixed RSSHub route /{route}"),
        view_mode,
        route: route.to_string(),
    }
}

fn rsshub_candidate(route: RssHubRoute, feed_url: String, page_url: &Url) -> DiscoveryCandidate {
    let id_key = feed_url.clone();
    CandidateDraft {
        method: DiscoveryMethod::RsshubBridge,
        title: route.title,
        description: route.description,
        confidence: RSSHUB_CONFIDENCE,
        view_mode: route.view_mode,
        kind: SourceKind::Rss,
        feed_url: Some(feed_url),
        site_url: Some(page_url.to_string()),
        capture_rule: None,
        catalog_id: None,
        sample_count: 0,
        id_key,
    }
    .build()
}

fn join_rsshub_route(base: &Url, route: &str) -> Option<String> {
    if !route_is_fixed_template(route) {
        return None;
    }
    let mut root = base.clone();
    root.set_query(None);
    root.set_fragment(None);
    ensure_dir_path(&mut root);
    let prefix = root.path().to_string();
    let joined = root.join(route).ok()?;
    if !same_site(&joined, base) || !joined.path().starts_with(&prefix) {
        return None;
    }
    if joined.query().is_some() || joined.fragment().is_some() {
        return None;
    }
    Some(joined.to_string())
}

fn route_is_fixed_template(route: &str) -> bool {
    if route.to_ascii_lowercase().contains("transform") {
        return false;
    }
    let mut parts = route.split('/');
    match (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) {
        (Some("github"), Some("issue" | "pull"), Some(owner), Some(repo), None) => {
            is_safe_path_segment(owner) && is_safe_path_segment(repo)
        }
        (Some("telegram"), Some("channel"), Some(slug), None, None) => {
            is_safe_path_segment(slug) && !is_reserved_slug(slug, TELEGRAM_RESERVED)
        }
        (Some("bilibili"), Some("user"), Some("video"), Some(uid), None) => is_bilibili_uid(uid),
        (Some("reddit"), Some("subreddit"), Some(sub), None, None) => is_safe_path_segment(sub),
        _ => false,
    }
}

fn ensure_dir_path(url: &mut Url) {
    let path = url.path().to_string();
    if !path.is_empty() && path.ends_with('/') {
        return;
    }
    let mut next = if path.is_empty() {
        "/".to_string()
    } else {
        path
    };
    if !next.starts_with('/') {
        next.insert(0, '/');
    }
    if !next.ends_with('/') {
        next.push('/');
    }
    url.set_path(&next);
}

fn join_site_path(page_url: &Url, path: &str) -> Option<String> {
    let relative = path.trim_start_matches('/');
    if !is_safe_site_path(relative) {
        return None;
    }
    let mut root = page_url.clone();
    root.set_query(None);
    root.set_fragment(None);
    root.set_path("/");
    let joined = root.join(relative).ok()?;
    if !same_site(&joined, page_url) {
        return None;
    }
    Some(joined.to_string())
}

fn is_safe_site_path(path: &str) -> bool {
    let trimmed = path.trim_matches('/');
    !trimmed.is_empty() && trimmed.split('/').all(is_safe_path_segment)
}

fn same_site(left: &Url, right: &Url) -> bool {
    left.scheme() == right.scheme()
        && left.host() == right.host()
        && left.port_or_known_default() == right.port_or_known_default()
}

/// `^[A-Za-z0-9_.-]{1,64}$`, excluding `.` and `..`.
fn is_safe_path_segment(segment: &str) -> bool {
    let len = segment.len();
    if !(1..=64).contains(&len) || segment == "." || segment == ".." {
        return false;
    }
    segment
        .bytes()
        .all(|byte| matches!(byte, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'))
}

fn github_path(page_url: &Url) -> Option<(String, Option<String>)> {
    if host_key(page_url) != "github.com" {
        return None;
    }
    let segs = nonempty_segments(page_url);
    let owner = segs.first().copied()?;
    if !is_safe_path_segment(owner) || is_github_reserved(owner) {
        return None;
    }
    let repo = match segs.get(1).copied() {
        Some(repo) if is_safe_path_segment(repo) => Some(repo.to_string()),
        Some(_) => return None,
        None => None,
    };
    Some((owner.to_string(), repo))
}

fn is_github_reserved(segment: &str) -> bool {
    is_reserved_slug(segment, GITHUB_NON_USER_ROOTS)
}

fn reddit_sub(page_url: &Url) -> Option<String> {
    if !is_reddit_host(&host_key(page_url)) {
        return None;
    }
    let segs = nonempty_segments(page_url);
    if !segs
        .first()
        .is_some_and(|segment| segment.eq_ignore_ascii_case("r"))
    {
        return None;
    }
    let sub = segs.get(1).copied()?;
    if is_safe_path_segment(sub) {
        Some(sub.to_string())
    } else {
        None
    }
}

fn is_reddit_host(host: &str) -> bool {
    matches!(
        host,
        "reddit.com" | "old.reddit.com" | "np.reddit.com" | "new.reddit.com" | "m.reddit.com"
    )
}

fn youtube_channel_id(page_url: &Url) -> Option<String> {
    if !is_youtube_host(&host_key(page_url)) {
        return None;
    }
    let segs = nonempty_segments(page_url);
    if !segs
        .first()
        .is_some_and(|segment| segment.eq_ignore_ascii_case("channel"))
    {
        return None;
    }
    let channel_id = segs.get(1).copied()?;
    if is_youtube_channel_id(channel_id) {
        Some(channel_id.to_string())
    } else {
        None
    }
}

fn is_youtube_channel_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 24 || !value.starts_with("UC") {
        return false;
    }
    bytes
        .iter()
        .all(|byte| matches!(byte, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn is_youtube_host(host: &str) -> bool {
    matches!(host, "youtube.com" | "m.youtube.com" | "music.youtube.com")
}

fn telegram_slug(page_url: &Url) -> Option<String> {
    if !is_telegram_host(&host_key(page_url)) {
        return None;
    }
    let segs = nonempty_segments(page_url);
    let slug = match segs.as_slice() {
        [prefix, slug, ..] if prefix.eq_ignore_ascii_case("s") => *slug,
        [slug, ..] => *slug,
        _ => return None,
    };
    if !is_safe_path_segment(slug) || is_reserved_slug(slug, TELEGRAM_RESERVED) {
        return None;
    }
    Some(slug.to_string())
}

fn is_telegram_host(host: &str) -> bool {
    matches!(host, "t.me" | "telegram.me" | "telegram.dog")
}

fn bilibili_uid(page_url: &Url) -> Option<String> {
    let host = host_key(page_url);
    let segs = nonempty_segments(page_url);
    let uid = if host == "space.bilibili.com" {
        segs.first().copied()?
    } else if host == "bilibili.com"
        && segs
            .first()
            .is_some_and(|segment| segment.eq_ignore_ascii_case("space"))
    {
        segs.get(1).copied()?
    } else {
        return None;
    };
    if is_bilibili_uid(uid) {
        Some(uid.to_string())
    } else {
        None
    }
}

fn is_bilibili_uid(value: &str) -> bool {
    (1..=16).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_reserved_slug(segment: &str, table: &[&str]) -> bool {
    let lower = segment.to_ascii_lowercase();
    table.iter().any(|item| *item == lower)
}

fn subdomain_label<'a>(host: &'a str, suffix: &str) -> Option<&'a str> {
    let name = host.strip_suffix(suffix)?;
    if name.is_empty() || name.eq_ignore_ascii_case("www") || name.contains('.') {
        return None;
    }
    if is_safe_path_segment(name) {
        Some(name)
    } else {
        None
    }
}

fn nonempty_segments(url: &Url) -> Vec<&str> {
    url.path_segments()
        .map(|segments| segments.filter(|segment| !segment.is_empty()).collect())
        .unwrap_or_default()
}

fn host_key(url: &Url) -> String {
    let host = url
        .host_str()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    match host.strip_prefix("www.") {
        Some(stripped) => stripped.to_string(),
        None => host,
    }
}

fn resolve_http_url(raw: &str, base: &Url) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("file:")
        || lower.starts_with("mailto:")
    {
        return None;
    }
    let parsed = if let Ok(absolute) = Url::parse(trimmed) {
        absolute
    } else {
        base.join(trimmed).ok()?
    };
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.host_str().is_none()
    {
        return None;
    }
    Some(parsed.to_string())
}

fn same_document(page_url: &Url, feed_url: &str) -> bool {
    feed_identity(page_url.as_str()) == feed_identity(feed_url)
}

fn feed_identity(url: &str) -> String {
    normalize_feed_url(url).unwrap_or_else(|_| url.trim().to_string())
}

struct FeedHint {
    title: String,
    description: String,
    confidence: f64,
    view_mode: ViewMode,
    kind: SourceKind,
    feed_url: String,
}

fn feed_hint(
    title: impl Into<String>,
    description: impl Into<String>,
    confidence: f64,
    view_mode: ViewMode,
    kind: SourceKind,
    feed_url: impl Into<String>,
) -> FeedHint {
    FeedHint {
        title: title.into(),
        description: description.into(),
        confidence,
        view_mode,
        kind,
        feed_url: feed_url.into(),
    }
}

fn hint_to_candidate(hint: FeedHint, page_url: &Url) -> DiscoveryCandidate {
    let id_key = hint.feed_url.clone();
    CandidateDraft {
        method: DiscoveryMethod::CmsHeuristic,
        title: hint.title,
        description: hint.description,
        confidence: hint.confidence,
        view_mode: hint.view_mode,
        kind: hint.kind,
        feed_url: Some(hint.feed_url),
        site_url: Some(page_url.to_string()),
        capture_rule: None,
        catalog_id: None,
        sample_count: 0,
        id_key,
    }
    .build()
}

struct CandidateDraft {
    method: DiscoveryMethod,
    title: String,
    description: String,
    confidence: f64,
    view_mode: ViewMode,
    kind: SourceKind,
    feed_url: Option<String>,
    site_url: Option<String>,
    capture_rule: Option<SiteCaptureRule>,
    catalog_id: Option<String>,
    sample_count: usize,
    id_key: String,
}

impl CandidateDraft {
    fn build(self) -> DiscoveryCandidate {
        let id = discovery_id(self.method, &self.id_key);
        DiscoveryCandidate {
            id,
            method: self.method,
            title: limit_chars(&self.title, MAX_LABEL_CHARS),
            description: limit_chars(&self.description, MAX_DESCRIPTION_CHARS),
            confidence: clamp_confidence(self.confidence),
            recommended_view_mode: self.view_mode,
            source_kind: self.kind,
            feed_url: self.feed_url,
            site_url: self.site_url,
            capture_rule: self.capture_rule,
            catalog_id: self.catalog_id,
            sample_count: self.sample_count,
        }
    }
}

fn discovery_id(method: DiscoveryMethod, key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(method_key(method).as_bytes());
    hasher.update([0u8]);
    hasher.update(key.as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("disc_{}", &digest[..16])
}

fn method_key(method: DiscoveryMethod) -> &'static str {
    match method {
        DiscoveryMethod::DirectFeed => "direct_feed",
        DiscoveryMethod::HtmlAlternateLink => "html_alternate_link",
        DiscoveryMethod::CmsHeuristic => "cms_heuristic",
        DiscoveryMethod::JsonLd => "json_ld",
        DiscoveryMethod::SiteCatalog => "site_catalog",
        DiscoveryMethod::DeclarativeHeuristic => "declarative_heuristic",
        DiscoveryMethod::RsshubBridge => "rsshub_bridge",
    }
}

fn source_kind_label(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::Rss => "RSS",
        SourceKind::Atom => "Atom",
        SourceKind::JsonFeed => "JSON Feed",
        SourceKind::WebCapture => "web capture",
        SourceKind::WebsiteCms => "website",
        SourceKind::Xpath => "XPath",
        SourceKind::Newsletter => "newsletter",
        SourceKind::Book => "book",
    }
}

fn polish_label_text(raw: &str) -> Option<String> {
    let mut collapsed = String::new();
    for word in raw.split_whitespace() {
        if !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push_str(word);
    }
    if collapsed.is_empty() {
        None
    } else {
        Some(limit_chars(&collapsed, MAX_LABEL_CHARS))
    }
}

fn limit_chars(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

fn must_selector(query: &'static str) -> Selector {
    Selector::parse(query).expect("static discovery selector")
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::*;
    use crate::db::user::CandidateFeedDocument;
    use crate::error::ErrorCode;
    use crate::feed::parse_feed;
    use crate::fetcher::{FetchConfig, SafeHttpFetcher};
    use crate::models::{
        DiscoveryMethod, MediaAttachment, MediaKind, SiteDiscoverRequest, SourceKind, ViewMode,
    };
    use crate::net::{AllowlistPolicy, SsrfGuard};

    #[test]
    fn constants_and_page_title_match_the_contract() {
        assert_eq!(MAX_DISCOVERY_FETCHES_TOTAL, 8);
        assert_eq!(ALTERNATE_CONFIDENCE, 0.95);
        assert_eq!(CATALOG_CONFIDENCE, 0.88);
        assert_eq!(HEURISTIC_CONFIDENCE, 0.72);
        assert_eq!(
            page_title_from_html("<html><head><title>  Hello   World </title></head></html>")
                .as_deref(),
            Some("Hello World")
        );
        assert_eq!(page_title_from_html("<html></html>"), None);
        let err =
            extract_html_discovery_signals("<html></html>", &Url::parse("file:///tmp/x").unwrap())
                .unwrap_err();
        assert_eq!(err.code(), ErrorCode::ValidationFailed);
    }

    #[test]
    fn probe_policy_allowlist_is_same_origin_only() {
        let guard = SsrfGuard::new(["example.com", "127.0.0.1:8080"]);
        let hop0 = guard
            .validate_url_syntax("http://example.com/page")
            .unwrap();
        assert!(hop0.is_allowlisted);
        assert_eq!(
            probe_policy(
                &hop0,
                AllowlistPolicy::PermitOperatorAllowlist,
                "http://example.com:80/feed.xml"
            ),
            AllowlistPolicy::PermitOperatorAllowlist
        );
        assert_eq!(
            probe_policy(
                &hop0,
                AllowlistPolicy::PublicOnly,
                "http://example.com:80/feed.xml"
            ),
            AllowlistPolicy::PublicOnly
        );
        assert_eq!(
            probe_policy(
                &hop0,
                AllowlistPolicy::PermitOperatorAllowlist,
                "https://example.com/feed.xml"
            ),
            AllowlistPolicy::PublicOnly
        );
        assert_eq!(
            probe_policy(
                &hop0,
                AllowlistPolicy::PermitOperatorAllowlist,
                "http://example.com:81/feed.xml"
            ),
            AllowlistPolicy::PublicOnly
        );
        assert_eq!(
            probe_policy(
                &hop0,
                AllowlistPolicy::PermitOperatorAllowlist,
                "http://169.254.169.254/latest"
            ),
            AllowlistPolicy::PublicOnly
        );

        let loopback = guard
            .validate_url_syntax("http://127.0.0.1:8080/page")
            .unwrap();
        assert_eq!(
            probe_policy(
                &loopback,
                AllowlistPolicy::PermitOperatorAllowlist,
                "http://127.0.0.1:8080/feed.xml"
            ),
            AllowlistPolicy::PermitOperatorAllowlist
        );
        assert_eq!(
            probe_policy(
                &loopback,
                AllowlistPolicy::PermitOperatorAllowlist,
                "http://127.0.0.1:9/feed.xml"
            ),
            AllowlistPolicy::PublicOnly
        );

        let public = SsrfGuard::default()
            .validate_url_syntax("https://news.example/page")
            .unwrap();
        assert!(!public.is_allowlisted);
        assert_eq!(
            probe_policy(
                &public,
                AllowlistPolicy::PermitOperatorAllowlist,
                "https://news.example/feed.xml"
            ),
            AllowlistPolicy::PublicOnly
        );
    }

    #[test]
    fn public_pages_cannot_point_probes_at_allowlisted_hosts() {
        let guard = SsrfGuard::new(["example.com", "rsshub.internal"]);
        let html = r#"
            <link rel="alternate" type="application/rss+xml" href="http://example.com/feed.xml">
            <link rel="alternate" type="application/rss+xml" href="http://rsshub.internal:1200/github/issue/a/b">
            <link rel="alternate" type="application/rss+xml" href="http://169.254.169.254/latest/meta-data">
        "#;
        let page = Url::parse("http://example.com/news").unwrap();
        let mut candidates = extract_html_discovery_signals(html, &page).unwrap();
        let hop0 = guard.validate_url_syntax(page.as_str()).unwrap();
        retain_probeable_links(
            &mut candidates,
            &guard,
            &hop0,
            AllowlistPolicy::PermitOperatorAllowlist,
        );
        let urls = feeds_for(&candidates, DiscoveryMethod::HtmlAlternateLink);
        assert_eq!(urls, vec!["http://example.com/feed.xml".to_string()]);
    }

    #[test]
    fn alternate_links_honor_http_base_and_feed_kinds() {
        let ignored = r#"
            <base href="javascript:alert(1)">
            <base href="https://evil.example/owned/">
            <link rel="alternate" type="application/rss+xml" href="/feed.xml">
            <link rel="ALTERNATE" type="application/atom+xml" href="feed.atom">
        "#;
        let page = Url::parse("https://news.example/section/page").unwrap();
        let urls = feeds_for(
            &extract_html_discovery_signals(ignored, &page).unwrap(),
            DiscoveryMethod::HtmlAlternateLink,
        );
        assert_eq!(
            urls,
            vec![
                "https://news.example/feed.xml".to_string(),
                "https://news.example/section/feed.atom".to_string(),
            ]
        );

        let based = r#"
            <base href="https://cdn.example/root/">
            <link rel="alternate" type="application/rss+xml; charset=utf-8" title="  My Feed  " href="news.rss">
            <link rel="alternate" type="application/atom+xml" href="/feed">
            <link rel="alternate" type="application/feed+json" href="feed.json">
            <link rel="alternate" type="application/rss+xml" href="https://user:pass@news.example/secret.xml">
            <link rel="alternate" type="text/html" href="/article">
            <link rel="stylesheet" type="application/rss+xml" href="/should-not.xml">
            <link rel="alternate" href="/feeding">
        "#;
        let candidates = extract_html_discovery_signals(based, &page).unwrap();
        let alternates: Vec<_> = candidates
            .iter()
            .filter(|candidate| candidate.method == DiscoveryMethod::HtmlAlternateLink)
            .collect();
        assert!(alternates
            .iter()
            .all(|candidate| candidate.confidence == ALTERNATE_CONFIDENCE));
        assert_eq!(
            kind_for(&alternates, "https://cdn.example/root/news.rss"),
            Some(SourceKind::Rss)
        );
        assert_eq!(
            title_for(&alternates, "https://cdn.example/root/news.rss").as_deref(),
            Some("My Feed")
        );
        assert_eq!(
            kind_for(&alternates, "https://cdn.example/feed"),
            Some(SourceKind::Atom)
        );
        assert_eq!(
            kind_for(&alternates, "https://cdn.example/root/feed.json"),
            Some(SourceKind::JsonFeed)
        );
        assert!(alternates.iter().all(|candidate| !candidate
            .feed_url
            .as_deref()
            .unwrap_or("")
            .contains("user:pass")));
        assert!(alternates.iter().all(|candidate| !candidate
            .feed_url
            .as_deref()
            .unwrap_or("")
            .contains("should-not")));
    }

    #[test]
    fn cms_platforms_and_generators_emit_fixed_feeds() {
        let repo = Url::parse("https://github.com/tokio-rs/tokio/issues/1").unwrap();
        let repo_feeds = feeds_for(
            &extract_html_discovery_signals("<html></html>", &repo).unwrap(),
            DiscoveryMethod::CmsHeuristic,
        );
        assert!(repo_feeds.iter().any(|url| url.ends_with("/releases.atom")));
        assert!(repo_feeds.iter().any(|url| url.ends_with("/commits.atom")));
        assert!(repo_feeds
            .iter()
            .any(|url| url == "https://github.com/tokio-rs/tokio/discussions.atom"));
        assert!(repo_feeds
            .iter()
            .all(|url| url != "https://github.com/tokio-rs.atom"));
        assert!(extract_html_discovery_signals("<html></html>", &repo)
            .unwrap()
            .iter()
            .filter(|candidate| candidate.method == DiscoveryMethod::CmsHeuristic)
            .all(|candidate| candidate.confidence == CMS_PLATFORM_CONFIDENCE
                && candidate.source_kind == SourceKind::Atom));

        let user = Url::parse("https://github.com/torvalds").unwrap();
        assert_eq!(
            feeds_for(
                &extract_html_discovery_signals("<html></html>", &user).unwrap(),
                DiscoveryMethod::CmsHeuristic,
            ),
            vec!["https://github.com/torvalds.atom".to_string()]
        );
        let settings = Url::parse("https://github.com/settings").unwrap();
        assert!(feeds_for(
            &extract_html_discovery_signals("<html></html>", &settings).unwrap(),
            DiscoveryMethod::CmsHeuristic,
        )
        .is_empty());

        let reddit = Url::parse("https://old.reddit.com/r/rust/comments/abc").unwrap();
        let reddit_feeds = feeds_for(
            &extract_html_discovery_signals("<html></html>", &reddit).unwrap(),
            DiscoveryMethod::CmsHeuristic,
        );
        assert_eq!(
            reddit_feeds,
            vec!["https://www.reddit.com/r/rust/.rss".to_string()]
        );
        assert_eq!(
            extract_html_discovery_signals("<html></html>", &reddit)
                .unwrap()
                .iter()
                .find(|candidate| candidate.method == DiscoveryMethod::CmsHeuristic)
                .unwrap()
                .recommended_view_mode,
            ViewMode::Social
        );

        let channel = "UCuAXFkgsw1L7xaCfnd5JJOw";
        let channel_url = format!("https://www.youtube.com/channel/{channel}/videos");
        let youtube = Url::parse(&channel_url).unwrap();
        let youtube_feeds = feeds_for(
            &extract_html_discovery_signals("<html></html>", &youtube).unwrap(),
            DiscoveryMethod::CmsHeuristic,
        );
        assert_eq!(
            youtube_feeds,
            vec![format!(
                "https://www.youtube.com/feeds/videos.xml?channel_id={channel}"
            )]
        );
        let handle = Url::parse("https://www.youtube.com/@somewhere").unwrap();
        assert!(feeds_for(
            &extract_html_discovery_signals("<html></html>", &handle).unwrap(),
            DiscoveryMethod::CmsHeuristic,
        )
        .is_empty());
    }

    #[test]
    fn hosted_blogs_and_generators_emit_root_feeds() {
        let substack = Url::parse("https://www.example.substack.com/p/hello").unwrap();
        assert!(feeds_for(
            &extract_html_discovery_signals("<html></html>", &substack).unwrap(),
            DiscoveryMethod::CmsHeuristic,
        )
        .contains(&"https://example.substack.com/feed".to_string()));

        let wordpress_host = Url::parse("https://foo.wordpress.com/2024/05/x").unwrap();
        assert!(feeds_for(
            &extract_html_discovery_signals("<html></html>", &wordpress_host).unwrap(),
            DiscoveryMethod::CmsHeuristic,
        )
        .contains(&"https://foo.wordpress.com/feed/".to_string()));

        let page = Url::parse("https://blog.example/2024/05/hello").unwrap();
        let cases = [
            ("WordPress 6.4.2", "https://blog.example/feed/"),
            ("Ghost 5.75", "https://blog.example/rss/"),
            ("Substack", "https://blog.example/feed"),
            ("Hexo 7.0.0", "https://blog.example/atom.xml"),
        ];
        for (generator, expected) in cases {
            let html = format!(r#"<meta name="Generator" content="{generator}">"#);
            let candidates = extract_html_discovery_signals(&html, &page).unwrap();
            assert!(
                feeds_for(&candidates, DiscoveryMethod::CmsHeuristic)
                    .contains(&expected.to_string()),
                "{generator}"
            );
            assert_eq!(
                candidates
                    .iter()
                    .find(|candidate| candidate.feed_url.as_deref() == Some(expected))
                    .unwrap()
                    .confidence,
                CMS_GENERATOR_CONFIDENCE
            );
        }

        let hugo = r#"<meta name="generator" content="Hugo 0.120.0">"#;
        let hugo_feeds = feeds_for(
            &extract_html_discovery_signals(hugo, &page).unwrap(),
            DiscoveryMethod::CmsHeuristic,
        );
        for suffix in ["/index.xml", "/atom.xml", "/feed.xml", "/feed.json"] {
            assert!(
                hugo_feeds
                    .iter()
                    .any(|url| url == &format!("https://blog.example{suffix}")),
                "{suffix}"
            );
        }
        let docs = Url::parse("https://docs.example/docs/intro").unwrap();
        let docusaurus = r#"<meta name="generator" content="Docusaurus v3.1">"#;
        let doc_feeds = feeds_for(
            &extract_html_discovery_signals(docusaurus, &docs).unwrap(),
            DiscoveryMethod::CmsHeuristic,
        );
        assert!(doc_feeds.contains(&"https://docs.example/blog/rss.xml".to_string()));
        assert!(doc_feeds.contains(&"https://docs.example/blog/atom.xml".to_string()));
    }

    #[test]
    fn json_ld_emits_lists_and_skips_single_articles() {
        let page = Url::parse("https://news.example/blog").unwrap();
        let list = r#"
            <html><head>
            <meta property="og:title" content="Desk">
            <meta property="og:image" content="https://cdn.example/1.jpg">
            <meta property="og:image" content="https://cdn.example/2.jpg">
            <meta property="og:image:url" content="https://cdn.example/3.jpg">
            <script type="application/ld+json">
            {"@type":"CollectionPage","mainEntity":{"@type":"ItemList","itemListElement":[
              {"@type":"ListItem"},{"@type":"ListItem"},{"@type":"ListItem"}
            ]}}
            </script>
            </head></html>
        "#;
        let list_signals = extract_html_discovery_signals(list, &page).unwrap();
        let candidate = json_ld(&list_signals);
        assert_eq!(candidate.title, "Desk");
        assert_eq!(candidate.sample_count, 3);
        assert_eq!(candidate.confidence, JSON_LD_LIST_CONFIDENCE);
        assert_eq!(candidate.recommended_view_mode, ViewMode::Gallery);
        assert_eq!(candidate.source_kind, SourceKind::WebCapture);
        let rule = candidate.capture_rule.as_ref().unwrap();
        assert_eq!(rule.list_url, page.to_string());
        assert_eq!(rule.item_selector, "article, main li, .post, .item");
        assert!(rule.use_json_ld);
        assert_eq!(rule.max_items, 30);
        assert!(rule.title_selector.is_none());

        let video = r#"
            <meta property="og:type" content="video.other">
            <script type="application/ld+json; charset=utf-8">
            {"@type":"ItemList","itemListElement":{"@type":"ListItem"}}
            </script>
        "#;
        let video_signals = extract_html_discovery_signals(video, &page).unwrap();
        let video_candidate = json_ld(&video_signals);
        assert_eq!(video_candidate.recommended_view_mode, ViewMode::Media);
        assert_eq!(video_candidate.sample_count, 1);

        let graph = r#"<script type="application/ld+json">
            {"@graph":[{"@type":"Blog","name":"Notes"},{"@type":"BlogPosting","headline":"A"},{"@type":"BlogPosting","headline":"B"}]}
        </script>"#;
        let graph_signals = extract_html_discovery_signals(graph, &page).unwrap();
        let graph_candidate = json_ld(&graph_signals);
        assert_eq!(graph_candidate.sample_count, 2);
        assert_eq!(graph_candidate.confidence, JSON_LD_ARTICLES_CONFIDENCE);

        let articles = r#"<script type="application/ld+json">
            [{"@type":"https://schema.org/NewsArticle","headline":"A"},{"@type":"Article","headline":"B"}]
        </script>"#;
        assert_eq!(
            json_ld(&extract_html_discovery_signals(articles, &page).unwrap()).sample_count,
            2
        );

        let single = r#"<script type="application/ld+json">{"@type":"BlogPosting","headline":"Only"}</script>"#;
        assert!(extract_html_discovery_signals(single, &page)
            .unwrap()
            .iter()
            .all(|candidate| candidate.method != DiscoveryMethod::JsonLd));
        let article_page = r#"<script type="application/ld+json">
            {"@graph":[{"@type":"Blog","name":"Notes"},{"@type":"BlogPosting","headline":"Only"}]}
        </script>"#;
        assert!(extract_html_discovery_signals(article_page, &page)
            .unwrap()
            .iter()
            .all(|candidate| candidate.method != DiscoveryMethod::JsonLd));
    }

    #[test]
    fn json_ld_skips_oversized_blocks_and_the_seventeenth_script() {
        let page = Url::parse("https://news.example/blog").unwrap();
        let mut padding = String::from(
            r#"{"@type":"ItemList","itemListElement":[{"@type":"ListItem"},{"@type":"ListItem"}],"pad":""#,
        );
        padding.push_str(&" ".repeat(MAX_JSON_LD_BYTES));
        padding.push_str(r#""}"#);
        let mut html = String::from(r#"<html><head><script type="application/ld+json">"#);
        html.push_str(&padding);
        html.push_str(r#"</script><script type="application/ld+json">{"@type":"ItemList","itemListElement":[{"@type":"ListItem"}]}</script></head></html>"#);
        assert_eq!(
            json_ld(&extract_html_discovery_signals(&html, &page).unwrap()).sample_count,
            1
        );

        let mut capped = String::from("<html><head>");
        for _ in 0..MAX_JSON_LD_BLOCKS {
            capped.push_str(r#"<script type="application/ld+json">{"@type":"WebSite"}</script>"#);
        }
        capped.push_str(
            r#"<script type="application/ld+json">{"@type":"ItemList","itemListElement":[{"@type":"ListItem"},{"@type":"ListItem"}]}</script></head></html>"#,
        );
        assert!(extract_html_discovery_signals(&capped, &page)
            .unwrap()
            .iter()
            .all(|candidate| candidate.method != DiscoveryMethod::JsonLd));
    }

    #[test]
    fn capture_candidates_keep_contract_scores_when_present() {
        let page = Url::parse("https://news.example/").unwrap();
        let candidates = extract_html_discovery_signals("<html></html>", &page).unwrap();
        for candidate in candidates
            .iter()
            .filter(|candidate| candidate.method == DiscoveryMethod::SiteCatalog)
        {
            assert_eq!(candidate.confidence, CATALOG_CONFIDENCE);
            assert_eq!(candidate.source_kind, SourceKind::WebCapture);
            assert!(candidate.catalog_id.is_some());
            assert!(candidate.capture_rule.is_some());
            assert!(candidate.feed_url.is_none());
        }
        for candidate in candidates
            .iter()
            .filter(|candidate| candidate.method == DiscoveryMethod::DeclarativeHeuristic)
        {
            assert_eq!(candidate.confidence, HEURISTIC_CONFIDENCE);
            assert_eq!(candidate.source_kind, SourceKind::WebCapture);
            assert!(candidate.capture_rule.is_some());
            assert!(candidate.feed_url.is_none());
        }
    }

    #[test]
    fn rsshub_routes_stay_on_fixed_templates() {
        assert!(!route_is_fixed_template("transform/html"));
        assert!(!route_is_fixed_template("github/issue/../repo"));
        assert!(!route_is_fixed_template("github/issue/a/b/extra"));
        assert!(route_is_fixed_template("github/issue/tokio-rs/tokio"));
        assert!(!is_safe_path_segment(".."));
        assert!(!is_safe_path_segment("."));
        assert!(!is_safe_path_segment(""));
        assert!(!is_safe_path_segment(&"a".repeat(65)));
        assert!(is_safe_path_segment(&"a".repeat(64)));
        assert!(is_safe_path_segment("ok.name"));
        assert!(is_safe_path_segment("a..b"));
        assert!(!is_safe_path_segment("has space"));

        let guard = SsrfGuard::new(["rsshub.internal"]);
        let repo = Url::parse("https://github.com/tokio-rs/tokio?tab=readme").unwrap();
        let feeds = rsshub_feeds(&repo, "http://rsshub.internal:1200", &guard);
        assert!(
            feeds.contains(&"http://rsshub.internal:1200/github/issue/tokio-rs/tokio".to_string())
        );
        assert!(
            feeds.contains(&"http://rsshub.internal:1200/github/pull/tokio-rs/tokio".to_string())
        );
        assert!(feeds.iter().all(|url| {
            !url.contains("github.com") && !url.contains('?') && !url.contains("transform")
        }));

        let nested = rsshub_feeds(&repo, "http://rsshub.internal:1200/hub", &guard);
        assert!(nested
            .contains(&"http://rsshub.internal:1200/hub/github/issue/tokio-rs/tokio".to_string()));
        let stripped = rsshub_feeds(
            &repo,
            "http://rsshub.internal:1200/?url=http://127.0.0.1/secret#frag",
            &guard,
        );
        assert!(stripped.iter().all(|url| {
            !url.contains("url=") && !url.contains("127.0.0.1") && !url.contains('#')
        }));

        let public_guard = SsrfGuard::default();
        let telegram = Url::parse("https://t.me/s/durov").unwrap();
        assert_eq!(
            rsshub_feeds(&telegram, "https://rsshub.example/r/", &public_guard),
            vec!["https://rsshub.example/r/telegram/channel/durov".to_string()]
        );
        let encoded = Url::parse("https://t.me/bad%2Fslug").unwrap();
        assert!(rsshub_feeds(&encoded, "https://rsshub.example/", &public_guard).is_empty());
        let joinchat = Url::parse("https://t.me/joinchat/AAAA").unwrap();
        assert!(rsshub_feeds(&joinchat, "https://rsshub.example/", &public_guard).is_empty());

        let reddit = Url::parse("https://www.reddit.com/r/rust/").unwrap();
        assert_eq!(
            rsshub_feeds(&reddit, "https://rsshub.example/", &public_guard),
            vec!["https://rsshub.example/reddit/subreddit/rust".to_string()]
        );
        let long_sub = "b".repeat(65);
        let long_reddit = Url::parse(&format!("https://www.reddit.com/r/{long_sub}")).unwrap();
        assert!(rsshub_feeds(&long_reddit, "https://rsshub.example/", &public_guard).is_empty());
        let encoded_sub = Url::parse("https://www.reddit.com/r/%2e%2e").unwrap();
        assert!(rsshub_feeds(&encoded_sub, "https://rsshub.example/", &public_guard).is_empty());

        let bili = Url::parse("https://space.bilibili.com/8047632/video").unwrap();
        assert_eq!(
            rsshub_feeds(&bili, "https://rsshub.example/", &public_guard),
            vec!["https://rsshub.example/bilibili/user/video/8047632".to_string()]
        );
        let user = Url::parse("https://github.com/torvalds").unwrap();
        assert!(rsshub_feeds(&user, "https://rsshub.example/", &public_guard).is_empty());
        let transform =
            Url::parse("https://example.com/transform/html?url=http://127.0.0.1").unwrap();
        assert!(rsshub_feeds(&transform, "https://rsshub.example/", &public_guard).is_empty());

        let blocked =
            build_rsshub_bridge_candidates(&repo, "http://127.0.0.1:1200/", &SsrfGuard::default())
                .unwrap_err();
        assert_eq!(blocked.code(), ErrorCode::SsrfBlocked);
        let metadata =
            build_rsshub_bridge_candidates(&repo, "http://169.254.169.254/", &SsrfGuard::default())
                .unwrap_err();
        assert_eq!(metadata.code(), ErrorCode::SsrfBlocked);
    }

    #[test]
    fn client_rsshub_override_is_opt_in() {
        let req = SiteDiscoverRequest {
            url: "https://example.com".into(),
            rsshub_base_url: Some("  http://client.example/rsshub  ".into()),
        };
        let configured = DiscoveryOptions {
            configured_rsshub_base_url: Some(" http://rsshub.internal:1200 ".into()),
            allow_client_rsshub_override: false,
        };
        assert_eq!(
            select_rsshub_base(&req, &configured),
            Some("http://rsshub.internal:1200")
        );
        let allowed = DiscoveryOptions {
            configured_rsshub_base_url: configured.configured_rsshub_base_url.clone(),
            allow_client_rsshub_override: true,
        };
        assert_eq!(
            select_rsshub_base(&req, &allowed),
            Some("http://client.example/rsshub")
        );
        let blank = SiteDiscoverRequest {
            url: "https://example.com".into(),
            rsshub_base_url: Some("   ".into()),
        };
        assert_eq!(
            select_rsshub_base(&blank, &allowed),
            Some("http://rsshub.internal:1200")
        );
        let unset = DiscoveryOptions::default();
        assert_eq!(select_rsshub_base(&req, &unset), None);
    }

    #[test]
    fn view_mode_prefers_timed_media_then_gallery_then_thread() {
        assert_eq!(
            recommend_view_mode(&[entry(vec![], None)]),
            ViewMode::Article
        );
        assert_eq!(
            recommend_view_mode(&[entry(vec![image("1"), image("2")], None)]),
            ViewMode::Article
        );
        assert_eq!(
            recommend_view_mode(&[entry(vec![image("1"), image("2"), image("3")], None)]),
            ViewMode::Gallery
        );
        assert_eq!(
            recommend_view_mode(&[entry(vec![], Some("parent"))]),
            ViewMode::Social
        );
        assert_eq!(
            recommend_view_mode(&[entry(vec![], Some(""))]),
            ViewMode::Article
        );
        assert_eq!(
            recommend_view_mode(&[entry(
                vec![image("1"), image("2"), image("3")],
                Some("parent")
            )]),
            ViewMode::Gallery
        );
        assert_eq!(
            recommend_view_mode(&[entry(
                vec![
                    attachment("https://cdn.example/a.mp3", MediaKind::Audio),
                    image("1"),
                    image("2"),
                    image("3"),
                ],
                Some("parent")
            )]),
            ViewMode::Media
        );
        assert_eq!(
            recommend_view_mode(&[entry(
                vec![attachment("https://cdn.example/a.mp4", MediaKind::Video)],
                None
            )]),
            ViewMode::Media
        );
        assert_eq!(
            recommend_view_mode(&[entry(
                vec![attachment(
                    "https://cdn.example/a.m3u8",
                    MediaKind::HlsStream
                )],
                None
            )]),
            ViewMode::Media
        );
    }

    #[test]
    fn parsed_feeds_infer_media_gallery_and_social() {
        let audio = r#"<?xml version="1.0"?>
            <rss version="2.0"><channel><title>Pod</title>
            <item><title>Ep</title><link>https://example.com/ep</link>
            <enclosure url="https://cdn.example/ep.mp3" type="audio/mpeg"/>
            </item></channel></rss>"#;
        let parsed = parse_feed(audio.as_bytes(), None, "discovery", 1).unwrap();
        assert_eq!(recommend_view_mode(&parsed.entries), ViewMode::Media);

        let photos = r#"<?xml version="1.0"?>
            <rss version="2.0"><channel><title>Photos</title>
            <item><title>Album</title><link>https://example.com/a</link>
            <enclosure url="https://cdn.example/1.jpg" type="image/jpeg"/>
            <enclosure url="https://cdn.example/2.jpg" type="image/jpeg"/>
            <enclosure url="https://cdn.example/3.jpg" type="image/jpeg"/>
            </item></channel></rss>"#;
        let parsed = parse_feed(photos.as_bytes(), None, "discovery", 1).unwrap();
        assert_eq!(recommend_view_mode(&parsed.entries), ViewMode::Gallery);

        let thread = r#"<?xml version="1.0"?>
            <rss version="2.0" xmlns:thr="http://purl.org/syndication/thread/1.0">
            <channel><title>Thread</title>
            <item><title>Reply</title><link>https://example.com/r</link>
            <thr:in-reply-to ref="parent-1"/>
            </item></channel></rss>"#;
        let parsed = parse_feed(thread.as_bytes(), None, "discovery", 1).unwrap();
        assert_eq!(recommend_view_mode(&parsed.entries), ViewMode::Social);

        let json = r#"{"version":"https://jsonfeed.org/version/1.1","title":"Streams","items":[
            {"id":"1","title":"Live","url":"https://example.com/live","attachments":[
              {"url":"https://cdn.example/live.m3u8","mime_type":"application/vnd.apple.mpegurl"}]}]}"#;
        let parsed = parse_feed(json.as_bytes(), None, "discovery", 1).unwrap();
        assert_eq!(parsed.kind, SourceKind::JsonFeed);
        assert_eq!(recommend_view_mode(&parsed.entries), ViewMode::Media);
    }

    #[test]
    fn candidates_are_deduped_clamped_and_sorted() {
        let candidates = vec![
            bare(
                DiscoveryMethod::CmsHeuristic,
                0.2,
                "low",
                Some("https://example.com/feed.xml"),
            ),
            bare(
                DiscoveryMethod::HtmlAlternateLink,
                f64::NAN,
                "nan",
                Some("https://example.com/other.xml"),
            ),
            bare(
                DiscoveryMethod::HtmlAlternateLink,
                1.4,
                "high",
                Some("https://example.com/feed.xml"),
            ),
            bare(DiscoveryMethod::SiteCatalog, 0.88, "catalog", None),
            bare(
                DiscoveryMethod::HtmlAlternateLink,
                0.5,
                "first",
                Some("https://example.com/same.xml"),
            ),
            bare(
                DiscoveryMethod::CmsHeuristic,
                0.5,
                "second",
                Some("https://example.com/same.xml"),
            ),
        ];
        let done = finalize_candidates(candidates);
        assert_eq!(done[0].title, "high");
        assert_eq!(done[0].confidence, 1.0);
        assert_eq!(done[0].method, DiscoveryMethod::HtmlAlternateLink);
        assert_eq!(done[1].title, "catalog");
        assert_eq!(done[1].confidence, 0.88);
        let same = done
            .iter()
            .find(|candidate| candidate.feed_url.as_deref() == Some("https://example.com/same.xml"))
            .unwrap();
        assert_eq!(same.title, "first");
        assert_eq!(
            done.iter()
                .find(|candidate| candidate.title == "nan")
                .unwrap()
                .confidence,
            0.0
        );
        let mut previous = f64::MAX;
        for candidate in &done {
            assert!(candidate.confidence <= previous);
            assert!(candidate.confidence.is_finite());
            assert!((0.0..=1.0).contains(&candidate.confidence));
            previous = candidate.confidence;
        }
    }

    #[tokio::test]
    async fn discover_site_rejects_bad_urls_before_fetch() {
        let fetcher = SafeHttpFetcher::new(SsrfGuard::default(), FetchConfig::default()).unwrap();
        let opts = DiscoveryOptions::default();
        let cases = [
            ("", ErrorCode::ValidationFailed),
            ("ftp://example.com/feed", ErrorCode::ValidationFailed),
            (
                "http://user:pass@example.com/feed",
                ErrorCode::ValidationFailed,
            ),
            ("http://127.0.0.1/feed.xml", ErrorCode::SsrfBlocked),
            ("http://169.254.169.254/latest", ErrorCode::SsrfBlocked),
            ("http://localhost/feed", ErrorCode::SsrfBlocked),
        ];
        for (url, code) in cases {
            let err = discover_site(
                &fetcher,
                &SiteDiscoverRequest {
                    url: url.to_string(),
                    rsshub_base_url: None,
                },
                &opts,
            )
            .await
            .unwrap_err();
            assert_eq!(err.code(), code, "{url}");
        }
    }

    #[tokio::test]
    async fn discover_site_direct_feed_is_one_fetch_and_media() {
        let mut routes = HashMap::new();
        routes.insert("/pod.xml".to_string(), rss_with_audio("Pod"));
        let (addr, hits, server) = spawn_routes(routes).await;
        let url = format!("http://127.0.0.1:{}/pod.xml", addr.port());
        let response = discover_site(
            &test_fetcher(addr.port()),
            &SiteDiscoverRequest {
                url: url.clone(),
                rsshub_base_url: None,
            },
            &DiscoveryOptions::default(),
        )
        .await
        .unwrap();
        server.abort();

        assert_eq!(hits.lock().unwrap().as_slice(), ["/pod.xml".to_string()]);
        assert_eq!(
            response.normalized_site_url,
            normalize_feed_url(&url).unwrap()
        );
        assert_eq!(response.page_title.as_deref(), Some("Pod"));
        assert_eq!(response.candidates.len(), 1);
        let candidate = &response.candidates[0];
        assert_eq!(candidate.method, DiscoveryMethod::DirectFeed);
        assert_eq!(candidate.confidence, 1.0);
        assert_eq!(candidate.sample_count, 1);
        assert_eq!(candidate.source_kind, SourceKind::Rss);
        assert_eq!(candidate.recommended_view_mode, ViewMode::Media);
        assert!(candidate.id.starts_with("disc_"));
    }

    #[tokio::test]
    async fn discover_site_verifies_same_origin_alternate_and_drops_metadata() {
        let mut routes = HashMap::new();
        routes.insert(
            "/".to_string(),
            "<!DOCTYPE html><html><head><title>Hello World</title>\
<link rel=\"alternate\" type=\"application/rss+xml\" href=\"/show.xml\">\
<link rel=\"alternate\" type=\"application/rss+xml\" href=\"http://169.254.169.254/latest/meta-data.rss\">\
<link rel=\"alternate\" type=\"application/rss+xml\" href=\"http://127.0.0.1:1/secret.rss\">\
</head><body></body></html>"
                .to_string(),
        );
        routes.insert("/show.xml".to_string(), rss_with_audio("Show"));
        let (addr, hits, server) = spawn_routes(routes).await;
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let response = discover_site(
            &test_fetcher(addr.port()),
            &SiteDiscoverRequest {
                url,
                rsshub_base_url: Some("http://169.254.169.254/".into()),
            },
            &DiscoveryOptions {
                configured_rsshub_base_url: Some("http://127.0.0.1:1/".into()),
                allow_client_rsshub_override: false,
            },
        )
        .await
        .unwrap();
        server.abort();

        let recorded = hits.lock().unwrap().clone();
        assert_eq!(recorded.len(), 2);
        assert!(recorded.contains(&"/".to_string()));
        assert!(recorded.contains(&"/show.xml".to_string()));
        assert_eq!(response.page_title.as_deref(), Some("Hello World"));
        let show = response
            .candidates
            .iter()
            .find(|candidate| {
                candidate
                    .feed_url
                    .as_deref()
                    .is_some_and(|feed| feed.ends_with("/show.xml"))
            })
            .unwrap();
        assert_eq!(show.sample_count, 1);
        assert_eq!(show.recommended_view_mode, ViewMode::Media);
        assert_eq!(show.confidence, ALTERNATE_CONFIDENCE);
        assert_eq!(show.title, "Show");
        assert!(response.candidates.iter().all(|candidate| {
            candidate
                .feed_url
                .as_deref()
                .is_none_or(|feed| !feed.contains("169.254.169.254") && !feed.contains(":1/"))
        }));
        assert!(response
            .candidates
            .windows(2)
            .all(|pair| { pair[0].confidence >= pair[1].confidence }));
    }

    #[tokio::test]
    async fn discover_site_stops_after_eight_fetches() {
        let mut routes = HashMap::new();
        let mut links = String::new();
        for idx in 0..9 {
            let path = format!("/f{idx}.xml");
            links.push_str(&format!(
                r#"<link rel="alternate" type="application/rss+xml" title="Link{idx}" href="{path}">"#
            ));
            routes.insert(path, rss_items(&format!("Feed{idx}"), 1));
        }
        routes.insert(
            "/".to_string(),
            format!("<!DOCTYPE html><html><head><title>Budget</title>{links}</head></html>"),
        );
        let (addr, hits, server) = spawn_routes(routes).await;
        let response = discover_site(
            &test_fetcher(addr.port()),
            &SiteDiscoverRequest {
                url: format!("http://127.0.0.1:{}/", addr.port()),
                rsshub_base_url: None,
            },
            &DiscoveryOptions::default(),
        )
        .await
        .unwrap();
        server.abort();

        let recorded = hits.lock().unwrap().clone();
        assert_eq!(recorded.len(), MAX_DISCOVERY_FETCHES_TOTAL);
        assert!(recorded.contains(&"/".to_string()));
        for idx in 0..7 {
            assert!(recorded.contains(&format!("/f{idx}.xml")));
        }
        for idx in 7..9 {
            assert!(!recorded.contains(&format!("/f{idx}.xml")));
        }
        for idx in 0..9 {
            let candidate = response
                .candidates
                .iter()
                .find(|candidate| {
                    candidate
                        .feed_url
                        .as_deref()
                        .is_some_and(|feed| feed.ends_with(&format!("/f{idx}.xml")))
                })
                .unwrap_or_else(|| panic!("missing f{idx}"));
            if idx < 7 {
                assert_eq!(candidate.sample_count, 1);
                assert_eq!(candidate.title, format!("Feed{idx}"));
            } else {
                assert_eq!(candidate.sample_count, 0);
                assert_eq!(candidate.title, format!("Link{idx}"));
            }
        }
    }

    fn json_ld(candidates: &[DiscoveryCandidate]) -> &DiscoveryCandidate {
        candidates
            .iter()
            .find(|candidate| candidate.method == DiscoveryMethod::JsonLd)
            .expect("json-ld candidate")
    }

    fn feeds_for(candidates: &[DiscoveryCandidate], method: DiscoveryMethod) -> Vec<String> {
        let mut urls: Vec<String> = candidates
            .iter()
            .filter(|candidate| candidate.method == method)
            .filter_map(|candidate| candidate.feed_url.clone())
            .collect();
        urls.sort();
        urls
    }

    fn kind_for(candidates: &[&DiscoveryCandidate], url: &str) -> Option<SourceKind> {
        candidates
            .iter()
            .find(|candidate| candidate.feed_url.as_deref() == Some(url))
            .map(|candidate| candidate.source_kind)
    }

    fn title_for(candidates: &[&DiscoveryCandidate], url: &str) -> Option<String> {
        candidates
            .iter()
            .find(|candidate| candidate.feed_url.as_deref() == Some(url))
            .map(|candidate| candidate.title.clone())
    }

    fn rsshub_feeds(page: &Url, base: &str, guard: &SsrfGuard) -> Vec<String> {
        let mut urls: Vec<String> = build_rsshub_bridge_candidates(page, base, guard)
            .unwrap()
            .into_iter()
            .filter_map(|candidate| {
                assert_eq!(candidate.method, DiscoveryMethod::RsshubBridge);
                assert_eq!(candidate.confidence, RSSHUB_CONFIDENCE);
                assert_eq!(candidate.source_kind, SourceKind::Rss);
                assert!(candidate.id.starts_with("disc_"));
                candidate.feed_url
            })
            .collect();
        urls.sort();
        urls
    }

    fn bare(
        method: DiscoveryMethod,
        confidence: f64,
        title: &str,
        feed: Option<&str>,
    ) -> DiscoveryCandidate {
        DiscoveryCandidate {
            id: format!("disc_{title}"),
            method,
            title: title.to_string(),
            description: String::new(),
            confidence,
            recommended_view_mode: ViewMode::Article,
            source_kind: SourceKind::Rss,
            feed_url: feed.map(str::to_string),
            site_url: None,
            capture_rule: None,
            catalog_id: None,
            sample_count: 0,
        }
    }

    fn entry(
        attachments: Vec<MediaAttachment>,
        thread_parent_id: Option<&str>,
    ) -> CandidateFeedDocument {
        CandidateFeedDocument {
            id: "doc".to_string(),
            canonical_url: None,
            title: "t".to_string(),
            author: None,
            summary: String::new(),
            content_html: String::new(),
            plain_text: String::new(),
            published_at: 0,
            published_at_estimated: false,
            attachments,
            thread_parent_id: thread_parent_id.map(str::to_string),
            feed_content_hash: String::new(),
        }
    }

    fn image(name: &str) -> MediaAttachment {
        attachment(&format!("https://cdn.example/{name}.jpg"), MediaKind::Image)
    }

    fn attachment(url: &str, kind: MediaKind) -> MediaAttachment {
        MediaAttachment {
            url: url.to_string(),
            mime_type: None,
            kind,
            title: None,
            duration_secs: None,
            byte_length: None,
            width: None,
            height: None,
            thumbnail_url: None,
        }
    }

    fn rss_with_audio(title: &str) -> String {
        format!(
            r#"<?xml version="1.0"?><rss version="2.0"><channel><title>{title}</title><item><title>Ep</title><link>https://example.com/ep</link><enclosure url="https://cdn.example/ep.mp3" type="audio/mpeg"/></item></channel></rss>"#
        )
    }

    fn rss_items(title: &str, count: usize) -> String {
        let mut items = String::new();
        for idx in 0..count {
            items.push_str(&format!(
                "<item><title>Item {idx}</title><link>https://example.com/p{idx}</link></item>"
            ));
        }
        format!(
            r#"<?xml version="1.0"?><rss version="2.0"><channel><title>{title}</title>{items}</channel></rss>"#
        )
    }

    fn test_fetcher(port: u16) -> SafeHttpFetcher {
        let guard = SsrfGuard::new([format!("127.0.0.1:{port}")]);
        let config = FetchConfig {
            connect_timeout: Duration::from_secs(2),
            chunk_read_timeout: Duration::from_secs(2),
            total_timeout: Duration::from_secs(5),
            ..FetchConfig::default()
        };
        SafeHttpFetcher::new(guard, config).expect("fetcher")
    }

    async fn spawn_routes(
        routes: HashMap<String, String>,
    ) -> (
        std::net::SocketAddr,
        Arc<Mutex<Vec<String>>>,
        tokio::task::JoinHandle<()>,
    ) {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(Mutex::new(Vec::new()));
        let hits_task = Arc::clone(&hits);
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let routes = routes.clone();
                let hits_task = Arc::clone(&hits_task);
                tokio::spawn(async move {
                    let request = read_http_request(&mut stream).await;
                    let path = request_path(&request);
                    hits_task.lock().unwrap().push(path.clone());
                    let response = match routes.get(&path) {
                        Some(body) => http_response(&path, body),
                        None => http_response_status("404 Not Found", "text/plain", "missing"),
                    };
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        (addr, hits, server)
    }

    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        loop {
            let read = stream.read(&mut tmp).await.unwrap_or(0);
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

    fn request_path(request: &str) -> String {
        request
            .lines()
            .next()
            .unwrap_or("")
            .split_whitespace()
            .nth(1)
            .unwrap_or("/")
            .split('?')
            .next()
            .unwrap_or("/")
            .to_string()
    }

    fn http_response(path: &str, body: &str) -> String {
        let content_type = if path.ends_with(".xml") {
            "application/rss+xml"
        } else {
            "text/html; charset=utf-8"
        };
        http_response_status("200 OK", content_type, body)
    }

    fn http_response_status(status: &str, content_type: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}",
            len = body.len(),
        )
    }
}
